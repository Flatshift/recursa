//! Local persistence: runs, monitoring samples, custom resolvers, settings and the
//! intel cache. One SQLite file in the OS application-data directory.

use crate::attribution::{Cause, GapCause};
use crate::border::{Kind, Pair, Sample as BorderSample};
use crate::monitor::{CycleEnd, HOUR_MS, HourRollup, Outage, OutageTracker, RollupBuilder, RollupRow};
use crate::netmap::attr;
use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

const PUT_HOUR: &str =
    "INSERT OR REPLACE INTO monitor_hour(hour, resolver_id, n, ok, cycles, up, first_ts, last_ts, lat, shared, shared_n, unclear, covered)
     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)";
/// The setting marking old monitoring history as moved to address keys (see [`Store::monitor_rekey`]).
const SYSTEM_KEYED: &str = "monitor_system_keyed";
const PUT_OUTAGE: &str = "INSERT OR REPLACE INTO monitor_outage(resolver_id, started, ended, cycles, recovered, shared, unclear, cut)
     VALUES(?1,?2,?3,?4,?5,?6,?7,?8)";
/// Columns schema version 2 adds to existing tables (new databases have them from `CREATE TABLE`).
const V2_COLUMNS: [&str; 11] = [
    "ALTER TABLE monitor ADD COLUMN kind TEXT",
    "ALTER TABLE monitor ADD COLUMN via TEXT",
    "ALTER TABLE monitor ADD COLUMN cause TEXT",
    "ALTER TABLE monitor ADD COLUMN every INTEGER",
    "ALTER TABLE monitor_hour ADD COLUMN shared INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_hour ADD COLUMN shared_n INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_hour ADD COLUMN unclear INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_hour ADD COLUMN covered INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_outage ADD COLUMN shared INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_outage ADD COLUMN unclear INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE monitor_outage ADD COLUMN cut INTEGER NOT NULL DEFAULT 0",
];

fn put_hour(st: &mut rusqlite::CachedStatement<'_>, r: &HourRollup) -> rusqlite::Result<usize> {
    st.execute(params![
        r.hour,
        r.resolver_id,
        r.n,
        r.ok,
        r.cycles,
        r.up,
        r.first,
        r.last,
        r.latency_blob(),
        r.shared,
        r.shared_n,
        r.unclear,
        r.covered
    ])
}

fn put_outage(st: &mut rusqlite::CachedStatement<'_>, id: &str, o: &Outage) -> rusqlite::Result<usize> {
    st.execute(params![id, o.start, o.end, o.cycles, o.recovered, o.shared, o.unclear, o.cut as i32])
}

/// A text column without copying it.
fn text<'a>(r: &'a Row<'_>, i: usize) -> rusqlite::Result<&'a str> {
    r.get_ref(i)?.as_str().map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, Type::Text, e.into()))
}

/// One raw monitoring sample: (time, resolver, µs if answered, answered, cause of the cycle's failure, interval in force in ms).
type Sample<'a> = (i64, &'a str, Option<u32>, bool, Option<Cause>, Option<i64>);

fn sample<'a>(r: &'a Row<'_>) -> rusqlite::Result<Sample<'a>> {
    let cause: Option<String> = r.get(4)?;
    Ok((r.get(0)?, text(r, 1)?, r.get(2)?, r.get::<_, i32>(3)? != 0, cause.as_deref().and_then(Cause::parse), r.get(5)?))
}

pub struct Store {
    conn: Mutex<Connection>,
    /// A read-only connection for long reads (the monitoring history), so they never hold up
    /// writes on `conn`: in WAL mode a reader and a writer don't block each other. `None` if
    /// it couldn't be opened; long reads then share `conn`.
    reader: Option<Mutex<Connection>>,
    pub path: PathBuf,
}

#[derive(Serialize)]
pub struct RunRow {
    pub id: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: String,
    pub summary: serde_json::Value,
    /// Kept by hand: skipped by Clear all runs and by automatic cleanup.
    pub saved: bool,
}

#[derive(Serialize, Clone)]
pub struct MonitorRow {
    pub ts: i64,
    pub resolver_id: String,
    pub test: String,
    pub us: Option<u32>,
    pub ok: bool,
    /// The query's outcome under its serde name, or `noconn` when nothing connected.
    pub kind: Option<String>,
    /// The transport: UDP, TCP, DoT or DoH; none when nothing connected.
    pub via: Option<String>,
    /// Why the resolver's cycle went unanswered, the same on each of its samples in the cycle.
    pub cause: Option<Cause>,
    /// The interval in force, ms.
    pub every: Option<i64>,
}

/// The data folder's name. On Windows the per-user installer puts the program in `Recursa`, so the data goes under
/// the bundle identifier, beside the WebView's, where the uninstaller's "Delete the application data" removes it.
const DATA_DIR: &str = if cfg!(windows) { "net.morisette.recursa" } else { "Recursa" };
const DB_FILE: &str = "recursa.db";

pub fn default_path() -> PathBuf {
    // Local, not roaming, on Windows.
    // The same directory as data_dir() on macOS and Linux.
    // Never the shared temp directory, where another user could create the folder first. Without a home, the
    // current directory, which the user chose.
    let base = dirs::data_local_dir().unwrap_or_default();
    let path = base.join(DATA_DIR).join(DB_FILE);
    // A database still in the install folder, where builds before 0.5.7 kept it: used there until
    // `leave_install_folder` can move it.
    #[cfg(windows)]
    {
        let old = base.join("Recursa").join(DB_FILE);
        if old.exists() && !path.exists() {
            return old;
        }
    }
    path
}

/// Move a database that builds before 0.5.7 left in the Windows install folder to the data folder. Call before
/// opening the default database.
#[cfg(windows)]
pub(crate) fn leave_install_folder() {
    let base = dirs::data_local_dir().unwrap_or_default();
    move_data(&base.join("Recursa"), &base.join(DATA_DIR));
}

/// Move the database in `old` and its journal to `new`, unless `new` has a database already. All or
/// nothing for the database and its journal: while another process holds them open the move fails, and they stay
/// for the next start.
#[cfg(any(windows, test))]
fn move_data(old: &Path, new: &Path) {
    let (from, to) = (old.join(DB_FILE), new.join(DB_FILE));
    if !from.exists() || to.exists() {
        return;
    }
    make_dir(new);
    if std::fs::rename(&from, &to).is_err() {
        return;
    }
    let wal = format!("{DB_FILE}-wal");
    if old.join(&wal).exists() && std::fs::rename(old.join(&wal), new.join(&wal)).is_err() {
        // A database without its journal would lose the latest writes: put it back.
        let _ = std::fs::rename(&to, &from);
        return;
    }
    remove_route_origin_files(old, true);
    // SQLite rebuilds the journal's index, and the locks are made again beside the database.
    for name in ["recursa.db-shm", "measure.lock", "recursa.monitor.lock", "recursa.ntp.lock", "recursa.border.lock"] {
        let _ = std::fs::remove_file(old.join(name));
    }
}

/// Delete what older builds kept in `dir`'s `rpki` folder: the route-origin tables and, with `cache`, the
/// validator's cache from before those. By name, and the folder only once it is empty: with `--db` the folder
/// beside the database may be someone else's, so the cache, a whole folder, goes only where `dir` is surely ours.
fn remove_route_origin_files(dir: &Path, cache: bool) {
    let dir = dir.join("rpki");
    if cache {
        let _ = std::fs::remove_dir_all(dir.join("validator"));
    }
    for f in
        ["feed-console.bin", "feed-console.bin.tmp", "feed-ripe.bin", "feed-ripe.bin.tmp", "vrps.bin", "vrps.bin.tmp", "routinator.conf"]
    {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let _ = std::fs::remove_dir(&dir);
}

/// Create `dir` and its missing parents, private to this user on Unix: it holds run history and settings. The
/// default data directory is made private even if an older version created it open to others.
pub(crate) fn make_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        if default_path().parent() == Some(dir)
            && let Ok(m) = std::fs::metadata(dir)
            && m.permissions().mode() & 0o077 != 0
        {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(not(unix))]
    let _ = std::fs::create_dir_all(dir);
}

/// The database's `user_version` once this build has opened it.
const DB_VERSION: i64 = 2;

impl Store {
    pub fn open(path: PathBuf) -> rusqlite::Result<Self> {
        if let Some(dir) = path.parent() {
            make_dir(dir);
        }
        let conn = Connection::open(&path)?;
        // Before anything is changed: this version can't know what a newer one's data means.
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > DB_VERSION {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some("A newer version of Recursa has used it. Update Recursa to open it.".into()),
            ));
        }
        if let Some(dir) = path.parent() {
            // The validator's cache is large: off this thread, and only from the default folder.
            if default_path().parent() == Some(dir) && dir.join("rpki").join("validator").exists() {
                let dir = dir.to_path_buf();
                std::thread::spawn(move || remove_route_origin_files(&dir, true));
            } else {
                remove_route_origin_files(dir, false);
            }
        }
        // Older builds kept the prefix tables unkeyed, with a separate index; drop those so the schema below makes
        // the keyed ones. The next refresh fills them.
        let unkeyed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'pfx2as' AND sql NOT LIKE '%WITHOUT ROWID%')",
            [],
            |r| r.get(0),
        )?;
        if unkeyed {
            conn.execute_batch("DROP TABLE IF EXISTS pfx2as; DROP TABLE IF EXISTS pfx2as6")?;
        }
        // A reader's snapshot (a Peering run) keeps the WAL from resetting; the reset after it trims the file back.
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA journal_size_limit=4194304;
             CREATE TABLE IF NOT EXISTS runs(
               id TEXT PRIMARY KEY, started_at INTEGER NOT NULL, finished_at INTEGER,
               status TEXT NOT NULL, summary TEXT NOT NULL, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS monitor(
               ts INTEGER NOT NULL, resolver_id TEXT NOT NULL, test TEXT NOT NULL,
               us INTEGER, ok INTEGER NOT NULL, kind TEXT, via TEXT, cause TEXT, every INTEGER);
             CREATE INDEX IF NOT EXISTS monitor_ts ON monitor(ts);
             CREATE INDEX IF NOT EXISTS runs_started ON runs(started_at);
             CREATE TABLE IF NOT EXISTS cache(key TEXT PRIMARY KEY, fetched_at INTEGER NOT NULL, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS custom(id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS monitor_hour(
               hour INTEGER NOT NULL, resolver_id TEXT NOT NULL,
               n INTEGER NOT NULL, ok INTEGER NOT NULL, cycles INTEGER NOT NULL, up INTEGER NOT NULL,
               first_ts INTEGER NOT NULL, last_ts INTEGER NOT NULL, lat BLOB NOT NULL,
               shared INTEGER NOT NULL DEFAULT 0, shared_n INTEGER NOT NULL DEFAULT 0, unclear INTEGER NOT NULL DEFAULT 0,
               covered INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(hour, resolver_id)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS monitor_outage(
               resolver_id TEXT NOT NULL, started INTEGER NOT NULL, ended INTEGER NOT NULL,
               cycles INTEGER NOT NULL, recovered INTEGER,
               shared INTEGER NOT NULL DEFAULT 0, unclear INTEGER NOT NULL DEFAULT 0, cut INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(resolver_id, started)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS monitor_gap(
               started INTEGER PRIMARY KEY, ended INTEGER NOT NULL, cause TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS ntp_sample(
               ts INTEGER NOT NULL, server TEXT NOT NULL, offset_ms REAL, bound_ms REAL, delay_ms REAL,
               stratum INTEGER, ok INTEGER NOT NULL, kind TEXT, sel TEXT);
             CREATE INDEX IF NOT EXISTS ntp_sample_ts ON ntp_sample(ts);
             CREATE TABLE IF NOT EXISTS ntp_clock(
               ts INTEGER PRIMARY KEY, median_ms REAL NOT NULL, bound_ms REAL NOT NULL, voters INTEGER NOT NULL,
               independent INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS border_pair(
               id INTEGER PRIMARY KEY, cdn TEXT NOT NULL, target TEXT NOT NULL,
               near TEXT NOT NULL, near_ttl INTEGER NOT NULL, far TEXT NOT NULL, far_ttl INTEGER NOT NULL,
               far_asn INTEGER, far_holder TEXT, kind TEXT NOT NULL, found_at INTEGER NOT NULL, retired_at INTEGER,
               home_asn INTEGER, home_holder TEXT);
             CREATE TABLE IF NOT EXISTS border_sample(
               ts INTEGER NOT NULL, pair INTEGER NOT NULL, near_ms REAL, far_ms REAL);
             CREATE INDEX IF NOT EXISTS border_sample_ts ON border_sample(ts);
             CREATE TABLE IF NOT EXISTS pfx2as(
               len INTEGER NOT NULL, prefix INTEGER NOT NULL, asn INTEGER NOT NULL, moas INTEGER NOT NULL,
               PRIMARY KEY (len, prefix)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS pfx2as6(
               len INTEGER NOT NULL, prefix BLOB NOT NULL, asn INTEGER NOT NULL, moas INTEGER NOT NULL,
               PRIMARY KEY (len, prefix)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS asrel(
               a INTEGER NOT NULL, b INTEGER NOT NULL, rel INTEGER NOT NULL, PRIMARY KEY (a, b));
             CREATE INDEX IF NOT EXISTS asrel_b ON asrel(b);
             CREATE TABLE IF NOT EXISTS netmap_run(
               id INTEGER PRIMARY KEY CHECK (id = 1), ts INTEGER NOT NULL, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pdb_sync(\"table\" TEXT PRIMARY KEY, synced_at INTEGER NOT NULL, since TEXT);
             CREATE TABLE IF NOT EXISTS pdb_ix(
               id INTEGER PRIMARY KEY, name TEXT, name_long TEXT, city TEXT, country TEXT, updated TEXT);
             CREATE TABLE IF NOT EXISTS pdb_ixpfx(id INTEGER PRIMARY KEY, ix_id INTEGER, prefix TEXT, updated TEXT);
             CREATE TABLE IF NOT EXISTS pdb_netixlan(
               id INTEGER PRIMARY KEY, ix_id INTEGER, asn INTEGER, ipaddr4 TEXT, ipaddr6 TEXT, speed INTEGER, updated TEXT);
             CREATE TABLE IF NOT EXISTS pdb_fac(
               id INTEGER PRIMARY KEY, name TEXT, address1 TEXT, city TEXT, country TEXT, updated TEXT);
             CREATE TABLE IF NOT EXISTS pdb_netfac(id INTEGER PRIMARY KEY, fac_id INTEGER, asn INTEGER, updated TEXT);
             CREATE TABLE IF NOT EXISTS pdb_net(id INTEGER PRIMARY KEY, asn INTEGER, name TEXT, aka TEXT, updated TEXT);
             CREATE INDEX IF NOT EXISTS pdb_net_asn ON pdb_net(asn);
             CREATE TABLE IF NOT EXISTS rdap_block(
               start BLOB PRIMARY KEY, end BLOB NOT NULL, body TEXT NOT NULL, fetched_at INTEGER NOT NULL);",
        )?;
        let mut conn = conn;
        // Older databases: runs had no `saved` flag.
        let has_saved: bool =
            conn.prepare("PRAGMA table_info(runs)")?.query_map([], |r| r.get::<_, String>(1))?.filter_map(Result::ok).any(|c| c == "saved");
        if !has_saved {
            // A database with runs from before the flag starts with cleanup off: nobody has had
            // the chance to save anything yet. A new database gets the defaults. Seeded before
            // the column lands, so a crash in between can't leave the defaults to run.
            let has_runs: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM runs)", [], |r| r.get(0))?;
            if has_runs {
                conn.execute(
                    "INSERT OR IGNORE INTO settings(key, body) VALUES('housekeeping', ?1)",
                    params![r#"{"keep_runs":null,"keep_days":null}"#],
                )?;
            }
            // Another process may add the column between the check and this.
            if let Err(e) = conn.execute_batch("ALTER TABLE runs ADD COLUMN saved INTEGER NOT NULL DEFAULT 0")
                && !e.to_string().contains("duplicate column")
            {
                return Err(e);
            }
        }
        // The network a border pair was found on; pairs from before have none. Another process may add the columns.
        for sql in ["ALTER TABLE border_pair ADD COLUMN home_asn INTEGER", "ALTER TABLE border_pair ADD COLUMN home_holder TEXT"] {
            if let Err(e) = conn.execute_batch(sql)
                && !e.to_string().contains("duplicate column")
            {
                return Err(e);
            }
        }
        if unkeyed {
            // What the Data pane says about the dropped tables goes with them.
            for k in attr::SETTINGS {
                conn.execute("DELETE FROM settings WHERE key = ?1", params![k])?;
            }
        }
        // Left over from older builds; one run on this database makes the indexes again.
        conn.execute_batch(
            "DROP TABLE IF EXISTS isp_checks;
             DROP INDEX IF EXISTS pfx2as_len_prefix;
             DROP INDEX IF EXISTS pfx2as6_len_prefix;
             DELETE FROM settings WHERE key IN ('rpki_local', 'rpki_check', 'rpki_feed_state');
             DELETE FROM cache WHERE key GLOB 'ip:*'",
        )?;
        let mut version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 2 {
            // Version 2: what each sample records and how each cycle was attributed. Another process may add a column
            // between the version read and this.
            for sql in V2_COLUMNS {
                if let Err(e) = conn.execute_batch(sql)
                    && !e.to_string().contains("duplicate column")
                {
                    return Err(e);
                }
            }
        }
        if version < 1 {
            match build_rollups(&mut conn) {
                Ok(()) => version = 1,
                // History then fills in from new cycles; the next launch tries again.
                Err(e) => eprintln!("Couldn't build the monitoring rollups: {e}"),
            }
        }
        if version == 1 {
            conn.pragma_update(None, "user_version", DB_VERSION)?;
        }
        let reader = Store::open_reader(&path).ok().map(Mutex::new);
        Ok(Store { conn: Mutex::new(conn), reader, path })
    }

    /// A read-only connection to the database at `path`, for reads that must not wait on the writer.
    pub(crate) fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
    }

    pub fn cache_get(&self, key: &str, max_age_ms: i64) -> Option<(serde_json::Value, i64)> {
        let (v, at) = self.cache_get_any(key)?;
        (crate::bench::now_ms() - at <= max_age_ms).then_some((v, at))
    }

    pub fn cache_get_any(&self, key: &str) -> Option<(serde_json::Value, i64)> {
        let c = self.conn.lock().unwrap();
        let row: Option<(String, i64)> = c
            .query_row("SELECT body, fetched_at FROM cache WHERE key=?1", params![key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten();
        row.and_then(|(b, at)| serde_json::from_str(&b).ok().map(|v| (v, at)))
    }

    pub fn cache_put(&self, key: &str, v: &serde_json::Value) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO cache(key, fetched_at, body) VALUES(?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET fetched_at=excluded.fetched_at, body=excluded.body",
            params![key, crate::bench::now_ms(), v.to_string()],
        );
    }

    pub fn save_run(
        &self,
        id: &str,
        started_at: i64,
        finished_at: Option<i64>,
        status: &str,
        summary: &serde_json::Value,
        body: &str,
    ) -> rusqlite::Result<()> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO runs(id, started_at, finished_at, status, summary, body) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(id) DO UPDATE SET started_at=excluded.started_at, finished_at=excluded.finished_at,
               status=excluded.status, summary=excluded.summary, body=excluded.body",
            params![id, started_at, finished_at, status, summary.to_string(), body],
        )
        .map(|_| ())
    }

    /// Mark a run as saved (kept by hand) or not. False if there is no such run.
    pub fn set_run_saved(&self, id: &str, saved: bool) -> bool {
        let c = self.conn.lock().unwrap();
        c.execute("UPDATE runs SET saved=?2 WHERE id=?1", params![id, saved as i32]).map(|n| n > 0).unwrap_or(false)
    }

    /// Delete every run that isn't saved, except `keep` (the live run, whose row may land
    /// meanwhile). Returns how many went.
    pub fn clear_runs(&self, keep: Option<&str>) -> usize {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM runs WHERE saved=0 AND (?1 IS NULL OR id != ?1)", params![keep]).unwrap_or(0)
    }

    pub fn has_run(&self, id: &str) -> bool {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT 1 FROM runs WHERE id=?1", params![id], |_| Ok(())).optional().ok().flatten().is_some()
    }

    /// Automatic cleanup of unsaved runs: keep the newest `keep_last` of them, and only those
    /// started at or after `since`; `None` switches a rule off. Saved runs are never counted or
    /// removed. Returns how many went.
    pub fn cleanup_runs(&self, keep_last: Option<u32>, since: Option<i64>) -> usize {
        let c = self.conn.lock().unwrap();
        let mut n = 0;
        if let Some(keep) = keep_last {
            n += c
                .execute(
                    "DELETE FROM runs WHERE saved=0 AND id NOT IN
                       (SELECT id FROM runs WHERE saved=0 ORDER BY started_at DESC, id DESC LIMIT ?1)",
                    params![keep],
                )
                .unwrap_or(0);
        }
        if let Some(since) = since {
            n += c.execute("DELETE FROM runs WHERE saved=0 AND started_at < ?1", params![since]).unwrap_or(0);
        }
        n
    }

    pub fn list_runs(&self, limit: u32) -> Vec<RunRow> {
        let c = self.conn.lock().unwrap();
        let Ok(mut st) =
            c.prepare("SELECT id, started_at, finished_at, status, summary, saved FROM runs ORDER BY started_at DESC LIMIT ?1")
        else {
            return vec![];
        };
        st.query_map(params![limit], |r| {
            let s: String = r.get(4)?;
            Ok(RunRow {
                id: r.get(0)?,
                started_at: r.get(1)?,
                finished_at: r.get(2)?,
                status: r.get(3)?,
                summary: serde_json::from_str(&s).unwrap_or(serde_json::Value::Null),
                saved: r.get::<_, i32>(5)? != 0,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// A time in Unix ms as this computer's clock shows it: 2026-01-31 14:05.
    pub fn local_time(&self, ms: i64) -> String {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT strftime('%Y-%m-%d %H:%M', ?1, 'unixepoch', 'localtime')", params![ms / 1000], |r| r.get(0)).unwrap_or_default()
    }

    pub fn get_run(&self, id: &str) -> Option<String> {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT body FROM runs WHERE id=?1", params![id], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn delete_run(&self, id: &str) -> bool {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM runs WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
    }

    pub fn custom_list(&self) -> Vec<serde_json::Value> {
        let c = self.conn.lock().unwrap();
        let Ok(mut st) = c.prepare("SELECT body FROM custom ORDER BY rowid") else { return vec![] };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(Result::ok).filter_map(|s| serde_json::from_str(&s).ok()).collect())
            .unwrap_or_default()
    }

    pub fn custom_put(&self, id: &str, v: &serde_json::Value) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("INSERT OR REPLACE INTO custom(id, body) VALUES(?1, ?2)", params![id, v.to_string()]);
    }

    pub fn custom_delete(&self, id: &str) -> bool {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM custom WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
    }

    /// The setting at `key`: `Ok(None)` when there is no row or it isn't JSON, `Err` when the database couldn't be read.
    fn setting(&self, key: &str) -> rusqlite::Result<Option<serde_json::Value>> {
        let c = self.rd();
        let s: Option<String> = c.query_row("SELECT body FROM settings WHERE key=?1", params![key], |r| r.get(0)).optional()?;
        Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
    }

    fn set_setting(&self, key: &str, v: &serde_json::Value) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("INSERT OR REPLACE INTO settings(key, body) VALUES(?1, ?2)", params![key, v.to_string()]);
    }

    /// The setting at `key` as a `T`; `None` when there is none, it doesn't parse or the database couldn't be read.
    pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.read(key).ok().flatten()
    }

    /// [`Store::get`] for callers that must tell a missing row from a database they couldn't read (busy, closed):
    /// `Err` is the latter, and the row may well still be there.
    pub fn read<T: serde::de::DeserializeOwned>(&self, key: &str) -> rusqlite::Result<Option<T>> {
        Ok(self.setting(key)?.and_then(|v| serde_json::from_value(v).ok()))
    }

    /// Save `v` as the setting at `key`.
    pub fn put<T: Serialize>(&self, key: &str, v: &T) {
        if let Ok(v) = serde_json::to_value(v) {
            self.set_setting(key, &v);
        }
    }

    /// Record one monitoring cycle: the raw samples, the rollup of each hour they fall in
    /// (rebuilt from that hour's samples), and outages opened, extended or ended. One
    /// transaction, so the three never disagree.
    pub fn monitor_record(&self, rows: &[MonitorRow]) {
        let mut c = self.conn.lock().unwrap();
        let Ok(tx) = c.transaction() else { return };
        match record(&tx, rows) {
            Ok(()) => {
                let _ = tx.commit();
            }
            Err(e) => eprintln!("Couldn't record a monitoring cycle: {e}"),
        }
    }

    /// Once only: renames monitoring history kept under a positional system id to its new key, each `(old, new)`, in
    /// all three tables and one transaction, then marks it done so a later network never repeats it. A row whose new
    /// key already has a record (same hour or outage start) is dropped; rows of an `old` id nobody holds now stay as
    /// they are. Returns whether it is settled: it ran now or an earlier time.
    pub fn monitor_rekey(&self, renames: &[(String, String)]) -> bool {
        let mut c = self.conn.lock().unwrap();
        let Ok(tx) = c.transaction() else { return false };
        let done = tx.query_row("SELECT 1 FROM settings WHERE key=?1", params![SYSTEM_KEYED], |_| Ok(())).optional();
        match done {
            Ok(None) => {}
            done => return done.is_ok(),
        }
        let run = (|| {
            for (old, new) in renames {
                for t in ["monitor", "monitor_hour", "monitor_outage"] {
                    tx.execute(&format!("UPDATE OR IGNORE {t} SET resolver_id=?2 WHERE resolver_id=?1"), params![old, new])?;
                    tx.execute(&format!("DELETE FROM {t} WHERE resolver_id=?1"), params![old])?;
                }
            }
            tx.execute("INSERT OR REPLACE INTO settings(key, body) VALUES(?1, 'true')", params![SYSTEM_KEYED])
        })();
        match run {
            Ok(_) => tx.commit().is_ok(),
            Err(e) => {
                eprintln!("Couldn't rekey the monitoring history: {e}");
                false
            }
        }
    }

    /// The connection for a long read: the read-only one, else `conn`.
    fn rd(&self) -> MutexGuard<'_, Connection> {
        self.reader.as_ref().unwrap_or(&self.conn).lock().unwrap()
    }

    /// Whether any connection, in any process, has committed since the last call with this `seen` (updated here);
    /// true the first time.
    pub fn changed_since(&self, seen: &mut Option<i64>) -> bool {
        match self.rd().query_row("PRAGMA data_version", [], |r| r.get(0)) {
            Ok(v) => seen.replace(v) != Some(v),
            Err(_) => true,
        }
    }

    /// Hand the hourly rollups from `since` on to `f`, in hour order, on the read-only
    /// connection.
    pub fn monitor_rollups(&self, since: i64, mut f: impl FnMut(RollupRow<'_>)) {
        let c = self.rd();
        // Primary-key order: no sort.
        let Ok(mut st) = c.prepare(
            "SELECT hour, resolver_id, n, ok, cycles, up, first_ts, last_ts, lat, shared, shared_n, unclear, covered
             FROM monitor_hour WHERE hour >= ?1 ORDER BY hour, resolver_id",
        ) else {
            return;
        };
        let Ok(mut rows) = st.query(params![since]) else { return };
        while let Ok(Some(r)) = rows.next() {
            let row = (|| {
                Ok::<_, rusqlite::Error>(RollupRow {
                    hour: r.get(0)?,
                    resolver_id: text(r, 1)?,
                    n: r.get(2)?,
                    ok: r.get(3)?,
                    cycles: r.get(4)?,
                    up: r.get(5)?,
                    first: r.get(6)?,
                    last: r.get(7)?,
                    latencies: r.get_ref(8)?.as_blob().map_err(|e| rusqlite::Error::FromSqlConversionFailure(8, Type::Blob, e.into()))?,
                    shared: r.get(9)?,
                    shared_n: r.get(10)?,
                    unclear: r.get(11)?,
                    covered: r.get(12)?,
                })
            })();
            if let Ok(row) = row {
                f(row);
            }
        }
    }

    /// Resolvers that have any monitoring history kept, i.e. a record of their own from this network.
    pub fn monitor_recorded(&self) -> Vec<String> {
        let c = self.rd();
        let Ok(mut q) = c.prepare("SELECT DISTINCT resolver_id FROM monitor_hour ORDER BY resolver_id") else { return Vec::new() };
        q.query_map([], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// When the newest monitoring sample was recorded, by this process or any other.
    pub fn monitor_latest(&self) -> Option<i64> {
        let c = self.rd();
        c.query_row("SELECT MAX(ts) FROM monitor", [], |r| r.get(0)).ok().flatten()
    }

    /// Outages with a failed cycle at or after `since`: (resolver, outage).
    pub fn monitor_outages(&self, since: i64) -> Vec<(String, Outage)> {
        let c = self.rd();
        let Ok(mut st) = c.prepare(
            "SELECT resolver_id, started, ended, cycles, recovered, shared, unclear, cut FROM monitor_outage WHERE ended >= ?1 ORDER BY resolver_id, started",
        ) else {
            return vec![];
        };
        st.query_map(params![since], |r| {
            Ok((
                r.get(0)?,
                Outage {
                    start: r.get(1)?,
                    end: r.get(2)?,
                    cycles: r.get(3)?,
                    recovered: r.get(4)?,
                    shared: r.get(5)?,
                    unclear: r.get(6)?,
                    cut: r.get::<_, i32>(7)? != 0,
                },
            ))
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Stretches without a counted cycle that ended at or after `since`: (started, ended, cause).
    pub fn monitor_gaps(&self, since: i64) -> Vec<(i64, i64, String)> {
        let c = self.rd();
        let Ok(mut st) = c.prepare("SELECT started, ended, cause FROM monitor_gap WHERE ended >= ?1 ORDER BY started") else {
            return vec![];
        };
        st.query_map(params![since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// A stretch (wall-clock ms) in which the monitor wasn't measuring: it ended when the first counted cycle after it ran.
    pub fn monitor_gap(&self, started: i64, ended: i64, cause: GapCause) {
        let c = self.conn.lock().unwrap();
        let _ = c
            .execute("INSERT OR REPLACE INTO monitor_gap(started, ended, cause) VALUES(?1,?2,?3)", params![started, ended, cause.as_str()]);
    }

    #[cfg(test)]
    pub fn monitor_insert_raw_for_test(&self, rows: &[MonitorRow]) {
        let c = self.conn.lock().unwrap();
        for r in rows {
            c.execute(
                "INSERT INTO monitor(ts, resolver_id, test, us, ok, kind, via, cause, every) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![r.ts, r.resolver_id, r.test, r.us, r.ok as i32, r.kind, r.via, r.cause.map(Cause::as_str), r.every],
            )
            .unwrap();
        }
        c.execute_batch("DELETE FROM monitor_hour; DELETE FROM monitor_outage; PRAGMA user_version = 0;").unwrap();
    }

    /// Drop raw samples before `raw_before`, and rollups and outages that ended before `before`.
    pub fn monitor_prune(&self, raw_before: i64, before: i64) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("DELETE FROM monitor WHERE ts < ?1", params![raw_before]);
        let _ = c.execute("DELETE FROM monitor_hour WHERE hour <= ?1", params![before - HOUR_MS]);
        let _ = c.execute("DELETE FROM monitor_outage WHERE ended < ?1", params![before]);
        let _ = c.execute("DELETE FROM monitor_gap WHERE ended < ?1", params![before]);
    }

    pub fn monitor_clear(&self) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute_batch("DELETE FROM monitor; DELETE FROM monitor_hour; DELETE FROM monitor_outage; DELETE FROM monitor_gap;");
    }
}

impl Store {
    /// One NTP monitoring cycle: each server's sample, and the clock verdict when the cycle reached one.
    pub fn ntp_record(&self, rows: &[NtpRow], clock: Option<&NtpClockRow>) {
        let mut c = self.conn.lock().unwrap();
        let Ok(tx) = c.transaction() else { return };
        let r = (|| {
            let mut ins = tx.prepare_cached(
                "INSERT INTO ntp_sample(ts, server, offset_ms, bound_ms, delay_ms, stratum, ok, kind, sel) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )?;
            for r in rows {
                ins.execute(params![r.ts, r.server, r.offset_ms, r.bound_ms, r.delay_ms, r.stratum, r.ok as i32, r.kind, r.sel])?;
            }
            if let Some(k) = clock {
                tx.execute(
                    "INSERT OR REPLACE INTO ntp_clock(ts, median_ms, bound_ms, voters, independent) VALUES(?1,?2,?3,?4,?5)",
                    params![k.ts, k.median_ms, k.bound_ms, k.voters, k.independent],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })();
        match r {
            Ok(()) => {
                let _ = tx.commit();
            }
            Err(e) => eprintln!("Couldn't record an NTP monitoring cycle: {e}"),
        }
    }

    /// Samples and clock verdicts from `since` on, oldest first.
    pub fn ntp_history(&self, since: i64) -> (Vec<NtpRow>, Vec<NtpClockRow>) {
        let c = self.rd();
        let rows = c
            .prepare("SELECT ts, server, offset_ms, bound_ms, delay_ms, stratum, ok, kind, sel FROM ntp_sample WHERE ts >= ?1 ORDER BY ts, server")
            .and_then(|mut q| {
                q.query_map(params![since], |r| {
                    Ok(NtpRow {
                        ts: r.get(0)?,
                        server: r.get(1)?,
                        offset_ms: r.get(2)?,
                        bound_ms: r.get(3)?,
                        delay_ms: r.get(4)?,
                        stratum: r.get(5)?,
                        ok: r.get::<_, i32>(6)? != 0,
                        kind: r.get(7)?,
                        sel: r.get(8)?,
                    })
                })
                .map(|it| it.filter_map(Result::ok).collect::<Vec<_>>())
            })
            .unwrap_or_default();
        let clock = c
            .prepare("SELECT ts, median_ms, bound_ms, voters, independent FROM ntp_clock WHERE ts >= ?1 ORDER BY ts")
            .and_then(|mut q| {
                q.query_map(params![since], |r| {
                    Ok(NtpClockRow { ts: r.get(0)?, median_ms: r.get(1)?, bound_ms: r.get(2)?, voters: r.get(3)?, independent: r.get(4)? })
                })
                .map(|it| it.filter_map(Result::ok).collect::<Vec<_>>())
            })
            .unwrap_or_default();
        (rows, clock)
    }

    /// When the newest NTP monitoring sample was recorded, by this process or any other.
    pub fn ntp_latest(&self) -> Option<i64> {
        let c = self.rd();
        c.query_row("SELECT MAX(ts) FROM ntp_sample", [], |r| r.get(0)).ok().flatten()
    }

    pub fn ntp_prune(&self, before: i64) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("DELETE FROM ntp_sample WHERE ts < ?1", params![before]);
        let _ = c.execute("DELETE FROM ntp_clock WHERE ts < ?1", params![before]);
    }

    pub fn ntp_clear(&self) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute_batch("DELETE FROM ntp_sample; DELETE FROM ntp_clock;");
    }
}

/// The tables Clear Cache empties: the lookup cache and downloaded reference data.
pub(crate) const DOWNLOADED: [&str; 12] = [
    "cache",
    "pfx2as",
    "pfx2as6",
    "asrel",
    "pdb_sync",
    "pdb_ix",
    "pdb_ixpfx",
    "pdb_netixlan",
    "pdb_fac",
    "pdb_netfac",
    "pdb_net",
    "rdap_block",
];
/// The tables Clear All empties as well. Every table but `settings` is in one list or the other.
pub(crate) const HISTORY: [&str; 11] = [
    "runs",
    "monitor",
    "monitor_hour",
    "monitor_outage",
    "monitor_gap",
    "ntp_sample",
    "ntp_clock",
    "border_pair",
    "border_sample",
    "netmap_run",
    "custom",
];

/// Whether either prefix table is empty, on any connection to the database.
pub(crate) const PFX2AS_EMPTY: &str = "SELECT NOT EXISTS(SELECT 1 FROM pfx2as) OR NOT EXISTS(SELECT 1 FROM pfx2as6)";

/// What the Data pane clears (see [`Store::clear`]).
impl Store {
    /// Empty the cache and the downloaded reference tables, and delete the settings in `forget`; with `all`, every
    /// other table and setting too, except `keep`. One transaction: a failure leaves everything. The space the rows
    /// held goes back with [`Store::compact`].
    pub fn clear(&self, all: bool, forget: &[&str], keep: &str) -> rusqlite::Result<()> {
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        for t in DOWNLOADED.iter().chain(if all { HISTORY.iter() } else { [].iter() }) {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        if all {
            tx.execute("DELETE FROM settings WHERE key != ?1", params![keep])?;
        } else {
            for k in forget {
                tx.execute("DELETE FROM settings WHERE key = ?1", params![k])?;
            }
        }
        tx.commit()
    }

    /// Give the space deleted rows held back to the file system: VACUUM, then a WAL checkpoint, skipped if another
    /// process has the database busy.
    pub fn compact(&self) -> rusqlite::Result<()> {
        let c = self.conn.lock().unwrap();
        c.execute_batch("VACUUM")?;
        let _ = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }

    /// Fold the WAL back into the file and close both connections, so quitting leaves no journal beside the
    /// database and the next open has nothing to recover. For the way out only: calls after this fail. Waits a few
    /// seconds at most, for a write in progress (a VACUUM, a table replace) and for a snapshot a map run still holds;
    /// past that the journal stays, and the next open recovers it, rolling the write back.
    pub fn close(&self) {
        const WAIT: Duration = Duration::from_secs(3);
        // The connection behind `m`, waiting until `deadline` for whoever holds it; a poisoned lock is taken as it is.
        fn take(m: &Mutex<Connection>, deadline: Instant) -> Option<MutexGuard<'_, Connection>> {
            loop {
                match m.try_lock() {
                    Ok(c) => return Some(c),
                    Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
                    Err(TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                    Err(TryLockError::WouldBlock) => return None,
                }
            }
        }
        // Swap `c` for a throwaway in-memory connection and close it.
        fn shut(c: &mut Connection) {
            if let Ok(dummy) = Connection::open_in_memory() {
                let _ = std::mem::replace(c, dummy).close();
            }
        }
        let deadline = Instant::now() + WAIT;
        // The reader first, on its own: its snapshot would hold the checkpoint back.
        if let Some(mut r) = self.reader.as_ref().and_then(|m| take(m, deadline)) {
            shut(&mut r);
        }
        let Some(mut c) = take(&self.conn, deadline) else { return };
        // The checkpoint waits for other connections' snapshots through the busy handler: the rest of the budget.
        let _ = c.busy_timeout(deadline.saturating_duration_since(Instant::now()));
        let _ = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        shut(&mut c);
    }

    /// The bytes the database and its WAL take on disk.
    pub fn file_size(&self) -> u64 {
        let wal = format!("{}-wal", self.path.display());
        [self.path.as_path(), Path::new(&wal)].iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum()
    }
}

/// The size of everything under `dir`, in bytes; 0 if it isn't there.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

impl Store {
    /// Store a new pair, returning its id.
    pub fn border_insert_pair(&self, p: &Pair) -> i64 {
        let c = self.conn.lock().unwrap();
        let r = c.execute(
            "INSERT INTO border_pair(cdn, target, near, near_ttl, far, far_ttl, far_asn, far_holder, kind, found_at, retired_at, home_asn, home_holder)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                p.cdn,
                p.target.to_string(),
                p.near.to_string(),
                p.near_ttl,
                p.far.to_string(),
                p.far_ttl,
                p.far_asn,
                p.far_holder,
                p.kind.as_str(),
                p.found_at,
                p.retired_at,
                p.home_asn,
                p.home_holder
            ],
        );
        match r {
            Ok(_) => c.last_insert_rowid(),
            Err(e) => {
                eprintln!("Couldn't record a border pair: {e}");
                0
            }
        }
    }

    /// End a pair: its series stops here, and a new pair starts its own.
    pub fn border_retire(&self, id: i64, at: i64) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("UPDATE border_pair SET retired_at = ?2 WHERE id = ?1 AND retired_at IS NULL", params![id, at]);
    }

    /// The pairs in use, and those retired at or after `since`, oldest first.
    pub fn border_pairs(&self, since: i64) -> Vec<Pair> {
        let c = self.rd();
        c.prepare(
            "SELECT id, cdn, target, near, near_ttl, far, far_ttl, far_asn, far_holder, kind, found_at, retired_at, home_asn, home_holder
             FROM border_pair WHERE retired_at IS NULL OR retired_at >= ?1 ORDER BY id",
        )
        .and_then(|mut q| {
            q.query_map(params![since], |r| {
                let ip = |i: usize| r.get::<_, String>(i).map(|s| s.parse::<std::net::IpAddr>().ok());
                Ok(Some(Pair {
                    id: r.get(0)?,
                    cdn: r.get(1)?,
                    target: ip(2)?.ok_or(rusqlite::Error::InvalidQuery)?,
                    near: ip(3)?.ok_or(rusqlite::Error::InvalidQuery)?,
                    near_ttl: r.get(4)?,
                    far: ip(5)?.ok_or(rusqlite::Error::InvalidQuery)?,
                    far_ttl: r.get(6)?,
                    far_asn: r.get(7)?,
                    far_holder: r.get(8)?,
                    kind: Kind::parse(&r.get::<_, String>(9)?),
                    found_at: r.get(10)?,
                    retired_at: r.get(11)?,
                    home_asn: r.get(12)?,
                    home_holder: r.get(13)?,
                }))
            })
            .map(|it| it.filter_map(Result::ok).flatten().collect::<Vec<_>>())
        })
        .unwrap_or_default()
    }

    pub fn border_record(&self, rows: &[BorderSample]) {
        let mut c = self.conn.lock().unwrap();
        let Ok(tx) = c.transaction() else { return };
        let r = (|| {
            let mut ins = tx.prepare_cached("INSERT INTO border_sample(ts, pair, near_ms, far_ms) VALUES(?1,?2,?3,?4)")?;
            for s in rows {
                ins.execute(params![s.ts, s.pair, s.near_ms, s.far_ms])?;
            }
            Ok::<_, rusqlite::Error>(())
        })();
        match r {
            Ok(()) => {
                let _ = tx.commit();
            }
            Err(e) => eprintln!("Couldn't record a border monitoring cycle: {e}"),
        }
    }

    /// Samples from `since` on, oldest first.
    pub fn border_samples(&self, since: i64) -> Vec<BorderSample> {
        let c = self.rd();
        c.prepare("SELECT ts, pair, near_ms, far_ms FROM border_sample WHERE ts >= ?1 ORDER BY ts, pair")
            .and_then(|mut q| {
                q.query_map(params![since], |r| Ok(BorderSample { ts: r.get(0)?, pair: r.get(1)?, near_ms: r.get(2)?, far_ms: r.get(3)? }))
                    .map(|it| it.filter_map(Result::ok).collect::<Vec<_>>())
            })
            .unwrap_or_default()
    }

    /// When the newest border sample was recorded, by this process or any other.
    pub fn border_latest(&self) -> Option<i64> {
        let c = self.rd();
        c.query_row("SELECT MAX(ts) FROM border_sample", [], |r| r.get(0)).ok().flatten()
    }

    /// Drop samples before `before`, and pairs retired before it.
    pub fn border_prune(&self, before: i64) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("DELETE FROM border_sample WHERE ts < ?1", params![before]);
        let _ = c.execute("DELETE FROM border_pair WHERE retired_at IS NOT NULL AND retired_at < ?1", params![before]);
    }

    pub fn border_clear(&self) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute_batch("DELETE FROM border_sample; DELETE FROM border_pair;");
    }
}

impl Store {
    /// Run `f` on the database connection. For the network map's datasets, which keep their own SQL beside the code
    /// that reads them.
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&mut Connection) -> T) -> T {
        f(&mut self.conn.lock().unwrap())
    }

    /// Keep `body` as the one stored network map run.
    pub fn netmap_put(&self, ts: i64, body: &str) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("INSERT OR REPLACE INTO netmap_run(id, ts, body) VALUES(1, ?1, ?2)", params![ts, body]);
    }

    /// Whether a network map has been run.
    pub fn netmap_exists(&self) -> bool {
        self.rd().query_row("SELECT 1 FROM netmap_run WHERE id = 1", [], |_| Ok(())).optional().ok().flatten().is_some()
    }

    /// The stored network map run: when it was made, and its JSON.
    pub fn netmap_last(&self) -> Option<(i64, String)> {
        let c = self.rd();
        c.query_row("SELECT ts, body FROM netmap_run WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten()
    }

    /// Replace the whole prefix-to-network table with `rows` (prefix as a number, length, origin, whether several
    /// networks announce it), in one transaction: a failure leaves the old table, and so does no rows at all
    /// (`QueryReturnedNoRows`), since a download that parsed to nothing mustn't wipe it. Of two rows for one prefix,
    /// the first stays.
    pub fn pfx2as_replace(&self, rows: impl Iterator<Item = (u32, u8, u32, bool)>) -> rusqlite::Result<usize> {
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM pfx2as", [])?;
        let mut n = 0;
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO pfx2as(len, prefix, asn, moas) VALUES(?1,?2,?3,?4)")?;
            for (prefix, len, asn, moas) in rows {
                n += st.execute(params![len, prefix, asn, moas])?;
            }
        }
        if n == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(n)
    }

    /// [`Store::pfx2as_replace`] for the IPv6 table: the prefix is the masked network as a number, stored as its 16
    /// big-endian bytes.
    pub fn pfx2as6_replace(&self, rows: impl Iterator<Item = (u128, u8, u32, bool)>) -> rusqlite::Result<usize> {
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM pfx2as6", [])?;
        let mut n = 0;
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO pfx2as6(len, prefix, asn, moas) VALUES(?1,?2,?3,?4)")?;
            for (prefix, len, asn, moas) in rows {
                n += st.execute(params![len, &prefix.to_be_bytes()[..], asn, moas])?;
            }
        }
        if n == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(n)
    }

    /// Either prefix table is empty: fetched before any run.
    pub fn pfx2as_empty(&self) -> bool {
        self.rd().query_row(PFX2AS_EMPTY, [], |r| r.get(0)).unwrap_or(true)
    }

    /// Whether the IPv4 and the IPv6 prefix table each hold rows.
    pub fn pfx2as_filled(&self) -> (bool, bool) {
        self.rd()
            .query_row("SELECT EXISTS(SELECT 1 FROM pfx2as), EXISTS(SELECT 1 FROM pfx2as6)", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap_or((false, false))
    }

    /// Replace the whole AS-relationship table with `rows` (a, b, rel: -1 = a provides for b, 0 = peers), in one
    /// transaction: a failure leaves the old table. An empty `rows` is an error and leaves the old table.
    pub fn asrel_replace(&self, rows: &[(u32, u32, i8)]) -> rusqlite::Result<()> {
        if rows.is_empty() {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM asrel", [])?;
        {
            let mut st = tx.prepare("INSERT OR REPLACE INTO asrel(a, b, rel) VALUES(?1,?2,?3)")?;
            for (a, b, rel) in rows {
                st.execute(params![a, b, rel])?;
            }
        }
        tx.commit()
    }

    pub fn asrel_count(&self) -> usize {
        let c = self.rd();
        c.query_row("SELECT COUNT(*) FROM asrel", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize
    }

    /// Every stored pair with at least one side in `asns`, as stored.
    pub fn asrel_touching(&self, asns: &[u32]) -> Vec<(u32, u32, i8)> {
        let mut out = Vec::new();
        let c = self.rd();
        // Chunked to stay under SQLite's variable limit.
        for chunk in asns.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let Ok(mut st) = c.prepare(&format!("SELECT a, b, rel FROM asrel WHERE a IN ({marks}) OR b IN ({marks})")) else { continue };
            let args = chunk.iter().chain(chunk.iter());
            let Ok(rows) = st.query_map(rusqlite::params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) else { continue };
            out.extend(rows.flatten());
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// One server's answer (or failure) in one NTP monitoring cycle.
#[derive(Clone, Debug, PartialEq)]
pub struct NtpRow {
    pub ts: i64,
    pub server: String,
    pub offset_ms: Option<f64>,
    pub bound_ms: Option<f64>,
    pub delay_ms: Option<f64>,
    pub stratum: Option<u8>,
    pub ok: bool,
    /// Why there was no answer: a [`crate::ntp::ServerResult::error_kind`] name.
    pub kind: Option<String>,
    /// `truechimer` or `falseticker`, for servers that voted.
    pub sel: Option<String>,
}

/// What a cycle's consensus said about this computer's clock.
#[derive(Clone, Debug, PartialEq)]
pub struct NtpClockRow {
    pub ts: i64,
    pub median_ms: f64,
    pub bound_ms: f64,
    pub voters: u32,
    pub independent: u32,
}

/// See [`Store::monitor_record`].
fn record(tx: &Transaction<'_>, rows: &[MonitorRow]) -> rusqlite::Result<()> {
    let mut insert = tx
        .prepare_cached("INSERT INTO monitor(ts, resolver_id, test, us, ok, kind, via, cause, every) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)")?;
    for r in rows {
        insert.execute(params![r.ts, r.resolver_id, r.test, r.us, r.ok as i32, r.kind, r.via, r.cause.map(Cause::as_str), r.every])?;
    }
    // Each hour these samples fall in (normally just the current one), rebuilt whole.
    let hours: BTreeSet<i64> = rows.iter().map(|r| r.ts - r.ts.rem_euclid(HOUR_MS)).collect();
    let mut read = tx.prepare_cached("SELECT ts, resolver_id, us, ok, cause, every FROM monitor WHERE ts >= ?1 AND ts < ?2 ORDER BY ts")?;
    let mut put = tx.prepare_cached(PUT_HOUR)?;
    for h in hours {
        let mut done = Vec::new();
        let mut b = RollupBuilder::new(|r| done.push(r), |_, _| {});
        let mut q = read.query(params![h, h + HOUR_MS])?;
        while let Some(r) = q.next()? {
            let (ts, id, us, ok, cause, every) = sample(r)?;
            b.push(ts, id, us, ok, cause, every);
        }
        b.finish();
        for r in &done {
            put_hour(&mut put, r)?;
        }
    }
    // Outages: each resolver's cycles in these samples, oldest first, continue its open one.
    let mut cycles: BTreeMap<(&str, i64), CycleEnd> = BTreeMap::new();
    for r in rows {
        let c = cycles.entry((r.resolver_id.as_str(), r.ts)).or_insert(CycleEnd { ts: r.ts, answered: false, cause: None, every: None });
        c.answered |= r.ok;
        c.cause = c.cause.or(r.cause);
        c.every = c.every.or(r.every);
    }
    // A cut outage is closed for good, though it has no recovery.
    let mut open = tx.prepare_cached(
        "SELECT started, ended, cycles, shared, unclear FROM monitor_outage
         WHERE resolver_id = ?1 AND recovered IS NULL AND cut = 0 ORDER BY started DESC LIMIT 1",
    )?;
    let mut last_every = tx.prepare_cached("SELECT every FROM monitor WHERE ts = ?2 AND resolver_id = ?1 AND every IS NOT NULL LIMIT 1")?;
    let mut put = tx.prepare_cached(PUT_OUTAGE)?;
    let mut current: Option<(&str, OutageTracker)> = None;
    for ((id, _), c) in cycles {
        if current.as_ref().is_none_or(|(c, _)| *c != id) {
            if let Some((prev, t)) = current.take()
                && let Some(o) = t.current()
            {
                put_outage(&mut put, prev, &o)?;
            }
            let open = open
                .query_row(params![id], |r| {
                    Ok(Outage {
                        start: r.get(0)?,
                        end: r.get(1)?,
                        cycles: r.get(2)?,
                        recovered: None,
                        shared: r.get(3)?,
                        unclear: r.get(4)?,
                        cut: false,
                    })
                })
                .optional()?;
            let every = match &open {
                Some(o) => last_every.query_row(params![id, o.end], |r| r.get(0)).optional()?,
                None => None,
            };
            current = Some((id, OutageTracker { open, every }));
        }
        let (_, t) = current.as_mut().expect("set above");
        if let Some(ended) = t.cycle(c) {
            put_outage(&mut put, id, &ended)?;
        }
    }
    if let Some((id, t)) = current
        && let Some(o) = t.current()
    {
        put_outage(&mut put, id, &o)?;
    }
    Ok(())
}

/// Schema version 1: hourly rollups and outages from the raw samples already recorded, in one
/// streaming pass.
fn build_rollups(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch("DELETE FROM monitor_hour; DELETE FROM monitor_outage;")?;
    {
        let failed: RefCell<Option<rusqlite::Error>> = RefCell::new(None);
        let mut hours = tx.prepare_cached(PUT_HOUR)?;
        let mut outages = tx.prepare_cached(PUT_OUTAGE)?;
        let outages = RefCell::new(&mut outages);
        let mut trackers: Vec<(String, OutageTracker)> = Vec::new();
        let mut b = RollupBuilder::new(
            |r| {
                if let Err(e) = put_hour(&mut hours, &r) {
                    failed.borrow_mut().get_or_insert(e);
                }
            },
            |id, c| {
                let i = trackers.iter().position(|(t, _)| t == id).unwrap_or_else(|| {
                    trackers.push((id.to_owned(), OutageTracker::default()));
                    trackers.len() - 1
                });
                if let Some(o) = trackers[i].1.cycle(c)
                    && let Err(e) = put_outage(&mut outages.borrow_mut(), id, &o)
                {
                    failed.borrow_mut().get_or_insert(e);
                }
            },
        );
        let mut read = tx.prepare("SELECT ts, resolver_id, us, ok, cause, every FROM monitor ORDER BY ts")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let (ts, id, us, ok, cause, every) = sample(r)?;
            b.push(ts, id, us, ok, cause, every);
        }
        b.finish();
        for (id, t) in &trackers {
            if let Some(o) = t.current() {
                put_outage(&mut outages.borrow_mut(), id, &o)?;
            }
        }
        if let Some(e) = failed.into_inner() {
            return Err(e);
        }
    }
    tx.pragma_update(None, "user_version", 1)?;
    tx.commit()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!("recursa-store-{:x}.db", fastrand::u64(..)))
    }

    pub(crate) fn remove(path: &std::path::Path) {
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    /// A scratch database's path, removed with its WAL and index when dropped.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            remove(&self.0);
        }
    }

    fn ids(store: &Store) -> Vec<String> {
        store.list_runs(100).into_iter().map(|r| r.id).collect()
    }

    #[test]
    fn data_leaves_the_install_folder_once() {
        let root = std::env::temp_dir().join(format!("recursa-move-{:x}", fastrand::u64(..)));
        let (old, new) = (root.join("Recursa"), root.join("net.morisette.recursa"));
        std::fs::create_dir_all(old.join("rpki")).unwrap();
        for (name, body) in [("recursa.db", "db"), ("recursa.db-wal", "wal"), ("recursa.db-shm", ""), ("measure.lock", "")] {
            std::fs::write(old.join(name), body).unwrap();
        }
        std::fs::write(old.join("rpki").join("feed-console.bin"), "roas").unwrap();
        std::fs::write(old.join("recursa.exe"), "program").unwrap();

        move_data(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("recursa.db")).unwrap(), "db");
        assert_eq!(std::fs::read_to_string(new.join("recursa.db-wal")).unwrap(), "wal");
        assert!(!new.join("rpki").exists());
        let left: Vec<_> = std::fs::read_dir(&old).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["recursa.exe"], "only the program stays");

        // A database that turns up in the old folder later never replaces the one in use.
        std::fs::write(old.join("recursa.db"), "stale").unwrap();
        move_data(&old, &new);
        assert_eq!(std::fs::read_to_string(new.join("recursa.db")).unwrap(), "db");
        assert!(old.join("recursa.db").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_since_sees_commits_by_other_connections() {
        let path = temp_path();
        let a = Store::open(path.clone()).unwrap();
        let b = Store::open(path.clone()).unwrap();
        let mut seen = None;
        assert!(a.changed_since(&mut seen), "the first call");
        assert!(!a.changed_since(&mut seen), "nothing committed since");
        b.put("monitor", &true);
        assert!(a.changed_since(&mut seen), "another connection's commit");
        assert!(!a.changed_since(&mut seen));
        drop((a, b));
        remove(&path);
    }

    #[test]
    fn opening_drops_the_table_left_by_older_builds() {
        let path = temp_path();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE isp_checks(id INTEGER)").unwrap();
        let store = Store::open(path.clone()).unwrap();
        let n: i64 =
            store.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'isp_checks'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        drop(store);
        remove(&path);
    }

    #[test]
    fn opening_drops_the_old_route_origin_setting() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        store.put("rpki_local", &true);
        store.put("rpki_check", &false);
        store.put("rpki_feed_state", &"x");
        store.cache_put("ip:192.0.2.1", &serde_json::json!({}));
        store.cache_put("asn:192.0.2.1", &serde_json::json!({}));
        drop(store);
        let store = Store::open(path.clone()).unwrap();
        assert_eq!(
            (store.get::<bool>("rpki_local"), store.get::<bool>("rpki_check"), store.get::<String>("rpki_feed_state")),
            (None, None, None)
        );
        assert!(store.cache_get_any("ip:192.0.2.1").is_none() && store.cache_get_any("asn:192.0.2.1").is_some());
        drop(store);
        remove(&path);
    }

    #[test]
    fn opening_removes_the_route_origin_files_beside_the_database() {
        let dir = std::env::temp_dir().join(format!("recursa-rpki-{:x}", fastrand::u64(..)));
        std::fs::create_dir_all(dir.join("rpki")).unwrap();
        std::fs::write(dir.join("rpki").join("feed-console.bin"), "roas").unwrap();
        drop(Store::open(dir.join("recursa.db")).unwrap());
        assert!(!dir.join("rpki").exists());
        // A file that was never ours keeps the folder, and so does a `validator` folder beside a database that
        // isn't in the default place.
        std::fs::create_dir_all(dir.join("rpki").join("validator").join("rrdp")).unwrap();
        std::fs::write(dir.join("rpki").join("feed-ripe.bin"), "roas").unwrap();
        std::fs::write(dir.join("rpki").join("notes.txt"), "mine").unwrap();
        drop(Store::open(dir.join("recursa.db")).unwrap());
        let mut left: Vec<_> = std::fs::read_dir(dir.join("rpki")).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["notes.txt", "validator"]);
        // The cache goes where the folder is ours.
        remove_route_origin_files(&dir, true);
        assert!(!dir.join("rpki").join("validator").exists());
        assert!(dir.join("rpki").join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn border_pairs_retire_and_samples_prune() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        let pair = |far: &str| Pair {
            id: 0,
            cdn: "fastly".into(),
            target: "151.101.1.1".parse().unwrap(),
            near: "198.51.100.9".parse().unwrap(),
            near_ttl: 3,
            far: far.parse().unwrap(),
            far_ttl: 4,
            far_asn: Some(64501),
            far_holder: Some("TRANSIT".into()),
            home_asn: Some(64500),
            home_holder: Some("HOME".into()),
            kind: Kind::Via,
            found_at: 1_000,
            retired_at: None,
        };
        let a = store.border_insert_pair(&pair("203.0.113.5"));
        store.border_retire(a, 2_000);
        // Retiring again leaves the first time.
        store.border_retire(a, 9_000);
        let b = store.border_insert_pair(&pair("203.0.113.6"));
        assert!(a > 0 && b > a);
        let all = store.border_pairs(0);
        assert_eq!(all.iter().map(|p| (p.id, p.retired_at)).collect::<Vec<_>>(), [(a, Some(2_000)), (b, None)]);
        assert_eq!((all[0].far.to_string(), all[0].kind, all[0].far_holder.as_deref()), ("203.0.113.5".into(), Kind::Via, Some("TRANSIT")));
        assert_eq!((all[0].home_asn, all[0].home_holder.as_deref()), (Some(64500), Some("HOME")));
        // A row from before the columns existed reads back with none.
        store.conn.lock().unwrap().execute("UPDATE border_pair SET home_asn = NULL, home_holder = NULL WHERE id = ?1", params![b]).unwrap();
        let old = &store.border_pairs(0)[1];
        assert_eq!((old.home_asn, old.home_holder.as_deref()), (None, None));
        // Only the pair in use, past the retirement.
        assert_eq!(store.border_pairs(3_000).iter().map(|p| p.id).collect::<Vec<_>>(), [b]);

        let s = |ts: i64, pair: i64| BorderSample { ts, pair, near_ms: Some(5.0), far_ms: None };
        store.border_record(&[s(1_000, a), s(2_000, a), s(3_000, b)]);
        assert_eq!((store.border_latest(), store.border_samples(2_000).len()), (Some(3_000), 2));
        store.border_prune(2_500);
        assert_eq!(store.border_samples(0), [s(3_000, b)]);
        // The retired pair goes with its samples; the one in use stays.
        assert_eq!(store.border_pairs(0).iter().map(|p| p.id).collect::<Vec<_>>(), [b]);
        store.border_clear();
        assert!(store.border_pairs(0).is_empty() && store.border_latest().is_none());
        drop(store);
        remove(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_database_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let top = std::env::temp_dir().join(format!("recursa-dir-{:x}", fastrand::u64(..)));
        let path = top.join("Recursa").join("recursa.db");
        drop(Store::open(path.clone()).unwrap());
        for dir in [&top, &top.join("Recursa")] {
            assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700, "{}", dir.display());
        }
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn saved_runs_survive_clear_and_both_cleanup_rules() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        for (i, id) in ["r1", "r2", "r3", "r4", "r5"].iter().enumerate() {
            store.save_run(id, 1_000 * (i as i64 + 1), None, "done", &serde_json::json!({}), "{}").unwrap();
        }
        assert!(store.set_run_saved("r2", true));
        assert!(!store.set_run_saved("nope", true));
        assert!(store.list_runs(100).iter().find(|r| r.id == "r2").unwrap().saved);
        // Keep the last two unsaved runs: r2 is saved and doesn't count.
        assert_eq!(store.cleanup_runs(Some(2), None), 2);
        assert_eq!(ids(&store), ["r5", "r4", "r2"]);
        // Keep runs started at or after 5000: r4 goes, r2 is saved and stays.
        assert_eq!(store.cleanup_runs(None, Some(5_000)), 1);
        assert_eq!(ids(&store), ["r5", "r2"]);
        // Both rules off: nothing goes.
        assert_eq!(store.cleanup_runs(None, None), 0);
        // Clear all takes every unsaved run except the one named; unsaving r2 then lets it go.
        assert_eq!(store.clear_runs(Some("r5")), 0);
        assert_eq!(store.clear_runs(None), 1);
        assert_eq!(ids(&store), ["r2"]);
        assert!(store.has_run("r2") && !store.has_run("r5"));
        assert!(store.set_run_saved("r2", false));
        assert_eq!(store.clear_runs(None), 1);
        assert!(ids(&store).is_empty());
        remove(&path);
    }

    #[test]
    fn a_saved_mark_outlives_the_run_being_rewritten() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        store.save_run("r1", 1, None, "running", &serde_json::json!({}), "{}").unwrap();
        assert!(store.set_run_saved("r1", true));
        store.save_run("r1", 1, Some(2), "done", &serde_json::json!({}), "{}").unwrap();
        let rows = store.list_runs(1);
        assert!(rows[0].saved && rows[0].status == "done");
        remove(&path);
    }

    #[test]
    fn older_databases_get_the_saved_column() {
        let path = temp_path();
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE runs(id TEXT PRIMARY KEY, started_at INTEGER NOT NULL, finished_at INTEGER,
                   status TEXT NOT NULL, summary TEXT NOT NULL, body TEXT NOT NULL);
                 INSERT INTO runs VALUES('old', 1, 2, 'done', '{}', '{}');",
            )
            .unwrap();
        }
        let store = Store::open(path.clone()).unwrap();
        let rows = store.list_runs(10);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].saved);
        assert!(store.set_run_saved("old", true));
        // Its runs predate saving, so cleanup starts switched off.
        assert_eq!(store.setting("housekeeping").unwrap(), Some(serde_json::json!({ "keep_runs": null, "keep_days": null })));
        drop(store);
        // Opening again leaves the column and the mark alone.
        let store = Store::open(path.clone()).unwrap();
        assert!(store.list_runs(10)[0].saved);
        remove(&path);
    }

    #[test]
    fn a_version_1_monitoring_database_only_gains_columns() {
        let path = temp_path();
        let hour = 1_700_000_000_000 / 3_600_000;
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE monitor(ts INTEGER NOT NULL, resolver_id TEXT NOT NULL, test TEXT NOT NULL, us INTEGER, ok INTEGER NOT NULL);
                 CREATE TABLE monitor_hour(hour INTEGER NOT NULL, resolver_id TEXT NOT NULL, n INTEGER NOT NULL, ok INTEGER NOT NULL,
                   cycles INTEGER NOT NULL, up INTEGER NOT NULL, first_ts INTEGER NOT NULL, last_ts INTEGER NOT NULL, lat BLOB NOT NULL,
                   PRIMARY KEY(hour, resolver_id)) WITHOUT ROWID;
                 CREATE TABLE monitor_outage(resolver_id TEXT NOT NULL, started INTEGER NOT NULL, ended INTEGER NOT NULL,
                   cycles INTEGER NOT NULL, recovered INTEGER, PRIMARY KEY(resolver_id, started)) WITHOUT ROWID;
                 INSERT INTO monitor_hour VALUES(1, 'alpha', 6, 3, 2, 1, 10, 20, x'');
                 INSERT INTO monitor_outage VALUES('alpha', 10, 20, 2, NULL);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let store = Store::open(path.clone()).unwrap();
        let version: i64 = store.conn.lock().unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, 2);
        let mut hours = Vec::new();
        store.monitor_rollups(0, |r| hours.push((r.hour, r.n, r.ok, r.cycles, r.shared, r.shared_n, r.unclear, r.covered)));
        assert_eq!(hours, [(1, 6, 3, 2, 0, 0, 0, 0)]);
        let outages = store.monitor_outages(0);
        assert_eq!(outages.len(), 1);
        assert_eq!((outages[0].1.cycles, outages[0].1.shared, outages[0].1.unclear, outages[0].1.cut), (2, 0, 0, false));
        let row = |ts: i64, ok: bool| MonitorRow {
            ts,
            resolver_id: "alpha".into(),
            test: "cached".into(),
            us: ok.then_some(900),
            ok,
            kind: None,
            via: None,
            cause: None,
            every: Some(60_000),
        };
        store.monitor_record(&[row(hour * 3_600_000 + 1, true)]);
        let mut n = 0;
        store.monitor_rollups(hour, |r| n += r.n);
        assert_eq!(n, 1);
        drop(store);
        // Opening again changes nothing.
        let store = Store::open(path.clone()).unwrap();
        assert_eq!(store.monitor_outages(0).len(), 1);
        remove(&path);
    }

    #[test]
    fn legacy_system_history_is_rekeyed_once() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        {
            let c = store.conn.lock().unwrap();
            for id in ["system-0", "system-1", "system-2", "cloudflare", "system:10.0.0.9"] {
                c.execute("INSERT INTO monitor(ts, resolver_id, test, ok) VALUES(1, ?1, 't', 1)", params![id]).unwrap();
                c.execute("INSERT INTO monitor_hour VALUES(0, ?1, 1, 1, 1, 1, 1, 1, x'', 0, 0, 0, 0)", params![id]).unwrap();
                c.execute("INSERT INTO monitor_outage VALUES(?1, 1, 2, 1, NULL, 0, 0, 0)", params![id]).unwrap();
            }
        }
        let ids = |t: &str| -> Vec<String> {
            let c = store.conn.lock().unwrap();
            let mut q = c.prepare(&format!("SELECT resolver_id FROM {t} ORDER BY resolver_id")).unwrap();
            q.query_map([], |r| r.get(0)).unwrap().flatten().collect()
        };
        let renames =
            |a: &str, b: &str| vec![("system-0".to_owned(), format!("system:{a}")), ("system-1".to_owned(), format!("system:{b}"))];
        assert!(store.monitor_rekey(&renames("192.168.1.1", "192.168.1.2")));
        for t in ["monitor", "monitor_hour", "monitor_outage"] {
            assert_eq!(ids(t), ["cloudflare", "system-2", "system:10.0.0.9", "system:192.168.1.1", "system:192.168.1.2"], "{t}");
        }
        // Done: another network's addresses change nothing.
        assert!(store.monitor_rekey(&renames("10.1.1.1", "10.1.1.2")));
        assert_eq!(ids("monitor_hour").len(), 5);
        assert!(!ids("monitor_hour").iter().any(|i| i.contains("10.1.1")));
        drop(store);
        // A new database has nothing to move, but is marked all the same.
        let path2 = temp_path();
        let fresh = Store::open(path2.clone()).unwrap();
        assert!(fresh.monitor_rekey(&renames("192.168.1.1", "192.168.1.2")));
        assert_eq!(fresh.setting(SYSTEM_KEYED).unwrap(), Some(serde_json::json!(true)));
        remove(&path);
        remove(&path2);
    }

    #[test]
    fn a_database_from_a_newer_version_is_refused_untouched() {
        let path = temp_path();
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE pfx2as(x); PRAGMA user_version = 3;").unwrap();
        let before = std::fs::read(&path).unwrap();
        let Err(e) = Store::open(path.clone()) else { panic!("opened a newer database") };
        assert_eq!(e.to_string(), "A newer version of Recursa has used it. Update Recursa to open it.");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        remove(&path);
    }

    #[test]
    fn an_empty_or_new_database_keeps_the_default_cleanup() {
        let path = temp_path();
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE runs(id TEXT PRIMARY KEY, started_at INTEGER NOT NULL, finished_at INTEGER,
                   status TEXT NOT NULL, summary TEXT NOT NULL, body TEXT NOT NULL);",
            )
            .unwrap();
        }
        assert_eq!(Store::open(path.clone()).unwrap().setting("housekeeping").unwrap(), None);
        remove(&path);
        let path = temp_path();
        assert_eq!(Store::open(path.clone()).unwrap().setting("housekeeping").unwrap(), None);
        remove(&path);
    }

    #[test]
    fn netmap_tables_replace_wholesale_and_keep_one_run() {
        let path = temp_path();
        let store = Store::open(path.clone()).unwrap();
        let rows = |t: &str| -> Vec<(u8, u32, bool)> {
            store.with_conn(|c| {
                let mut st = c.prepare(&format!("SELECT len, asn, moas FROM {t}")).unwrap();
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
            })
        };
        // The prefix table is swapped in one go: the second load leaves none of the first, and of two rows for one
        // prefix the first stays. Either table empty counts as empty.
        assert!(store.pfx2as_empty());
        assert_eq!(store.pfx2as_replace([(0x0800_0000, 8, 1, false), (0x0808_0800, 24, 15169, true)].into_iter()).unwrap(), 2);
        assert_eq!(store.pfx2as_replace([(0x0102_0300, 24, 7, false), (0x0102_0300, 24, 8, false)].into_iter()).unwrap(), 1);
        assert_eq!(rows("pfx2as"), [(24, 7, false)]);
        assert!(store.pfx2as_empty());
        // The IPv6 table is the same, with 16-byte prefixes.
        let net6 = 0x2001_0db8_u128 << 96;
        assert_eq!(store.pfx2as6_replace([(net6, 32, 1, false), (net6 | (1 << 80), 48, 2, true)].into_iter()).unwrap(), 2);
        assert_eq!(store.pfx2as6_replace([(net6 | (1 << 80), 48, 7, true)].into_iter()).unwrap(), 1);
        assert_eq!(rows("pfx2as6"), [(48, 7, true)]);
        assert!(!store.pfx2as_empty());
        // The relationship table is swapped whole too, and read by either side.
        store.asrel_replace(&[(9, 9, 0)]).unwrap();
        store.asrel_replace(&[(1299, 64500, -1), (2906, 64500, 0), (6461, 20055, -1)]).unwrap();
        assert_eq!(store.asrel_count(), 3);
        // An empty replacement is refused and the old table survives.
        assert!(store.asrel_replace(&[]).is_err());
        assert_eq!(store.asrel_count(), 3);
        assert_eq!(store.asrel_touching(&[64500]), [(1299, 64500, -1), (2906, 64500, 0)]);
        assert_eq!(store.asrel_touching(&[1299, 20055]), [(1299, 64500, -1), (6461, 20055, -1)]);
        assert!(store.asrel_touching(&[7]).is_empty() && store.asrel_touching(&[]).is_empty());
        // Only the last run is kept.
        assert_eq!(store.netmap_last(), None);
        store.netmap_put(10, "{\"a\":1}");
        store.netmap_put(20, "{\"a\":2}");
        assert_eq!(store.netmap_last(), Some((20, "{\"a\":2}".to_string())));
        // The PeeringDB tables exist and start empty.
        for t in ["ix", "ixpfx", "netixlan", "fac", "netfac", "net"] {
            let n: i64 = store.with_conn(|c| c.query_row(&format!("SELECT COUNT(*) FROM pdb_{t}"), [], |r| r.get(0)).unwrap());
            assert_eq!(n, 0, "{t}");
        }
        drop(store);
        remove(&path);
    }

    #[test]
    fn opening_rekeys_the_prefix_tables_of_older_builds() {
        let files = Scratch(temp_path());
        const OLD_INDEXES: &str =
            "CREATE INDEX pfx2as_len_prefix ON pfx2as(len, prefix); CREATE INDEX pfx2as6_len_prefix ON pfx2as6(len, prefix)";
        {
            let c = Connection::open(&files.0).unwrap();
            c.execute_batch(
                "CREATE TABLE pfx2as(prefix INTEGER NOT NULL, len INTEGER NOT NULL, asn INTEGER NOT NULL, moas INTEGER NOT NULL);
                 CREATE TABLE pfx2as6(prefix BLOB NOT NULL, len INTEGER NOT NULL, asn INTEGER NOT NULL, moas INTEGER NOT NULL);
                 INSERT INTO pfx2as VALUES(134217728, 8, 1, 0);
                 CREATE TABLE settings(key TEXT PRIMARY KEY, body TEXT NOT NULL);
                 INSERT INTO settings VALUES('other', '2')",
            )
            .unwrap();
            c.execute_batch(OLD_INDEXES).unwrap();
            for k in attr::SETTINGS {
                c.execute("INSERT INTO settings VALUES(?1, '1')", params![k]).unwrap();
            }
        }
        // Every table and index on the prefix tables, with its SQL.
        fn schema(store: &Store) -> Vec<(String, String)> {
            store.with_conn(|c| {
                let mut st = c.prepare("SELECT name, sql FROM sqlite_master WHERE tbl_name LIKE 'pfx2as%' ORDER BY name").unwrap();
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
            })
        }
        let keyed = |store: &Store| {
            let schema = schema(store);
            assert_eq!(schema.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["pfx2as", "pfx2as6"]);
            assert!(schema.iter().all(|(_, sql)| sql.ends_with("WITHOUT ROWID")), "{schema:?}");
        };
        // The unkeyed tables of an older build go, rows, indexes and fetch record and all; keyed ones take their place.
        let store = Store::open(files.0.clone()).unwrap();
        keyed(&store);
        assert!(store.pfx2as_empty());
        assert!(attr::SETTINGS.into_iter().all(|k| store.get::<i64>(k).is_none()));
        assert_eq!(store.get::<i64>("other"), Some(2));
        // A keyed table survives reopening, and an older build's run on it only adds the indexes back.
        store.pfx2as_replace([(0x0800_0000, 8, 1, false)].into_iter()).unwrap();
        store.pfx2as6_replace([(0x2001_0db8_u128 << 96, 32, 1, false)].into_iter()).unwrap();
        store.with_conn(|c| c.execute_batch(OLD_INDEXES).unwrap());
        drop(store);
        let store = Store::open(files.0.clone()).unwrap();
        keyed(&store);
        assert!(!store.pfx2as_empty());
    }

    #[test]
    fn clear_empties_the_tables_and_compact_gives_the_space_back() {
        let files = Scratch(temp_path());
        let store = Store::open(files.0.clone()).unwrap();
        let count = |t: &str| -> i64 { store.with_conn(|c| c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap()) };
        store.pfx2as_replace((1..50_000u32).map(|i| (i << 12, 20, i, false))).unwrap();
        store.netmap_put(10, "{}");
        for (k, v) in [("a", 1), ("b", 2), ("keep", 3)] {
            store.put(k, &v);
        }
        let before = store.file_size();
        // Clear Cache empties the downloaded tables and forgets the settings named; history and the rest stay.
        store.clear(false, &["a"], "keep").unwrap();
        assert_eq!((count("pfx2as"), count("netmap_run")), (0, 1));
        assert_eq!((store.get::<i64>("a"), store.get::<i64>("b"), store.get::<i64>("keep")), (None, Some(2), Some(3)));
        // The rows' space comes back once compacted.
        store.compact().unwrap();
        let after = store.file_size();
        assert!(after < before, "{after} >= {before}");
        // Clear All empties the history too, and every setting but the one kept.
        store.clear(true, &[], "keep").unwrap();
        assert_eq!(count("netmap_run"), 0);
        assert_eq!((store.get::<i64>("b"), store.get::<i64>("keep")), (None, Some(3)));
    }

    #[test]
    fn close_leaves_no_journal_beside_the_database() {
        let files = Scratch(temp_path());
        let store = Store::open(files.0.clone()).unwrap();
        store.put("k", &1);
        let wal = PathBuf::from(format!("{}-wal", files.0.display()));
        assert!(std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0));
        store.close();
        assert!(!wal.exists());
        assert_eq!(Store::open(files.0.clone()).unwrap().get::<i64>("k"), Some(1));
    }
}
