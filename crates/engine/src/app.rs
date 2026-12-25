//! Application state and the API every front end shares.
//!
//! The CLI's HTTP server and the desktop app's IPC bridge both route REST-style calls
//! through [`AppState::call`], so the two transports can't drift apart. Only the live
//! event stream and file export differ per transport, and both build on
//! [`RunHandle::subscribe`] and [`AppState::export`].

use crate::bench::{self, RunConfig, RunHandle};
use crate::border::{self, BorderMonitorConfig};
use crate::calibrate::Calibration;
use crate::catalog::{self, Resolver};
use crate::intel::{self, Intel, V6State};
use crate::lock;
use crate::monitor::{self, MonitorConfig};
use crate::ntp_monitor::{self, NtpMonitorConfig};
use crate::resolve::Resolve;
use crate::store::{self, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};

pub struct AppState {
    /// What this build can do; sent to the UI in the bootstrap.
    pub caps: crate::caps::Caps,
    pub store: Arc<Store>,
    pub intel: Arc<Intel>,
    pub measuring: Arc<AtomicBool>,
    pub run_active: Arc<AtomicBool>,
    pub runs: Mutex<HashMap<String, Arc<RunHandle>>>,
    pub active_run: Mutex<Option<String>>,
    pub system: Arc<RwLock<Vec<IpAddr>>>,
    /// What each local resolver (the system's, or one added by hand) turned out to be: a forwarder (dnsmasq,
    /// Pi-hole, the gateway's DNS proxy) with its description, or none. Filled in by `detect_forwarders`.
    pub forwarders: RwLock<HashMap<IpAddr, Option<String>>>,
    /// Where each monitored resolver's lookups reach authoritative servers from, by resolver id. Memory only; kept by the
    /// monitoring loop.
    pub(crate) monitor_egress: RwLock<HashMap<String, crate::attribution::Egress>>,
    /// This process's monitoring loop has looked egress up, so the map is what the cycles are judged by.
    pub(crate) monitor_egress_asked: AtomicBool,
    pub vantage: RwLock<Value>,
    pub interception: RwLock<Value>,
    /// The last DNS leak test, null until one has run.
    pub leak: RwLock<Value>,
    pub calibration: RwLock<Option<Calibration>>,
    /// The NTP run in progress, or the last one finished.
    pub ntp: Mutex<Option<NtpRun>>,
    /// Monitoring settings; front ends can `subscribe` to hear about changes.
    pub monitor: watch::Sender<MonitorConfig>,
    pub ntp_monitor: watch::Sender<NtpMonitorConfig>,
    pub border_monitor: watch::Sender<BorderMonitorConfig>,
    /// The network generation: bumped when the network is read again after a change, so the monitors start afresh and the
    /// front ends re-read `env`. A missing AS filled in later notifies subscribers without a bump.
    pub network: watch::Sender<u64>,
    /// Which network this is and when a change counts; see [`crate::netwatch`].
    pub(crate) netwatch: Mutex<crate::netwatch::Debounce>,
    /// The last edge roll call of this process, for the Network page and the border monitor's targets. Memory only.
    pub edges: Mutex<Option<crate::edge::RollCall>>,
    /// The network map's progress and cancel flag (see [`crate::netmap`]).
    pub netmap: crate::netmap::State,
    /// Bumped when NTP monitoring is switched off or its record cleared, so a cycle in flight knows to record nothing.
    pub ntp_epoch: AtomicU64,
    /// The live threat-feed hosts the Deep Dive's blocking check last used (see [`crate::deepdive::LiveSample`]).
    pub live_sample: Mutex<Option<crate::deepdive::LiveSample>>,
    /// The background tasks (detection, the monitoring loops), aborted by [`AppState::close`].
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The detection tasks in flight, stopped when [`AppState::detect_network`] starts over.
    detection: Mutex<Vec<AbortHandle>>,
    closing: AtomicBool,
}

/// A flag set for as long as this lives. Dropping it clears the flag, so a handler dropped mid-await (a closed
/// connection) can't leave `run_active` or `measuring` set for every later run.
pub(crate) struct FlagGuard(Option<Arc<AtomicBool>>);

impl FlagGuard {
    /// Claims `flag` if nobody holds it.
    pub(crate) fn claim(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok().then(|| FlagGuard(Some(flag.clone())))
    }

    pub(crate) fn set(flag: &Arc<AtomicBool>) -> Self {
        flag.store(true, Ordering::SeqCst);
        FlagGuard(Some(flag.clone()))
    }

    /// Leaves the flag set: whoever takes over clears it.
    fn hand_off(mut self) {
        self.0 = None;
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            f.store(false, Ordering::SeqCst);
        }
    }
}

/// What a measurement holds until it ends: the `measuring` flag, this process's run slot and the machine-wide
/// measure lock (see [`AppState::claim_measuring`]).
type Held = (FlagGuard, FlagGuard, lock::Guard);

/// Sets the flag when dropped: work given the flag stops once the one waiting on it is gone.
pub(crate) struct StopOnDrop(pub Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// An API failure: an HTTP status code (kept over IPC too) and a message for people.
#[derive(Debug, Serialize)]
pub struct ApiError {
    pub status: u16,
    pub error: String,
}

impl ApiError {
    pub fn new(status: u16, error: impl Into<String>) -> Self {
        ApiError { status, error: error.into() }
    }
}

/// A run serialized for saving to a file.
pub struct Export {
    pub filename: String,
    pub mime: &'static str,
    pub body: String,
}

/// The built-in catalog, parsed once: [`catalog::builtin`] is pure, so every call would give the same entries.
pub(crate) fn builtin() -> &'static [Resolver] {
    static BUILTIN: OnceLock<Vec<Resolver>> = OnceLock::new();
    BUILTIN.get_or_init(catalog::builtin)
}

/// The monitoring setting as saved, if there is one and it parses.
fn stored_monitor(store: &Store) -> rusqlite::Result<Option<MonitorConfig>> {
    store.read::<MonitorConfig>("monitor").map(|c| c.map(MonitorConfig::clamped))
}

/// Apply a setting as saved, or the default once its row is gone (Clear All Data) or doesn't parse, when it differs
/// from what subscribers have. A read that failed (the database busy or closed) changes nothing: the row may well
/// still be there.
fn reload<T: Clone + PartialEq + Default>(tx: &watch::Sender<T>, saved: rusqlite::Result<Option<T>>) {
    let Ok(saved) = saved else { return };
    let new = saved.unwrap_or_default();
    tx.send_if_modified(|c| {
        if *c == new {
            return false;
        }
        *c = new;
        true
    });
}

/// What GET `/monitor` and GET `/ntp/monitor` answer.
#[derive(Serialize)]
struct MonitorResp<C, H> {
    config: C,
    last: Option<i64>,
    history: H,
}

/// Automatic cleanup of unsaved runs. `None` switches a rule off; saved runs are never counted or removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Housekeeping {
    /// Keep this many of the newest unsaved runs.
    pub keep_runs: Option<u32>,
    /// Keep unsaved runs started within this many days.
    pub keep_days: Option<u32>,
}

impl Default for Housekeeping {
    fn default() -> Self {
        // A run is a few hundred KB; 50 of them is a season of weekly runs and a few MB of
        // database. 90 days is as far back as a resolver comparison stays current.
        Housekeeping { keep_runs: Some(50), keep_days: Some(90) }
    }
}

impl Housekeeping {
    fn clamped(mut self) -> Self {
        self.keep_runs = self.keep_runs.map(|n| n.clamp(1, 10_000));
        self.keep_days = self.keep_days.map(|d| d.clamp(1, 3_650));
        self
    }
}

/// The setting that lets Recursa ask GitHub for the latest release. On unless switched off.
const UPDATE_CHECK: &str = "update_check";

/// The housekeeping setting as saved, else the default.
fn stored_housekeeping(store: &Store) -> Housekeeping {
    store.get::<Housekeeping>("housekeeping").map(Housekeeping::clamped).unwrap_or_default()
}

fn stored_ntp_monitor(store: &Store) -> rusqlite::Result<Option<NtpMonitorConfig>> {
    store.read::<NtpMonitorConfig>("ntp_monitor").map(|c| c.map(NtpMonitorConfig::clamped))
}

fn stored_border_monitor(store: &Store) -> rusqlite::Result<Option<BorderMonitorConfig>> {
    store.read::<BorderMonitorConfig>("border_monitor").map(|c| c.map(BorderMonitorConfig::clamped))
}

/// The settings a cache clear forgets: where the downloaded reference data came from and when.
fn forgotten_settings() -> Vec<&'static str> {
    [&crate::netmap::attr::SETTINGS[..], &[crate::netmap::asrel::SOURCE, crate::netmap::asrel::FETCHED_AT][..]].concat()
}

/// Remove the `isp` folder older builds left in the data folder, and say how many bytes it took. Only beside the
/// shared database (`shared`): beside one opened elsewhere, a folder of that name may be someone else's.
fn remove_leftovers(dir: &Path, shared: bool) -> u64 {
    let isp = dir.join("isp");
    if !shared || !isp.is_dir() {
        return 0;
    }
    let n = store::dir_size(&isp);
    if std::fs::remove_dir_all(&isp).is_ok() { n } else { 0 }
}

/// The first 56 bits of a global IPv6 address, as its top seven bytes.
fn prefix56(a: std::net::Ipv6Addr) -> Option<[u8; 7]> {
    let o = a.octets();
    (o[0] & 0xe0 == 0x20).then(|| o[..7].try_into().unwrap())
}

/// Each IPv6 address in `text` that lies in `net`, as (start, end) byte offsets. Addresses are found by trying the
/// runs of hex digits, colons and dots, so one written after a word ("via 2001:db8::1") or in brackets is found too.
fn v6_in(text: &str, net: [u8; 7]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let start = rest.find(|c: char| c.is_ascii_hexdigit() || c == ':').map_or(text.len(), |k| i + k);
        let run = text[start..].find(|c: char| !(c.is_ascii_hexdigit() || c == ':' || c == '.')).map_or(text.len(), |k| start + k);
        i = run.max(start + 1);
        let tok = &text[start..run];
        if tok.matches(':').count() < 2 {
            continue;
        }
        'scan: for a in 0..tok.len() {
            for b in (a + 2..=tok.len()).rev() {
                if let Ok(ip) = tok[a..b].parse::<std::net::Ipv6Addr>() {
                    if ip.octets()[..7] == net {
                        found.push((start + a, start + b));
                    }
                    i = start + b;
                    break 'scan;
                }
            }
        }
    }
    found
}

/// What stands in for an address of this network's own prefix: a system resolver, a trace hop, or the network.
fn scrub_v6(v: &mut Value, net: [u8; 7], role: &str) {
    match v {
        Value::String(s) => {
            let spans = v6_in(s, net);
            if spans.is_empty() {
                return;
            }
            if spans.len() == 1 && spans[0] == (0, s.len()) {
                *s = role.to_string();
                return;
            }
            let mut out = String::new();
            let mut at = 0;
            for (a, b) in spans {
                out.push_str(&s[at..a]);
                out.push_str("this network");
                at = b;
            }
            out.push_str(&s[at..]);
            *s = out;
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scrub_v6(x, net, role)),
        Value::Object(o) => {
            let own = if o.get("group").and_then(Value::as_str) == Some("system") {
                "system resolver".to_string()
            } else if let (Some(ttl), true) = (o.get("ttl").and_then(Value::as_u64), o.contains_key("addrs")) {
                format!("hop {ttl}")
            } else {
                role.to_string()
            };
            o.values_mut().for_each(|x| scrub_v6(x, net, &own));
        }
        _ => {}
    }
}

/// Replaces every address inside this network's own IPv6 /56 (the run's `env.vantage.ipv6`) with what it was: a system
/// resolver, a trace hop or just "this network". Public addresses and IPv4 stay. Nothing to do without a global address.
fn scrub_own_prefix(run: &mut Value) {
    let net =
        run.pointer("/env/vantage/ipv6").and_then(Value::as_str).and_then(|a| a.parse::<std::net::Ipv6Addr>().ok()).and_then(prefix56);
    if let Some(net) = net {
        scrub_v6(run, net, "this network");
        // A resolver added by hand has its address in its id, with dashes for colons.
        let mut ids: Vec<String> = Vec::new();
        for r in run["resolvers"].as_array().into_iter().flatten() {
            for id in ["id", "custom_id"].iter().filter_map(|k| r[*k].as_str()) {
                let ip = id.strip_prefix("custom-").and_then(|a| a.replace('-', ":").parse::<std::net::Ipv6Addr>().ok());
                if ip.is_some_and(|ip| ip.octets()[..7] == net) && !ids.iter().any(|x| x == id) {
                    ids.push(id.to_string());
                }
            }
        }
        if !ids.is_empty() {
            rename_ids(run, &ids);
        }
    }
}

/// Replaces each of `ids`, as a value or a key, with "custom-own-1" and so on, so rows still join.
fn rename_ids(v: &mut Value, ids: &[String]) {
    let new = |s: &str| ids.iter().position(|id| id == s).map(|i| format!("custom-own-{}", i + 1));
    match v {
        Value::String(s) => {
            if let Some(n) = new(s) {
                *s = n;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| rename_ids(x, ids)),
        Value::Object(o) => {
            for (k, mut x) in std::mem::take(o) {
                rename_ids(&mut x, ids);
                o.insert(new(&k).unwrap_or(k), x);
            }
        }
        _ => {}
    }
}

/// Version of a run's exported JSON and CSV. Raised when a field is renamed or removed, or changes meaning.
const RUN_SCHEMA_VERSION: u32 = 1;

/// A run as its exported JSON: versioned, and without what [`leave_out_network`] removes.
pub fn run_export(mut run: Value) -> Value {
    leave_out_network(&mut run);
    if let Some(o) = run.as_object_mut() {
        o.insert("schema_version".into(), RUN_SCHEMA_VERSION.into());
    }
    run
}

/// An export is made to be shared, so it leaves out the database path (it names the home folder), the public address
/// and any other address of this network's IPv6 prefix.
fn leave_out_network(run: &mut Value) {
    scrub_own_prefix(run);
    if let Some(env) = run.get_mut("env").and_then(Value::as_object_mut) {
        env.remove("db");
        if let Some(v) = env.get_mut("vantage").and_then(Value::as_object_mut) {
            v.remove("ipv4");
            v.remove("ipv6");
            if let Some(n) = v.get_mut("network").and_then(Value::as_object_mut) {
                n.remove("ip");
            }
        }
    }
}

impl AppState {
    /// Open the database and build the state. `calibrate` measures the timing floor first;
    /// otherwise [`AppState::start_background`] does it. `caps` is the host's row of [`crate::caps::BUILDS`].
    pub fn open(db: Option<PathBuf>, calibrate: bool, caps: crate::caps::Caps) -> Result<Arc<Self>, String> {
        #[cfg(windows)]
        if db.is_none() {
            store::leave_install_folder();
        }
        let path = db.unwrap_or_else(store::default_path);
        let store = Arc::new(Store::open(path.clone()).map_err(|e| format!("{}: {e}", path.display()))?);
        let measuring = Arc::new(AtomicBool::new(false));
        let system = Arc::new(RwLock::new(crate::sysdns::discover()));
        let intel = Arc::new(Intel::new(store.clone(), measuring.clone(), system.clone()));
        let monitor_cfg = stored_monitor(&store).ok().flatten().unwrap_or_default();
        let ntp_monitor_cfg = stored_ntp_monitor(&store).ok().flatten().unwrap_or_default();
        let border_monitor_cfg = stored_border_monitor(&store).ok().flatten().unwrap_or_default();
        Ok(Arc::new(AppState {
            caps,
            store,
            intel,
            measuring,
            run_active: Arc::new(AtomicBool::new(false)),
            runs: Mutex::new(HashMap::new()),
            active_run: Mutex::new(None),
            system,
            forwarders: RwLock::new(HashMap::new()),
            monitor_egress: RwLock::new(HashMap::new()),
            monitor_egress_asked: AtomicBool::new(false),
            vantage: RwLock::new(Value::Null),
            interception: RwLock::new(Value::Null),
            leak: RwLock::new(Value::Null),
            calibration: RwLock::new(calibrate.then(|| crate::calibrate::run(crate::calibrate::STARTUP_SAMPLES).ok()).flatten()),
            ntp: Mutex::new(None),
            monitor: watch::Sender::new(monitor_cfg),
            ntp_monitor: watch::Sender::new(ntp_monitor_cfg),
            border_monitor: watch::Sender::new(border_monitor_cfg),
            network: watch::Sender::new(0),
            netwatch: Mutex::new(Default::default()),
            edges: Mutex::new(None),
            netmap: crate::netmap::State::default(),
            ntp_epoch: AtomicU64::new(0),
            live_sample: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            detection: Mutex::new(Vec::new()),
            closing: AtomicBool::new(false),
        }))
    }

    /// Keep `task` to abort on close; aborted at once if that has happened.
    fn track(&self, task: JoinHandle<()>) {
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|t| !t.is_finished());
        if self.closing.load(Ordering::SeqCst) { task.abort() } else { tasks.push(task) }
    }

    /// Look at the network afresh: the vantage point, interception, DNS leak and the local forwarders, forgetting what was
    /// found before. At start, and when Clear All Data takes everything back to a fresh install. A detection still
    /// going is stopped first, so it can't write what it found over the fresh one.
    pub(crate) fn detect_network(self: &Arc<Self>) {
        let mut detection = self.detection.lock().unwrap();
        for task in detection.drain(..) {
            task.abort();
        }
        *self.vantage.write().unwrap() = Value::Null;
        *self.interception.write().unwrap() = Value::Null;
        *self.leak.write().unwrap() = Value::Null;
        self.forwarders.write().unwrap().clear();
        let forwarders = {
            let app = self.clone();
            // The vantage first: the forwarders' gateway test compares against its public address.
            async move {
                detect_vantage(app.clone()).await;
                detect_forwarders(&app).await
            }
        };
        for task in [tokio::spawn(detect_interception(self.clone())), tokio::spawn(detect_leak(self.clone())), tokio::spawn(forwarders)] {
            detection.push(task.abort_handle());
            self.track(task);
        }
    }

    /// The computer is on another network: read the system resolvers again and everything learnt about the old one goes, as
    /// at a fresh start.
    pub(crate) fn network_changed(self: &Arc<Self>, resolvers: Vec<IpAddr>) {
        *self.system.write().unwrap() = resolvers;
        *self.edges.lock().unwrap() = None;
        self.monitor_egress.write().unwrap().clear();
        self.monitor_egress_asked.store(false, Ordering::Relaxed);
        crate::cymru::forget();
        self.detect_network();
        self.network.send_modify(|g| *g += 1);
    }

    /// Start the background work a long-lived front end needs: calibration if it hasn't
    /// run yet, then vantage, interception and DNS leak detection and the monitoring loop.
    /// Calibration goes first so none of our own traffic disturbs it. Needs a Tokio runtime.
    pub fn start_background(self: &Arc<Self>) {
        let app = self.clone();
        self.track(tokio::spawn(async move {
            if app.calibration.read().unwrap().is_none()
                && let Ok(Ok(c)) = tokio::task::spawn_blocking(|| crate::calibrate::run(crate::calibrate::STARTUP_SAMPLES)).await
            {
                *app.calibration.write().unwrap() = Some(c);
            }
            // Old runs go while nothing is measuring, here or in another process; else the
            // next run's end does it.
            if let Some(_measuring) = lock::try_lock(&lock::measure_path()) {
                app.cleanup_runs();
            }
            app.detect_network();
            app.track(ntp_monitor::spawn(app.clone()));
            app.track(border::spawn(app.clone()));
            app.track(monitor::spawn(app.clone()));
            app.track(crate::netwatch::spawn(app.clone()));
            // The map's tables, empty after an update, are fetched now rather than by the next map, which would wait for
            // them. Only once a map has been run: the first one asks before anything is downloaded.
            // The same for PeeringDB's network names, which a database synced before they were added doesn't have.
            if crate::netmap::tables_missing(&app.store)
                || (app.store.get::<bool>(crate::netmap::pdb::ACCEPTED) == Some(true) && !crate::netmap::pdb::Pdb::net_synced(&app.store))
            {
                crate::netmap::refresh_in_background(&app);
            }
        }));
    }

    /// A download of ours is going: one of the map's tables. The probes wait it out, since it would skew them.
    pub fn downloading(&self) -> bool {
        self.netmap.fetching.load(Ordering::SeqCst) || self.netmap.fetching_pfx2as.load(Ordering::SeqCst)
    }

    pub fn resolvers(&self) -> Vec<Resolver> {
        let mut all = catalog::system_entries(&self.system.read().unwrap());
        let mut custom: Vec<Resolver> = self.store.custom_list().into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
        {
            // A forwarder is one whether this computer uses it or it was added by hand.
            let known = self.forwarders.read().unwrap();
            for r in all.iter_mut().chain(custom.iter_mut()) {
                r.forwarder = r.name.parse::<IpAddr>().ok().and_then(|ip| known.get(&ip).cloned().flatten());
            }
        }
        // A custom entry for the system resolver's own address (a named Pi-hole, say) names
        // that row instead of adding a second one: same server, measured once.
        custom.retain(|c| {
            let Some(sys) = all.iter_mut().find(|s| s.name == c.name) else { return true };
            sys.provider = c.provider.clone();
            sys.variant = if sys.id == "system-0" { "system resolver".into() } else { format!("system resolver {}", sys.variant) };
            sys.dot = c.dot.clone();
            sys.doh = c.doh.clone();
            sys.custom_id = Some(c.id.clone());
            false
        });
        // A custom entry for an address the catalog lists (Cogent's two, added by hand before
        // they were listed) is that catalog entry: same servers, so it is measured once. Saved
        // selections keep it through the alias; it is not a default just because it was added by hand.
        let mut builtin = builtin().to_vec();
        custom.retain(|c| {
            let Some(b) = builtin.iter_mut().find(|b| b.ipv4.contains(&c.name) || b.ipv6.contains(&c.name)) else { return true };
            b.aliases.push(c.id.clone());
            false
        });
        all.extend(custom);
        // A system resolver that is a catalog entry (1.1.1.1 set on this Mac, say) says so and
        // stays out of Defaults, so that server is measured once, under its catalog name.
        for sys in all.iter_mut().filter(|r| r.group == "system" && r.custom_id.is_none()) {
            if let Some(b) = builtin.iter().find(|b| b.ipv4.contains(&sys.name) || b.ipv6.contains(&sys.name)) {
                sys.variant = format!("{} · {}", sys.variant, b.label());
                sys.notes = Some(format!("Set directly on this computer: this is {}, also listed under {}.", b.label(), b.provider));
                sys.default = false;
            }
        }
        all.extend(builtin);
        all
    }

    pub(crate) fn env(&self) -> Value {
        json!({
            "platform": std::env::consts::OS,
            "version": env!("CARGO_PKG_VERSION"),
            "build": crate::BUILD,
            "clock": crate::clock::SOURCE,
            "kernel_rx": crate::calibrate::kernel_stamps_available(),
            "calibration": *self.calibration.read().unwrap(),
            "vantage": *self.vantage.read().unwrap(),
            "interception": *self.interception.read().unwrap(),
            "leak": *self.leak.read().unwrap(),
            "net_gen": *self.network.borrow(),
            "online": self.netwatch.lock().unwrap().online(),
            "system": self.system.read().unwrap().iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            "db": self.store.path.display().to_string(),
            "trace": crate::trace::available(),
        })
    }

    /// Whether IPv6 carries traffic from here: the vantage's state, or a fresh check while the vantage is still unknown.
    pub(crate) async fn v6_works(&self) -> bool {
        let known = self.vantage.read().unwrap()["v6"].as_str().and_then(V6State::parse);
        match known {
            Some(state) => state == V6State::Works,
            None => self.intel.v6_state().await == V6State::Works,
        }
    }

    /// The NTP run in memory, else the last finished one from the store.
    fn ntp_state(&self) -> Option<Value> {
        match &*self.ntp.lock().unwrap() {
            Some(r) => serde_json::to_value(r).ok(),
            None => self.store.get("ntp_last"),
        }
    }

    fn ntp_ledger(&self) -> crate::ntp::Ledger {
        self.store.get("ntp_asked").unwrap_or_default()
    }

    /// Which of these servers may be asked now, and which are being left alone (asked in the last ten minutes, or told us
    /// to stop). Anything that may be asked is noted as asked, so a second run straight after doesn't ask again.
    pub fn ntp_guard(&self, entries: &[crate::ntp::Entry]) -> (Vec<crate::ntp::Entry>, Vec<crate::ntp::Skipped>) {
        let now = bench::now_ms();
        let mut ledger = self.ntp_ledger();
        let (ask, skipped) = crate::ntp::guard(entries, &ledger, now);
        crate::ntp::stamp(&mut ledger, &ask, now);
        self.store.put("ntp_asked", &ledger);
        (ask, skipped)
    }

    /// Remember any server that told a finished run to stop.
    pub fn ntp_finished(&self, results: &[crate::ntp::ServerResult]) {
        let mut ledger = self.ntp_ledger();
        crate::ntp::remember_kisses(&mut ledger, results, bench::now_ms());
        self.store.put("ntp_asked", &ledger);
    }

    /// Start an NTP run: servers from the catalog, asked in parallel, each address queried eight seconds apart (two for a
    /// server you typed). Shares the one measurement slot with benchmarks and monitoring, so nothing else is on the
    /// network while it times.
    async fn start_ntp(self: &Arc<Self>, req: NtpRequest) -> Result<Value, ApiError> {
        let mut entries: Vec<crate::ntp::Entry> = Vec::new();
        for id in &req.servers {
            crate::ntp::add_pick(&mut entries, id, false).map_err(|m| ApiError::new(400, m))?;
        }
        if req.custom.len() > crate::ntp::MAX_CUSTOM {
            return Err(ApiError::new(400, format!("At most {} servers of your own per run.", crate::ntp::MAX_CUSTOM)));
        }
        for text in &req.custom {
            let e = crate::ntp::custom_entry(text).map_err(|m| ApiError::new(400, m))?;
            if !entries.iter().any(|x| x.id == e.id) {
                entries.push(e);
            }
        }
        if entries.is_empty() {
            return Err(ApiError::new(400, "Pick at least one time server."));
        }
        let (entries, added) = crate::ntp::with_references(entries);
        let samples = req.samples.clamp(1, crate::ntp::MAX_SAMPLES);
        let held = self.claim_measuring().await?;
        // IPv6 addresses are only asked where IPv6 works: elsewhere each send just times out.
        let v6_works = self.v6_works().await;
        // Servers asked a few minutes ago, or that said stop, are left alone; if that is all of them, there is nothing to do.
        let (entries, skipped) = self.ntp_guard(&entries);
        if entries.is_empty() {
            drop(held);
            let (wait, s) = crate::ntp::minutes_until(skipped.iter().map(|s| s.until).min().unwrap_or(0));
            return Err(ApiError::new(
                409,
                format!(
                    "Every server you picked was asked a few minutes ago, or asked us to stop. To be gentle, wait about {wait} minute{s} and try again."
                ),
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let run = NtpRun {
            id: format!("ntp-{:x}", bench::now_ms()),
            status: "running".into(),
            started_at: bench::now_ms(),
            finished_at: None,
            total: entries.len(),
            done: 0,
            samples,
            nts: req.nts,
            results: Vec::new(),
            consensus: None,
            skipped,
            added,
            spacing_s: crate::ntp::run_spacing(&entries).as_secs(),
            cancel: cancel.clone(),
        };
        *self.ntp.lock().unwrap() = Some(run);
        let app = self.clone();
        std::thread::spawn(move || {
            // Held until the run ends, however it ends.
            let _held = held;
            let plan = crate::ntp::Plan { samples, ipv6: v6_works, ..Default::default() };
            let app2 = app.clone();
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let (results, consensus) = crate::ntp::run(&entries, &plan, req.nts, &cancel, &move |r| {
                    if let Some(run) = app2.ntp.lock().unwrap().as_mut() {
                        run.results.push(r.clone());
                        run.done += 1;
                    }
                });
                app.ntp_finished(&results);
                (results, consensus)
            }));
            let state = {
                let mut g = app.ntp.lock().unwrap();
                if let Some(run) = g.as_mut() {
                    match outcome {
                        Ok((results, consensus)) => {
                            run.results = results;
                            run.consensus = consensus;
                            run.status = if cancel.load(Ordering::Relaxed) { "cancelled" } else { "done" }.into();
                        }
                        // Keep what was measured, but never leave the run "running".
                        Err(_) => run.status = "failed".into(),
                    }
                    run.finished_at = Some(bench::now_ms());
                }
                g.as_ref().and_then(|r| serde_json::to_value(r).ok())
            };
            if let Some(v) = state {
                app.store.put("ntp_last", &v);
            }
        });
        self.ntp_state().ok_or_else(|| ApiError::new(500, "The run didn't start."))
    }

    /// The saved lists of Cached-test names, in the order they were saved.
    fn cached_lists(&self) -> Vec<NameList> {
        self.store.get("cached_lists").unwrap_or_default()
    }

    /// Check and store the saved lists: a name and a valid list each, no repeated names of lists.
    fn save_cached_lists(&self, lists: Vec<NameList>) -> Result<Vec<NameList>, ApiError> {
        if lists.len() > MAX_LISTS {
            return Err(ApiError::new(400, format!("At most {MAX_LISTS} saved lists.")));
        }
        let mut out: Vec<NameList> = Vec::new();
        for l in lists {
            let name: String = l.name.trim().chars().take(40).collect();
            if name.is_empty() {
                return Err(ApiError::new(400, "A saved list needs a name."));
            }
            if out.iter().any(|o| o.name.eq_ignore_ascii_case(&name)) {
                return Err(ApiError::new(400, format!("There is already a list called “{name}”.")));
            }
            let names = crate::names::validate(l.names).map_err(|e| ApiError::new(400, format!("{name}: {e}")))?;
            out.push(NameList { name, names });
        }
        self.store.put("cached_lists", &out);
        Ok(out)
    }

    /// Start a run: validate it, claim the single run slot and the machine-wide measure
    /// lock, persist the result when it finishes, and keep the live handle for the UI.
    pub async fn launch(self: &Arc<Self>, mut cfg: RunConfig) -> Result<Arc<RunHandle>, ApiError> {
        // A laptop that moved since the last look would measure the old network's system resolver and record its state:
        // read the network again first, before the resolvers are listed. The wait covers the public-address lookup.
        if let Ok(fp) = tokio::task::spawn_blocking(crate::netwatch::Fingerprint::read).await
            && fp.online()
        {
            let moved = self.netwatch.lock().unwrap().differs(&fp);
            // A look that found no public address (made before the link passed traffic) is taken again too.
            let blind = {
                let v = self.vantage.read().unwrap();
                !v.is_null() && crate::netwatch::address(&v).is_none()
            };
            if moved {
                self.netwatch.lock().unwrap().mark_applied(bench::now_ms(), &fp);
                self.network_changed(fp.resolvers);
            } else if blind {
                self.detect_network();
                self.network.send_modify(|_| {});
            }
            for _ in 0..if moved || blind { 80 } else { 0 } {
                if !self.vantage.read().unwrap().is_null() && !self.interception.read().unwrap().is_null() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        // The run records which local resolvers are forwarders, so know before it starts (a no-op once known).
        detect_forwarders(self).await;
        let resolvers = self.resolvers();
        // A custom entry folded into another row (the system resolver's, or a catalog entry's) answers to that row's id.
        for id in cfg.resolvers.iter_mut() {
            if let Some(r) = resolvers.iter().find(|r| r.custom_id.as_deref() == Some(id.as_str()) || r.aliases.contains(id)) {
                *id = r.id.clone();
            }
        }
        // Each resolver once, in the order given.
        let mut seen = std::collections::HashSet::new();
        cfg.resolvers.retain(|id| seen.insert(id.clone()));
        if cfg.resolvers.is_empty() {
            return Err(ApiError::new(400, "Pick at least one resolver."));
        }
        if cfg.tests.is_empty() && cfg.mode != bench::Mode::Extended {
            return Err(ApiError::new(400, "Pick at least one test."));
        }
        cfg.cached_names = if cfg.cached_names.is_empty() {
            crate::names::defaults()
        } else {
            crate::names::validate(std::mem::take(&mut cfg.cached_names)).map_err(|e| ApiError::new(400, e))?
        };
        if cfg.transports.is_empty() {
            return Err(ApiError::new(400, "Pick at least one transport."));
        }
        let unknown: Vec<&str> = cfg.resolvers.iter().filter(|id| !resolvers.iter().any(|r| &r.id == *id)).map(String::as_str).collect();
        if !unknown.is_empty() {
            return Err(ApiError::new(400, format!("Unknown resolver: {}.", unknown.join(", "))));
        }
        if cfg.mode == bench::Mode::Extended {
            crate::extended::check(&cfg, &resolvers).map_err(|e| ApiError::new(400, e))?;
        }
        // A saved or stored IPv6 choice doesn't apply on a network where IPv6 doesn't work: no address or route, or an
        // active check that nothing answered over it (an address and a route alone prove nothing).
        let v6_works = self.v6_works().await;
        let (family, no_v6) = v6_family(cfg.family, v6_works);
        cfg.family = family;
        // The run's thread sets `measuring` itself, only while it times.
        let (claim, measure) = self.claim_run().await?;
        let app = self.clone();
        // The interception check can be hours old; the run records the link it leaves by now.
        let mut env = self.env();
        if env["interception"].is_object()
            && let Ok(Some(link)) = tokio::task::spawn_blocking(crate::sysdns::link).await
        {
            env["interception"]["link"] = link;
        }
        let deps = bench::Deps {
            resolvers,
            intel: self.intel.clone(),
            rt: tokio::runtime::Handle::current(),
            env,
            client_v6: v6_works,
            measuring: self.measuring.clone(),
            store: self.store.clone(),
            run_active: self.run_active.clone(),
            on_finish: Box::new(move |s| {
                let body = serde_json::to_string(s).unwrap_or_default();
                let stored = app.store.save_run(&s.id, s.started_at, s.finished_at, &s.status, &bench::summary(s), &body);
                if let Err(e) = &stored {
                    eprintln!("Couldn't save run {}: {e}", s.id);
                }
                *app.active_run.lock().unwrap() = None;
                app.cleanup_runs();
                drop(measure);
                stored.map_err(|e| e.to_string())
            }),
            moved: {
                let app = self.clone();
                Box::new(move || {
                    let fp = crate::netwatch::Fingerprint::read();
                    fp.online() && app.netwatch.lock().unwrap().differs(&fp)
                })
            },
        };
        // Held across the spawn: a run that ends at once waits in `on_finish` until its id is recorded here, so
        // the clear can't come first and leave a stale id behind.
        let mut active = self.active_run.lock().unwrap();
        let h = bench::spawn(cfg, deps);
        *active = Some(h.id.clone());
        drop(active);
        if no_v6 {
            h.note("info", "This network has no IPv6, so the run used IPv4.".into(), None);
        }
        // The run's thread clears the flag when it ends.
        claim.hand_off();
        let mut runs = self.runs.lock().unwrap();
        runs.insert(h.id.clone(), h.clone());
        // Keep only a few runs in memory; the store has the rest. Ids sort by time.
        while runs.len() > 4 {
            let Some(oldest) = runs.keys().filter(|k| **k != h.id).min().cloned() else { break };
            runs.remove(&oldest);
        }
        Ok(h)
    }

    /// The live handle for a run that is still in memory.
    pub fn run_handle(&self, id: &str) -> Option<Arc<RunHandle>> {
        self.runs.lock().unwrap().get(id).cloned()
    }

    /// The time run, as the versioned JSON or the CSV that `recursa ntp --format` prints.
    fn export_ntp(&self, id: &str, csv: bool) -> Option<Export> {
        let v = self.ntp_state().filter(|v| v["id"] == id)?;
        let results: Vec<crate::ntp::ServerResult> = serde_json::from_value(v["results"].clone()).ok()?;
        if csv {
            return Some(Export { filename: format!("recursa-{id}.csv"), mime: "text/csv", body: crate::ntp_report::to_csv(&results) });
        }
        let body = json!({ "schema_version": crate::ntp_report::SCHEMA_VERSION, "results": v["results"], "consensus": v["consensus"] });
        Some(Export { filename: format!("recursa-{id}.json"), mime: "application/json", body: body.to_string() })
    }

    /// The run as JSON: live from memory, else from the store.
    fn run_json(&self, id: &str) -> Option<String> {
        match self.run_handle(id) {
            Some(h) => serde_json::to_string(&*h.state()).ok(),
            None => self.store.get_run(id),
        }
    }

    /// Handle one API call. `path` is the request path with an optional query string,
    /// with or without the `/api` prefix; `body` is the parsed JSON body (null if none).
    /// Returns the response as JSON text.
    pub async fn call(self: &Arc<Self>, method: &str, path: &str, body: Value) -> Result<String, ApiError> {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='));
        let mut segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.first() == Some(&"api") {
            segs.remove(0);
        }
        let ok = |v: Value| Ok(v.to_string());
        match (method, segs.as_slice()) {
            ("GET", ["bootstrap"]) => ok(self.bootstrap()),
            ("GET", ["env"]) => ok(self.env()),
            ("POST", ["calibrate"]) => {
                self.idle()?;
                let c = tokio::task::spawn_blocking(|| crate::calibrate::run(crate::calibrate::RECHECK_SAMPLES))
                    .await
                    .map_err(|e| ApiError::new(500, e.to_string()))?
                    .map_err(|e| ApiError::new(500, e.to_string()))?;
                *self.calibration.write().unwrap() = Some(c);
                ok(self.env())
            }
            ("POST", ["interception"]) => {
                self.idle()?;
                detect_interception(self.clone()).await;
                ok(self.env())
            }
            ("POST", ["leak"]) => {
                let v = self.leak_test().await?;
                *self.leak.write().unwrap() = v.clone();
                ok(v)
            }
            ("GET", ["runs"]) => ok(json!(self.store.list_runs(200))),
            ("POST", ["runs"]) => {
                let h = self.launch(parse(body)?).await?;
                ok(json!({ "id": h.id }))
            }
            ("GET", ["runs", id]) => self.run_json(id).ok_or_else(|| ApiError::new(404, "No such run.")),
            ("DELETE", ["runs"]) => {
                // Every unsaved finished run. The live one has no row yet and stays in memory.
                let active = self.active_run.lock().unwrap().clone();
                self.runs.lock().unwrap().retain(|id, _| Some(id) == active.as_ref());
                ok(json!({ "deleted": self.store.clear_runs(active.as_deref()) }))
            }
            ("DELETE", ["runs", id]) => {
                if self.active_run.lock().unwrap().as_deref() == Some(*id) {
                    return Err(ApiError::new(409, "Cancel the run before deleting it."));
                }
                self.runs.lock().unwrap().remove(*id);
                ok(json!({ "deleted": self.store.delete_run(id) }))
            }
            ("PUT", ["runs", id, "saved"]) => {
                let saved = body["saved"].as_bool().ok_or_else(|| ApiError::new(400, "Say whether the run is saved."))?;
                if !self.store.set_run_saved(id, saved) {
                    return Err(ApiError::new(404, "No such run."));
                }
                ok(json!({ "id": id, "saved": saved }))
            }
            ("GET", ["update"]) => {
                if self.update()["on"] == true {
                    self.intel.check_release().await;
                }
                // Read again: the check may have been switched off while GitHub was asked.
                ok(self.update())
            }
            ("PUT", ["update"]) => {
                #[derive(Deserialize)]
                struct On {
                    on: bool,
                }
                let On { on } = parse(body)?;
                self.store.put(UPDATE_CHECK, &on);
                ok(self.update())
            }
            ("GET", ["housekeeping"]) => ok(json!(stored_housekeeping(&self.store))),
            ("PUT", ["housekeeping"]) => {
                // A key left out keeps that rule as it is; null switches it off.
                let obj = body.as_object().ok_or_else(|| ApiError::new(400, "Invalid request: expected an object."))?;
                if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "keep_runs" | "keep_days")) {
                    return Err(ApiError::new(400, format!("Invalid request: unknown field `{k}`.")));
                }
                let mut cfg = stored_housekeeping(&self.store);
                let rule = |key: &str, cur: Option<u32>| obj.get(key).map_or(Ok(cur), |v| parse(v.clone()));
                cfg.keep_runs = rule("keep_runs", cfg.keep_runs)?;
                cfg.keep_days = rule("keep_days", cfg.keep_days)?;
                let cfg = cfg.clamped();
                self.store.put("housekeeping", &cfg);
                ok(json!(cfg))
            }
            ("POST", ["runs", id, "cancel"]) => {
                let h = self.run_handle(id).ok_or_else(|| ApiError::new(404, "No such run."))?;
                if h.state().status != "running" {
                    return Err(ApiError::new(409, "That run has already finished."));
                }
                h.cancel.store(true, Ordering::SeqCst);
                ok(json!({ "cancelling": true }))
            }
            ("GET", ["status"]) => {
                let mut live = self.intel.status(param("force") == Some("1")).await;
                // Judged from where the client is: a report for another region leaves a resolver operational here.
                let here = self.vantage.read().unwrap()["geo"]["country"].as_str().and_then(crate::regions::Client::from_code);
                intel::localize(&mut live["feeds"], here.as_ref());
                ok(json!({ "live": live, "history": intel::curated_incidents(), "measuring": self.measuring.load(Ordering::SeqCst) }))
            }
            // `?live=1`: just what changes while a run is going, without the catalog.
            ("GET", ["ntp"]) if param("live") == Some("1") => {
                ok(json!({ "run": self.ntp_state(), "asked": self.ntp_ledger(), "now": bench::now_ms() }))
            }
            ("GET", ["ntp"]) => ok(json!({
                "catalog": crate::ntp::catalog(),
                "run": self.ntp_state(),
                "spacing_s": crate::ntp::MIN_SPACING.as_secs(),
                "cooldown_s": crate::ntp::COOLDOWN.as_secs(),
                "max_samples": crate::ntp::MAX_SAMPLES,
                "asked": self.ntp_ledger(),
                "now": bench::now_ms(),
            })),
            ("POST", ["ntp", "run"]) => ok(self.start_ntp(parse(body)?).await?),
            ("POST", ["ntp", "cancel"]) => {
                if let Some(r) = self.ntp.lock().unwrap().as_ref().filter(|r| r.status == "running") {
                    r.cancel.store(true, Ordering::SeqCst);
                }
                ok(json!({ "cancelling": true }))
            }
            ("GET", ["cached-lists"]) => {
                ok(json!({ "lists": self.cached_lists(), "default": crate::names::defaults(), "max": crate::names::MAX_NAMES }))
            }
            ("PUT", ["cached-lists"]) => {
                let NameLists { lists } = parse(body)?;
                ok(json!({ "lists": self.save_cached_lists(lists)? }))
            }
            ("POST", ["cached-lists", "parse"]) => {
                let ParseNames { text } = parse(body)?;
                if text.len() > MAX_IMPORT_BYTES {
                    return Err(ApiError::new(413, "That file is too large to read as a list of names (1 MB at most)."));
                }
                let (names, skipped) = crate::names::parse_list(&text);
                let total = names.len();
                ok(
                    json!({ "names": names.into_iter().take(1000).collect::<Vec<_>>(), "total": total, "skipped": skipped.into_iter().take(20).collect::<Vec<_>>() }),
                )
            }
            ("POST", ["resolvers"]) => ok(self.add_resolver(parse(body)?)?),
            ("DELETE", ["resolvers", id]) => ok(json!({ "deleted": self.store.custom_delete(id) })),
            ("POST", ["resolvers", id, "deep-dive"]) => ok(json!(self.deep_dive(id).await?)),
            ("POST", ["resolvers", id, "trace"]) => ok(json!(self.trace(id).await?)),
            ("POST", ["resolvers", id, "live-blocking"]) => ok(json!(self.live_blocking(id, parse(body)?).await?)),
            ("POST", ["resolvers", id, "deep-checks"]) => ok(json!(self.deep_checks(id).await?)),
            ("GET", ["monitor"]) => {
                let hours = param("hours").and_then(|h| h.parse::<i64>().ok()).unwrap_or(72).clamp(1, 24 * 90);
                let until = bench::now_ms();
                let (since, cell) = monitor::window(hours, until);
                let config = self.monitor.borrow().clone();
                let independent = monitor::independent(self, &config);
                let shown = self.monitor_shown();
                // From the hourly rollups (at most 24 × 2,160 rows).
                self.monitor_resp(config, Store::monitor_latest, move |store| {
                    let mut b = monitor::HistoryBuilder::new(cell);
                    store.monitor_rollups(since, |r| {
                        if let Some(id) = shown(r.resolver_id) {
                            b.push(&monitor::RollupRow { resolver_id: &id, ..r });
                        }
                    });
                    let outages = store.monitor_outages(since).into_iter().filter_map(|(id, o)| Some((shown(&id)?, o))).collect();
                    b.finish(hours, since, until, outages, store.monitor_gaps(since), independent)
                })
                .await
            }
            ("GET", ["monitor", "recorded"]) => {
                let shown = self.monitor_shown();
                ok(json!(self.store.monitor_recorded().iter().filter_map(|id| shown(id)).collect::<Vec<_>>()))
            }
            // Cheap enough to poll: the page refetches the history only when a cycle has run.
            ("GET", ["monitor", "last"]) => ok(json!({ "last": self.store.monitor_latest() })),
            ("PUT", ["monitor"]) => ok(json!(self.set_monitor(parse(body)?))),
            ("DELETE", ["monitor", "history"]) => {
                self.store.monitor_clear();
                ok(json!({ "cleared": true }))
            }
            ("GET", ["ntp", "monitor"]) => {
                let days = param("days").and_then(|h| h.parse::<i64>().ok()).unwrap_or(7).clamp(1, 365);
                let until = bench::now_ms();
                let since = until - days * 86_400_000;
                let config = self.ntp_monitor.borrow().clone();
                self.monitor_resp(config, Store::ntp_latest, move |store| {
                    let (rows, clock) = store.ntp_history(since);
                    ntp_monitor::history(&rows, &clock, since, until)
                })
                .await
            }
            ("GET", ["network", "map"]) => ok(json!({
                "last": crate::netmap::last(&self.store),
                "running": self.netmap_running(),
                // A run's own download, or one it waits for; not the daily refresh of tables it already has.
                "fetching": self.netmap.fetching_pfx2as.load(Ordering::SeqCst) && self.store.pfx2as_empty(),
                "progress": *self.netmap.progress.lock().unwrap(),
                "error": *self.netmap.error.lock().unwrap(),
                "datasets": crate::netmap::datasets(&self.store),
            })),
            ("POST", ["network", "map"]) => self.start_netmap().await,
            ("DELETE", ["network", "map"]) => {
                self.netmap.cancel.store(true, Ordering::SeqCst);
                ok(json!({ "cancelled": self.netmap_running() }))
            }
            ("PUT", ["network", "map", "peeringdb"]) => {
                #[derive(Deserialize)]
                struct Accept {
                    accepted: bool,
                }
                let Accept { accepted } = parse(body)?;
                self.store.put(crate::netmap::pdb::ACCEPTED, &accepted);
                if accepted {
                    crate::netmap::refresh_in_background(self);
                }
                ok(json!(crate::netmap::datasets(&self.store)))
            }
            ("PUT", ["network", "map", "rdap"]) => {
                #[derive(Deserialize)]
                struct Accept {
                    accepted: bool,
                }
                let Accept { accepted } = parse(body)?;
                self.store.put(crate::netmap::rdap::ACCEPTED, &accepted);
                ok(json!(crate::netmap::datasets(&self.store)))
            }
            ("PUT", ["network", "map", "rdns"]) => {
                #[derive(Deserialize)]
                struct On {
                    on: bool,
                }
                let On { on } = parse(body)?;
                self.store.put(crate::netmap::RDNS, &on);
                ok(json!(crate::netmap::datasets(&self.store)))
            }
            ("GET", ["network", "border"]) => {
                let hours = param("hours").and_then(|h| h.parse::<i64>().ok()).unwrap_or(72).clamp(1, 24 * 365);
                let until = bench::now_ms();
                let since = until - hours * 3_600_000;
                let roll = self.edges.lock().unwrap().clone();
                let store = self.store.clone();
                let (history, last) = tokio::task::spawn_blocking(move || {
                    let pairs = store.border_pairs(since);
                    let (home, missing) = border::context(roll.as_ref(), &pairs);
                    (border::history(&pairs, &store.border_samples(since), home, missing, since, until), store.border_latest())
                })
                .await
                .map_err(|e| ApiError::new(500, e.to_string()))?;
                let config = self.border_monitor.borrow().clone();
                ok(json!({ "config": config, "last": last, "cap": crate::trace::available(), "history": history }))
            }
            ("GET", ["network", "border", "last"]) => ok(json!({ "last": self.store.border_latest() })),
            ("PUT", ["network", "border"]) => ok(json!(self.set_border_monitor(parse(body)?))),
            ("DELETE", ["network", "border", "history"]) => {
                self.store.border_clear();
                ok(json!({ "cleared": true }))
            }
            ("GET", ["ntp", "monitor", "last"]) => ok(json!({ "last": self.store.ntp_latest() })),
            ("PUT", ["ntp", "monitor"]) => ok(json!(self.set_ntp_monitor(parse(body)?)?)),
            ("DELETE", ["ntp", "monitor", "history"]) => {
                self.ntp_epoch.fetch_add(1, Ordering::SeqCst);
                self.store.ntp_clear();
                ok(json!({ "cleared": true }))
            }
            ("DELETE", ["cache"]) => self.clear_data(false).await,
            ("DELETE", ["data"]) => self.clear_data(true).await,
            _ => Err(ApiError::new(404, "No such endpoint.")),
        }
    }

    /// Clear the cache and downloaded reference data, or with `all` everything back to a fresh install (see the Data
    /// pane). Holds the run slot throughout, so nothing is measuring or recording meanwhile. Answers with the bytes the
    /// database file gave back, and a warning when it could not be compacted afterwards.
    async fn clear_data(self: &Arc<Self>, all: bool) -> Result<String, ApiError> {
        let held = self.claim_run().await?;
        // Claimed, not read: a download starting after a read would fill the tables being emptied.
        let fetching = FlagGuard::claim(&self.netmap.fetching)
            .zip(FlagGuard::claim(&self.netmap.fetching_pfx2as))
            .zip(self.intel.fetches.clone().try_write_owned().ok());
        if fetching.is_none() {
            return Err(ApiError::new(409, "Wait for the download to finish."));
        }
        let app = self.clone();
        let (freed, warning) = tokio::task::spawn_blocking(move || {
            let _held = (held, fetching);
            let dir = app.store.path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let mut freed = 0;
            let before = app.store.file_size();
            // The NTP politeness ledger (servers asked in the last ten minutes aren't asked again; servers that sent a
            // rate/deny kiss-of-death are left alone for an hour/a week): a promise to third parties, not user data.
            app.store.clear(all, &forgotten_settings(), "ntp_asked").map_err(|e| format!("Couldn't clear the data: {e}"))?;
            if all {
                // The monitor rows are gone: the loops and the desktop menus hear the defaults, as another process does.
                app.reload_monitors();
                app.reload_ntp_monitor();
                app.reload_border_monitor();
                app.runs.lock().unwrap().clear();
                *app.ntp.lock().unwrap() = None;
                *app.edges.lock().unwrap() = None;
                *app.netmap.error.lock().unwrap() = None;
                *app.netmap.progress.lock().unwrap() = None;
            }
            *app.live_sample.lock().unwrap() = None;
            freed += remove_leftovers(&dir, app.store.path.parent() == store::default_path().parent());
            // Last: the rows are gone and forgotten above whatever this does, so a failure here is a warning on the
            // answer, not an error; their space stays taken for now.
            let warning = app.store.compact().err().map(|e| format!("The database could not be compacted: {e}"));
            freed += before.saturating_sub(app.store.file_size());
            Ok::<_, String>((freed, warning))
        })
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))?
        .map_err(|e| ApiError::new(500, e))?;
        if all {
            // What was learnt about the network goes too, and is looked for again as at a fresh start.
            self.detect_network();
        }
        Ok(json!({ "freed": freed, "warning": warning }).to_string())
    }

    /// Claim this process's one run slot, then the machine-wide measure lock: a 409 if either is taken. Waits out a
    /// monitoring cycle (seconds at most); refuses if another process is running a benchmark. Both guards must be
    /// held, or handed off, for as long as the work runs.
    async fn claim_run(&self) -> Result<(FlagGuard, lock::Guard), ApiError> {
        let Some(claim) = FlagGuard::claim(&self.run_active) else {
            return Err(ApiError::new(409, RUN_ACTIVE));
        };
        let Some(measure) = lock::wait(&lock::measure_path(), Duration::from_secs(10)).await else {
            return Err(ApiError::new(409, BUSY));
        };
        Ok((claim, measure))
    }

    /// [`AppState::claim_run`] plus the `measuring` flag, for work that times from the start. The tuple is held
    /// until the work ends: move it into the thread that does it.
    async fn claim_measuring(&self) -> Result<Held, ApiError> {
        let (claim, measure) = self.claim_run().await?;
        Ok((FlagGuard::set(&self.measuring), claim, measure))
    }

    /// Run `f` off the async threads with the measurement claimed (see [`AppState::claim_measuring`]). `f` gets a
    /// stop flag, set if the request is dropped first (the window closed), so the work stops at its next step.
    async fn measure_blocking<T: Send + 'static>(&self, f: impl FnOnce(&AtomicBool) -> T + Send + 'static) -> Result<T, ApiError> {
        let held = self.claim_measuring().await?;
        let cancel = Arc::new(AtomicBool::new(false));
        let _stop = StopOnDrop(cancel.clone());
        tokio::task::spawn_blocking(move || {
            // Held until the work ends, even if the request that asked for it is gone.
            let _held = held;
            f(&cancel)
        })
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))
    }

    /// The resolver with this id, or that a custom entry or alias of this id folded into.
    pub fn find_resolver(&self, id: &str) -> Result<Resolver, ApiError> {
        self.resolvers()
            .into_iter()
            .find(|r| r.id == id || r.custom_id.as_deref() == Some(id) || r.aliases.iter().any(|a| a == id))
            .ok_or_else(|| ApiError::new(404, "No such resolver."))
    }

    /// Maps an id kept in the monitoring history to the row id it has now; `None` for one that isn't shown (see
    /// [`monitor::shown_id`]). Every read of stored monitoring data keyed by resolver goes through it.
    fn monitor_shown(&self) -> impl Fn(&str) -> Option<String> + Send + 'static {
        let resolvers = self.resolvers();
        move |id| monitor::shown_id(id, &resolvers)
    }

    /// Answer a monitor page: `history` built off the async threads, `last` read from the database so it
    /// counts cycles any Recursa process recorded. Straight to text: no intermediate JSON tree for
    /// thousands of hourly cells.
    async fn monitor_resp<C: Serialize, H: Serialize + Send + 'static>(
        &self,
        config: C,
        last: fn(&Store) -> Option<i64>,
        history: impl FnOnce(&Store) -> H + Send + 'static,
    ) -> Result<String, ApiError> {
        let store = self.store.clone();
        let (history, last) =
            tokio::task::spawn_blocking(move || (history(&store), last(&store))).await.map_err(|e| ApiError::new(500, e.to_string()))?;
        let resp = MonitorResp { config, last, history };
        serde_json::to_string(&resp).map_err(|e| ApiError::new(500, e.to_string()))
    }

    /// A short, fixed look at one resolver (see [`crate::deepdive`]). Holds the same claim a run does, so it
    /// never overlaps a benchmark or a monitoring cycle.
    async fn deep_dive(&self, id: &str) -> Result<crate::deepdive::DeepDive, ApiError> {
        let r = self.find_resolver(id)?;
        let label = r.label();
        let out = self
            .measure_blocking(move |cancel| {
                let timeout = DEEP_DIVE_TIMEOUT;
                let (mut ex, transport) = crate::endpoints::open_best(&r, &[], timeout, false)?;
                Some(crate::deepdive::run(ex.as_mut(), transport, timeout, cancel))
            })
            .await?;
        out.ok_or_else(|| ApiError::new(502, format!("Couldn't open a connection to {label}.")))
    }

    /// A route trace to the resolver's first IPv4 address (see [`crate::trace`]). Holds the same claim a run does.
    async fn trace(&self, id: &str) -> Result<crate::trace::Trace, ApiError> {
        let r = self.find_resolver(id)?;
        if crate::trace::available() != crate::trace::TraceCap::Ok {
            return Err(ApiError::new(501, "Trace route is not available here."));
        }
        let ip = r.primary(false).ok_or_else(|| ApiError::new(422, "This resolver has no IPv4 address."))?;
        let res = Resolve::new(self.system.read().unwrap().clone());
        let out = self.measure_blocking(move |cancel| crate::trace::run_enriched(ip, &res, cancel)).await?;
        out.map_err(|e| ApiError::new(502, e))
    }

    /// The Deep Dive's opt-in blocking check with live malware hosts (see
    /// [`crate::deepdive::live_blocking`]). Holds the run claim like the dive itself.
    async fn live_blocking(&self, id: &str, opts: LiveBlockingOpts) -> Result<crate::deepdive::LiveBlocking, ApiError> {
        let r = self.find_resolver(id)?;
        // Resolvers checked within a while of each other share one sample of live hosts.
        let prior =
            self.live_sample.lock().unwrap().clone().filter(|s| crate::bench::now_ms() - s.taken_at < crate::deepdive::LIVE_SAMPLE_TTL_MS);
        // Download the feeds first: the intel cache doesn't fetch while measuring.
        let feed = if prior.is_none() { self.intel.threat_feed().await } else { Default::default() };
        let out = self
            .measure_blocking(move |cancel| crate::deepdive::live_blocking(&r, prior, feed, opts.plain, DEEP_DIVE_TIMEOUT, cancel))
            .await?;
        let (result, sample) = out.map_err(|m| ApiError::new(502, m))?;
        if sample.categories.values().any(|c| !c.hosts.is_empty()) {
            *self.live_sample.lock().unwrap() = Some(sample);
        }
        Ok(result)
    }

    /// The Deep Dive's further checks (see [`crate::deepdive::deep_checks`]). Holds the run claim like the dive itself.
    async fn deep_checks(&self, id: &str) -> Result<crate::deepdive::DeepChecks, ApiError> {
        let r = self.find_resolver(id)?;
        let out = self.measure_blocking(move |cancel| crate::deepdive::deep_checks(&r, DEEP_DIVE_TIMEOUT, cancel)).await?;
        out.map_err(|m| ApiError::new(502, m))
    }

    /// The DNS leak test (see [`crate::leak`]): where lookups leave the network through the system resolver and straight
    /// from each configured one, with the AS of every address. Refused while a run is measuring.
    pub async fn leak_test(&self) -> Result<Value, ApiError> {
        use crate::leak::Seen;
        self.idle()?;
        let g = tokio::task::spawn_blocking(crate::leak::gather).await.map_err(|e| ApiError::new(500, e.to_string()))?;
        let mut ips: Vec<IpAddr> = g.system.iter().map(|s| s.1).chain(g.configured.iter().map(|c| c.2)).collect();
        ips.sort();
        ips.dedup();
        let mut info: HashMap<IpAddr, Value> = HashMap::new();
        for ip in ips {
            info.insert(ip, self.intel.asn_of(ip).await);
        }
        let asn = |ip: &IpAddr| info[ip]["asn"].as_u64();
        let seen = |ip: &IpAddr| Seen { ip: *ip, asn: asn(ip) };
        let system: Vec<Seen> = g.system.iter().map(|s| seen(&s.1)).collect();
        let configured: Vec<Seen> = g.configured.iter().map(|c| seen(&c.2)).collect();
        Ok(json!({
            "verdict": crate::leak::verdict(&system, &configured),
            "servers": g.servers.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "system": g.system.iter().map(|(name, ip)| json!({
                "name": name,
                "ip": ip.to_string(),
                "asn": asn(ip),
                "holder": info[ip]["holder"],
                "brand": info[ip]["brand"],
                "expected": crate::leak::expected(&seen(ip), &configured),
            })).collect::<Vec<_>>(),
            "configured": g.configured.iter().map(|(server, name, ip)| json!({
                "server": server.to_string(),
                "name": name,
                "ip": ip.to_string(),
                "asn": asn(ip),
                "holder": info[ip]["holder"],
                "brand": info[ip]["brand"],
            })).collect::<Vec<_>>(),
            "unanswered": g.unanswered,
        }))
    }

    fn idle(&self) -> Result<(), ApiError> {
        if self.run_active.load(Ordering::SeqCst) {
            return Err(ApiError::new(409, RUN_ACTIVE));
        }
        Ok(())
    }

    /// Whether Recursa may look for a newer release, and the version of one it has found. Asks nobody.
    fn update(&self) -> Value {
        let on = self.store.get::<bool>(UPDATE_CHECK).unwrap_or(true);
        let latest = if on { self.intel.latest_release() } else { None };
        json!({ "on": on, "available": latest.filter(|v| crate::intel::is_newer(v, env!("CARGO_PKG_VERSION"))) })
    }

    fn bootstrap(&self) -> Value {
        let resolvers = self.resolvers();
        let defaults = RunConfig::with_resolvers(resolvers.iter().filter(|r| r.default).map(|r| r.id.clone()).collect());
        json!({
            "caps": self.caps,
            "env": self.env(),
            "resolvers": resolvers,
            "defaults": defaults,
            "monitor": *self.monitor.borrow(),
            "border_monitor": *self.border_monitor.borrow(),
            "ntp_monitor": self.ntp_monitor.borrow().clone(),
            "update": self.update(),
            "active_run": *self.active_run.lock().unwrap(),
            "runs": self.store.list_runs(200),
            "method": {
                "cached_names": bench::CACHED_NAMES,
                "uncached_zones": bench::UNCACHED_ZONES,
                "cdns": crate::cdn::CDNS
                    .iter()
                    .map(|c| json!({"id": c.id, "name": c.name, "role": c.role, "hosts": c.hosts.iter().map(|h| h.name).collect::<Vec<_>>()}))
                    .collect::<Vec<_>>(),
            },
        })
    }

    fn add_resolver(&self, n: NewResolver) -> Result<Value, ApiError> {
        let ip: IpAddr = n.ip.trim().parse().map_err(|_| ApiError::new(400, "That isn't an IPv4 or IPv6 address."))?;
        // ::ffff:192.0.2.1 is an IPv4 resolver.
        let ip = ip.to_canonical();
        if catalog::is_special(&ip) {
            return Err(ApiError::new(400, "That's not a server address (it's unspecified, broadcast or multicast)."));
        }
        // A second copy of a catalog entry would be measured twice under two names.
        if let Some(known) = builtin().iter().find(|r| r.ipv4.iter().chain(&r.ipv6).any(|a| *a == ip.to_string())) {
            return Err(ApiError::new(400, format!("That's {}, already in the list.", known.label())));
        }
        let clean = |s: Option<String>| s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let doh = clean(n.doh);
        if let Some(u) = &doh {
            let ok = u.parse::<http::Uri>().ok().is_some_and(|u| u.scheme_str() == Some("https") && u.host().is_some());
            if !ok {
                return Err(ApiError::new(400, "The DoH URL must start with https:// and include a host."));
            }
        }
        let dot = clean(n.dot);
        if let Some(h) = &dot
            && rustls::pki_types::ServerName::try_from(h.as_str()).is_err()
        {
            return Err(ApiError::new(400, "The DoT name must be a valid host name."));
        }
        let name = clean(n.name).map(|s| s.chars().take(60).collect());
        let r = Resolver::custom(ip, name, dot, doh);
        self.store.custom_put(&r.id, &serde_json::to_value(&r).unwrap());
        // For the system resolver's own address, hand back the row it now names.
        let row = self.resolvers().into_iter().find(|x| x.id == r.id || x.custom_id.as_deref() == Some(r.id.as_str())).unwrap_or(r);
        Ok(serde_json::to_value(&row).unwrap())
    }

    /// For the way out: stop the background tasks and a map run, whose table snapshot would hold the journal open,
    /// then fold the journal back into the database (see [`Store::close`]). Bounded: a run that won't stop or a long
    /// write leaves the journal for the next open to recover.
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
        self.netmap.cancel.store(true, Ordering::SeqCst);
        self.store.close();
    }

    /// Picks up the monitoring setting as saved to this database, by another process or a clear (see [`reload`]).
    pub(crate) fn reload_monitors(&self) {
        reload(&self.monitor, stored_monitor(&self.store));
    }

    /// Delete old unsaved runs by the saved housekeeping setting (read fresh, so another
    /// process's Settings apply too). Call it only while nothing is measuring. Returns how many went.
    pub(crate) fn cleanup_runs(&self) -> usize {
        let cfg = stored_housekeeping(&self.store);
        let since = cfg.keep_days.map(|d| bench::now_ms() - d as i64 * 86_400_000);
        // Recent runs are held in memory too; a deleted one mustn't answer GET /runs/:id. One with no row before the
        // cleanup is still running or couldn't be saved, and memory is the only place it can be exported from.
        let held: Vec<String> = self.runs.lock().unwrap().keys().cloned().collect();
        let stored: Vec<String> = held.into_iter().filter(|id| self.store.has_run(id)).collect();
        let n = self.store.cleanup_runs(cfg.keep_runs, since);
        if n > 0 {
            self.runs.lock().unwrap().retain(|id, _| !stored.contains(id) || self.store.has_run(id));
        }
        n
    }

    /// As [`AppState::reload_monitors`], for the NTP monitor.
    pub(crate) fn reload_ntp_monitor(&self) {
        reload(&self.ntp_monitor, stored_ntp_monitor(&self.store));
    }

    /// As [`AppState::reload_monitors`], for the border-link monitor.
    pub(crate) fn reload_border_monitor(&self) {
        reload(&self.border_monitor, stored_border_monitor(&self.store));
    }

    /// Whether a map run is going: it holds the progress slot from its first trace to its end.
    fn netmap_running(&self) -> bool {
        self.netmap.running.load(Ordering::SeqCst)
    }

    /// Start a network map run in the background. 409 when a run or another measurement is going.
    async fn start_netmap(self: &Arc<Self>) -> Result<String, ApiError> {
        if crate::trace::available() != crate::trace::TraceCap::Ok {
            return Err(ApiError::new(400, "Traces are not available here."));
        }
        let (claim, measure) = self.claim_run().await?;
        self.netmap.running.store(true, Ordering::SeqCst);
        *self.netmap.error.lock().unwrap() = None;
        let app = self.clone();
        tokio::spawn(async move {
            let _held = (claim, measure);
            let result = crate::netmap::run(&app).await;
            if let Err(e) = result {
                *app.netmap.error.lock().unwrap() = Some(e);
            }
            *app.netmap.progress.lock().unwrap() = None;
            app.netmap.running.store(false, Ordering::SeqCst);
        });
        Ok(json!({ "started": true }).to_string())
    }

    /// Run an edge roll call and keep it as the last one.
    pub(crate) async fn run_roll_call(&self) -> crate::edge::RollCall {
        let rc = crate::edge::roll_call(self).await;
        *self.edges.lock().unwrap() = Some(rc.clone());
        rc
    }

    /// Save and apply a border-link monitoring configuration, within sane bounds, and tell subscribers.
    fn set_border_monitor(&self, cfg: BorderMonitorConfig) -> BorderMonitorConfig {
        let cfg = cfg.clamped();
        self.store.put("border_monitor", &cfg);
        self.border_monitor.send_replace(cfg.clone());
        cfg
    }

    /// Save and apply a monitoring configuration, within sane bounds, and tell subscribers.
    pub fn set_monitor(&self, cfg: MonitorConfig) -> MonitorConfig {
        let cfg = cfg.clamped();
        self.store.put("monitor", &cfg);
        self.monitor.send_replace(cfg.clone());
        cfg
    }

    /// Save and apply an NTP monitoring configuration. Typed hosts must be valid addresses.
    fn set_ntp_monitor(&self, cfg: NtpMonitorConfig) -> Result<NtpMonitorConfig, ApiError> {
        let cfg = cfg.clamped();
        let cat = crate::ntp::catalog();
        for s in &cfg.servers {
            if !cat.iter().any(|e| e.id == *s && !e.nts_only && e.kind != "pool") {
                crate::ntp::custom_entry(s).map_err(|m| ApiError::new(400, m))?;
            }
        }
        if cfg.enabled && cfg.entries().is_empty() {
            return Err(ApiError::new(400, "Pick at least one time server to watch."));
        }
        self.store.put("ntp_monitor", &cfg);
        if !cfg.enabled {
            self.ntp_epoch.fetch_add(1, Ordering::SeqCst);
        }
        self.ntp_monitor.send_replace(cfg.clone());
        Ok(cfg)
    }

    /// A run as CSV (one row per sample) or as the full JSON state.
    pub fn export(&self, id: &str, csv: bool) -> Option<Export> {
        if id.starts_with("ntp-") {
            return self.export_ntp(id, csv);
        }
        if !csv {
            let mut body = self.run_json(id)?;
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                body = run_export(v).to_string();
            }
            return Some(Export { filename: format!("recursa-{id}.json"), mime: "application/json", body });
        }
        let mut v: Value = match self.run_handle(id) {
            Some(h) => serde_json::to_value(&*h.state()).ok()?,
            None => serde_json::from_str(&self.store.get_run(id)?).unwrap_or(Value::Null),
        };
        leave_out_network(&mut v);
        let empty = Vec::new();
        let targets = v["targets"].as_array().unwrap_or(&empty);
        let samples = v["samples"].as_array().unwrap_or(&empty);
        let q = |x: &Value| crate::ntp_report::csv_field(x.as_str().unwrap_or(""));
        let mut out = String::with_capacity(64 + samples.len() * 96);
        let ext = v["extended"].is_object();
        out.push_str("schema_version,resolver_id,provider,variant,transport,family,ip,test,round,outcome,rtt_ms,at_ms,excused");
        out.push_str(if ext { ",name,position\n" } else { "\n" });
        for s in samples {
            let Some(t) = s["t"].as_u64().and_then(|i| targets.get(i as usize)) else { continue };
            let us = s["us"].as_u64().unwrap_or(0);
            let rtt = if us > 0 { format!("{:.3}", us as f64 / 1000.0) } else { String::new() };
            out.push_str(&format!(
                "{RUN_SCHEMA_VERSION},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                q(&t["resolver_id"]),
                q(&t["provider"]),
                q(&t["variant"]),
                t["transport"].as_str().unwrap_or(""),
                t["family"].as_str().unwrap_or(""),
                t["ip"].as_str().unwrap_or(""),
                s["k"].as_str().unwrap_or(""),
                s["i"],
                s["o"].as_str().unwrap_or(""),
                rtt,
                s["at"],
                u8::from(s["x"].as_bool().unwrap_or(false))
            ));
            if ext {
                // The name asked in this slot, and where this resolver stood in the slot's order.
                let slot = s["i"].as_u64().unwrap_or(0) as usize;
                let name = v["extended"]["plan"]["names"][slot].as_str().unwrap_or("");
                let pos = v["extended"]["order"][slot].as_array().and_then(|o| o.iter().position(|x| x.as_u64() == s["t"].as_u64()));
                out.pop();
                out.push_str(&format!(",{},{}\n", crate::ntp_report::csv_field(name), pos.map_or(String::new(), |p| p.to_string())));
            }
        }
        Some(Export { filename: format!("recursa-{id}.csv"), mime: "text/csv; charset=utf-8", body: out })
    }
}

#[derive(Deserialize)]
struct LiveBlockingOpts {
    /// Allow plain DNS for a resolver without DoT or DoH.
    #[serde(default)]
    plain: bool,
}

fn parse<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, ApiError> {
    serde_json::from_value(body).map_err(|e| ApiError::new(400, format!("Invalid request: {e}.")))
}

/// An NTP run, as the UI sees it.
#[derive(Clone, Serialize)]
pub struct NtpRun {
    pub id: String,
    /// running | done | cancelled
    pub status: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub total: usize,
    pub done: usize,
    pub samples: u32,
    pub nts: bool,
    pub results: Vec<crate::ntp::ServerResult>,
    pub consensus: Option<crate::ntp::Consensus>,
    /// Servers left out because they were asked a few minutes ago, or told us to stop.
    pub skipped: Vec<crate::ntp::Skipped>,
    /// Reference servers added because every server in the run was one you typed.
    pub added: Vec<String>,
    /// The longest wait between queries to one address.
    pub spacing_s: u64,
    #[serde(skip)]
    cancel: Arc<AtomicBool>,
}

#[derive(Deserialize)]
struct NtpRequest {
    servers: Vec<String>,
    /// Hosts typed by the user: `host`, `host:port`, `[v6]:port`.
    #[serde(default)]
    custom: Vec<String>,
    #[serde(default = "ntp_samples")]
    samples: u32,
    #[serde(default = "crate::bench::yes")]
    nts: bool,
}

fn ntp_samples() -> u32 {
    4
}

/// A saved list of Cached-test names.
#[derive(Clone, Deserialize, Serialize)]
struct NameList {
    name: String,
    names: Vec<String>,
}

#[derive(Deserialize)]
struct NameLists {
    lists: Vec<NameList>,
}

#[derive(Deserialize)]
struct ParseNames {
    text: String,
}

/// Per-query timeout for the deep-dive checks.
const DEEP_DIVE_TIMEOUT: Duration = Duration::from_millis(2000);
/// The 409 body when this process already has a run, look or trace going.
const RUN_ACTIVE: &str = "Wait for the current run to finish.";
/// The 409 body when another process holds the machine-wide measure lock.
const BUSY: &str = "Another Recursa window or terminal is measuring right now. Try again when it finishes.";

/// Saved lists kept, and the longest text that is read as one.
const MAX_LISTS: usize = 20;
const MAX_IMPORT_BYTES: usize = 1 << 20;

#[derive(Deserialize)]
struct NewResolver {
    ip: String,
    name: Option<String>,
    dot: Option<String>,
    doh: Option<String>,
}

pub async fn detect_vantage(app: Arc<AppState>) {
    let v = app.intel.vantage().await;
    *app.vantage.write().unwrap() = v;
}

/// The family a run uses given whether IPv6 works, and whether it was coerced to IPv4.
fn v6_family(family: bench::Family, v6_works: bool) -> (bench::Family, bool) {
    if family != bench::Family::V4 && !v6_works { (bench::Family::V4, true) } else { (family, false) }
}

/// Identify the local resolvers that aren't known yet, the system's and those added by hand: dnsmasq and Pi-hole by what
/// they say they are, the default gateway as a router's DNS proxy. A second at most per resolver, once per address.
async fn detect_forwarders(app: &AppState) {
    let added = app.store.custom_list().into_iter().filter_map(|v| v["name"].as_str()?.parse::<IpAddr>().ok());
    let todo: Vec<IpAddr> = {
        let known = app.forwarders.read().unwrap();
        let system = app.system.read().unwrap();
        let local: std::collections::BTreeSet<IpAddr> =
            system.iter().copied().chain(added).filter(|ip| catalog::is_private(ip) && !known.contains_key(ip)).collect();
        local.into_iter().collect()
    };
    if todo.is_empty() {
        return;
    }
    // The gateway's egress test needs this network's public address: look it up here if nothing has yet.
    if app.vantage.read().unwrap().is_null() {
        let v = app.intel.vantage().await;
        *app.vantage.write().unwrap() = v;
    }
    let public = app.vantage.read().unwrap()["ipv4"].as_str().and_then(|s| s.parse::<IpAddr>().ok());
    let found = tokio::task::spawn_blocking(move || {
        let gateway = crate::sysdns::default_gateway();
        todo.into_iter().map(|ip| (ip, crate::forwarder::identify(ip, gateway, public))).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    app.forwarders.write().unwrap().extend(found);
}

pub async fn detect_interception(app: Arc<AppState>) {
    if app.run_active.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(v) = tokio::task::spawn_blocking(crate::intercept::check).await {
        *app.interception.write().unwrap() = v;
    }
}

/// The DNS leak test in the background. It is skipped while a run is measuring; the conditions can run it later.
pub async fn detect_leak(app: Arc<AppState>) {
    if let Ok(v) = app.leak_test().await {
        *app.leak.write().unwrap() = v;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn app() -> Arc<AppState> {
        crate::install_crypto_provider();
        let db = std::env::temp_dir().join(format!("recursa-test-{:x}.db", fastrand::u64(..)));
        AppState::open(Some(db), false, crate::caps::Caps::BROWSER).unwrap()
    }

    fn export_of(run: Value) -> Value {
        let mut run = run;
        leave_out_network(&mut run);
        run
    }

    #[test]
    fn an_export_names_the_roles_of_its_own_ipv6_prefix() {
        let run = json!({
            "env": { "db": "/x", "vantage": { "ipv4": "198.51.100.7", "ipv6": "2001:db8:aa:bb01::7", "network": { "ip": "2001:db8:aa:bb01::7", "asn": 64500 } } },
            "resolvers": [
                { "id": "system-1", "group": "system", "label": "2001:db8:aa:bb02::1", "ipv4": ["192.168.1.1"], "ipv6": ["2001:db8:aa:bb02::1", "fe80::1"] },
                { "id": "cloudflare", "group": "public", "ipv6": ["2606:4700:4700::1111"] }
            ],
            "routes": { "x": { "hops": [
                { "ttl": 1, "addrs": ["2001:db8:aa:bb09::1"], "private": false },
                { "ttl": 2, "addrs": ["2001:db8:ab::1"], "private": false },
                { "ttl": 3, "addrs": ["10.0.0.1"], "private": true }
            ] } },
            "notes": [{ "text": "Lookups reached us from 2001:db8:aa:bb01::53 and [2001:db8:aa:bb11::2]:53, not 2606:4700:4700::1111 or 192.168.1.1." }]
        });
        let got = export_of(run);
        assert_eq!(got["env"], json!({ "vantage": { "network": { "asn": 64500 } } }));
        assert_eq!(got["resolvers"][0]["label"], "system resolver");
        assert_eq!(got["resolvers"][0]["ipv6"], json!(["system resolver", "fe80::1"]));
        assert_eq!(got["resolvers"][0]["ipv4"], json!(["192.168.1.1"]));
        assert_eq!(got["resolvers"][1]["ipv6"], json!(["2606:4700:4700::1111"]));
        assert_eq!(got["routes"]["x"]["hops"][0]["addrs"], json!(["hop 1"]));
        // Outside the /56: kept. IPv4, private or not, is kept.
        assert_eq!(got["routes"]["x"]["hops"][1]["addrs"], json!(["2001:db8:ab::1"]));
        assert_eq!(got["routes"]["x"]["hops"][2]["addrs"], json!(["10.0.0.1"]));
        assert_eq!(
            got["notes"][0]["text"],
            "Lookups reached us from this network and [this network]:53, not 2606:4700:4700::1111 or 192.168.1.1."
        );
    }

    #[test]
    fn an_export_without_an_ipv6_address_only_loses_the_usual() {
        let run = json!({
            "env": { "db": "/x", "vantage": { "ipv4": "198.51.100.7", "ipv6": null } },
            "resolvers": [{ "group": "system", "ipv6": ["2001:db8:aa:bb02::1"] }]
        });
        assert_eq!(
            export_of(run),
            json!({ "env": { "vantage": {} }, "resolvers": [{ "group": "system", "ipv6": ["2001:db8:aa:bb02::1"] }] })
        );
        // A unique-local or link-local address isn't a prefix to scrub.
        let run = json!({ "env": { "vantage": { "ipv6": "fd00::7" } }, "a": "fd00::1" });
        assert_eq!(export_of(run)["a"], "fd00::1");
    }

    #[tokio::test]
    async fn custom_entries_for_catalog_addresses_fold_into_the_catalog_entry() {
        let a = app();
        // Made by hand before Cogent was listed.
        for (ip, name) in [("66.28.0.45", "Cogent 1"), ("66.28.0.61", "Cogent 2")] {
            let r = Resolver::custom(ip.parse().unwrap(), Some(name.into()), None, None);
            a.store.custom_put(&r.id, &serde_json::to_value(&r).unwrap());
        }
        let all = a.resolvers();
        assert!(all.iter().all(|r| r.group != "custom"), "the hand-made entries are listed once, as the catalog's");
        let cogent: Vec<_> = all.iter().filter(|r| r.ipv4.iter().any(|x| x == "66.28.0.45" || x == "66.28.0.61")).collect();
        assert_eq!(cogent.len(), 1);
        assert_eq!(cogent[0].id, "cogent");
        assert!(!cogent[0].default, "hand-made entries don't add to the defaults");
        assert_eq!(cogent[0].aliases, ["custom-66-28-0-45", "custom-66-28-0-61"]);
    }

    #[tokio::test]
    async fn a_known_forwarder_is_marked_on_its_system_resolver() {
        let a = app();
        let ip: IpAddr = "192.0.2.53".parse().unwrap();
        *a.system.write().unwrap() = vec![ip, "203.0.113.9".parse().unwrap()];
        a.forwarders.write().unwrap().insert(ip, Some("Pi-hole (dnsmasq-pi-hole-v2.93)".into()));
        let all = a.resolvers();
        assert_eq!(all[0].forwarder.as_deref(), Some("Pi-hole (dnsmasq-pi-hole-v2.93)"));
        assert_eq!(all[1].forwarder, None, "an ISP resolver stays a candidate");
        // The same holds for one added by hand: a router's address that this computer isn't set to use.
        let router: IpAddr = "192.0.2.1".parse().unwrap();
        let r = Resolver::custom(router, Some("Gateway".into()), None, None);
        a.store.custom_put(&r.id, &serde_json::to_value(&r).unwrap());
        a.forwarders.write().unwrap().insert(router, Some("your default gateway (a router's DNS proxy)".into()));
        let all = a.resolvers();
        assert!(all.iter().find(|x| x.id == r.id).unwrap().forwarder.is_some());
    }

    #[tokio::test]
    async fn cached_lists_are_read_saved_and_checked() {
        let a = app();
        *a.system.write().unwrap() = vec![];
        let get = |s: String| serde_json::from_str::<Value>(&s).unwrap();
        // Reading a pasted list keeps the good names and says what it skipped.
        let r = get(a
            .call("POST", "/api/cached-lists/parse", json!({ "text": "Example.com\nbad\nhttps://news.example.org/x\n" }))
            .await
            .unwrap());
        assert_eq!(r["names"], json!(["example.com", "news.example.org"]));
        assert_eq!(r["skipped"][0]["text"], "bad");
        // Saved lists come back normalized; the defaults and the limit come with them.
        let saved = json!({ "lists": [{ "name": " Home ", "names": ["A.com", "b.org", "a.com."] }] });
        let r = get(a.call("PUT", "/api/cached-lists", saved).await.unwrap());
        assert_eq!(r["lists"][0], json!({ "name": "Home", "names": ["a.com", "b.org"] }));
        let r = get(a.call("GET", "/api/cached-lists", Value::Null).await.unwrap());
        assert_eq!((r["lists"][0]["name"].as_str(), r["max"].as_u64()), (Some("Home"), Some(50)));
        assert_eq!(r["default"].as_array().unwrap().len(), crate::bench::CACHED_NAMES.len());
        for bad in [
            json!({ "lists": [{ "name": "A", "names": ["x.com"] }, { "name": "a", "names": ["y.com"] }] }),
            json!({ "lists": [{ "name": "", "names": ["x.com"] }] }),
            json!({ "lists": [{ "name": "Bad", "names": ["nope"] }] }),
        ] {
            assert_eq!(a.call("PUT", "/api/cached-lists", bad).await.unwrap_err().status, 400);
        }
        // A run with a name that can't be a host name is refused before anything is measured.
        let mut cfg = RunConfig::with_resolvers(vec!["cloudflare".into()]);
        cfg.cached_names = vec!["example.com".into(), "nope".into()];
        let e = a.launch(cfg).await.err().expect("refused");
        assert!(e.status == 400 && e.error.contains("nope"), "{} {}", e.status, e.error);
    }

    #[tokio::test]
    async fn ntp_runs_are_checked_before_anything_is_sent() {
        let a = app();
        let get = |s: String| serde_json::from_str::<Value>(&s).unwrap();
        let r = get(a.call("GET", "/api/ntp", Value::Null).await.unwrap());
        assert!(r["catalog"].as_array().is_some_and(|c| c.len() > 40));
        assert_eq!((r["run"].is_null(), r["spacing_s"].as_u64(), r["cooldown_s"].as_u64()), (true, Some(8), Some(600)));
        let live = get(a.call("GET", "/api/ntp?live=1", Value::Null).await.unwrap());
        assert!(live["catalog"].is_null() && live["run"].is_null() && live["now"].is_u64());
        let nope = a.call("POST", "/api/ntp/run", json!({ "servers": ["google", "no-such-server"] })).await.unwrap_err();
        assert!(nope.status == 400 && nope.error.contains("no-such-server"), "{} {}", nope.status, nope.error);
        assert_eq!(a.call("POST", "/api/ntp/run", json!({ "servers": [] })).await.unwrap_err().status, 400);
        // A host you type is checked too: a bad one is a 400 that says which, and so is a fifth.
        let bad = a.call("POST", "/api/ntp/run", json!({ "servers": [], "custom": ["ntp.lan:99999"] })).await.unwrap_err();
        assert!(bad.status == 400 && bad.error.contains("ntp.lan:99999"), "{} {}", bad.status, bad.error);
        let many: Vec<String> = (0..5).map(|i| format!("h{i}.lan")).collect();
        assert_eq!(a.call("POST", "/api/ntp/run", json!({ "servers": [], "custom": many })).await.unwrap_err().status, 400);
        // Nothing was started, so the measurement slot is free.
        assert!(!a.run_active.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn the_border_monitor_is_configured_and_read_back_empty() {
        let a = app();
        let get = |path: &'static str| {
            let a = a.clone();
            async move { serde_json::from_str::<Value>(&a.call("GET", path, Value::Null).await.unwrap()).unwrap() }
        };
        assert_eq!(get("/api/bootstrap").await["border_monitor"]["enabled"], false);
        let cfg = json!({ "enabled": true, "interval_min": 1, "retention_days": 9999 });
        let saved: Value = serde_json::from_str(&a.call("PUT", "/api/network/border", cfg).await.unwrap()).unwrap();
        assert_eq!((saved["interval_min"].as_u64(), saved["retention_days"].as_u64()), (Some(2), Some(365)));
        let v = get("/api/network/border?hours=24").await;
        assert_eq!(
            (v["config"]["enabled"].as_bool(), v["last"].is_null(), v["history"]["pairs"].as_array().map(Vec::len)),
            (Some(true), true, Some(0))
        );
        assert!(v["cap"].is_string());
        assert_eq!(get("/api/network/border/last").await, json!({ "last": null }));
        let cleared: Value = serde_json::from_str(&a.call("DELETE", "/api/network/border/history", Value::Null).await.unwrap()).unwrap();
        assert_eq!(cleared["cleared"], true);
    }

    #[tokio::test]
    async fn the_ntp_monitor_is_configured_recorded_and_cleared() {
        let a = app();
        let get = |days: &'static str| {
            let a = a.clone();
            async move {
                serde_json::from_str::<Value>(&a.call("GET", &format!("/api/ntp/monitor?days={days}"), Value::Null).await.unwrap()).unwrap()
            }
        };
        let v = get("7").await;
        assert_eq!((v["config"]["enabled"].as_bool(), v["last"].is_null()), (Some(false), true));
        // The interval is held to what is gentle, and a typed host must be an address.
        let cfg = json!({ "enabled": true, "interval_min": 1, "servers": ["cloudflare", "ntp.lan:1123"], "retention_days": 9999 });
        let saved: Value = serde_json::from_str(&a.call("PUT", "/api/ntp/monitor", cfg).await.unwrap()).unwrap();
        assert_eq!((saved["interval_min"].as_u64(), saved["retention_days"].as_u64()), (Some(15), Some(365)));
        assert_eq!(a.ntp_monitor.borrow().servers.len(), 2);
        let bad = json!({ "enabled": true, "interval_min": 30, "servers": ["not a host!"], "retention_days": 30 });
        assert_eq!(a.call("PUT", "/api/ntp/monitor", bad).await.unwrap_err().status, 400);
        let none = json!({ "enabled": true, "interval_min": 30, "servers": [], "retention_days": 30 });
        assert_eq!(a.call("PUT", "/api/ntp/monitor", none).await.unwrap_err().status, 400);
        // What was recorded comes back summarised, and can be cleared.
        let now = bench::now_ms();
        let row = |ts: i64, off: f64| crate::store::NtpRow {
            ts,
            server: "cloudflare".into(),
            offset_ms: Some(off),
            bound_ms: Some(5.0),
            delay_ms: Some(20.0),
            stratum: Some(3),
            ok: true,
            kind: None,
            sel: Some("truechimer".into()),
        };
        a.store.ntp_record(&[row(now - 7_200_000, 1.0), row(now - 3_600_000, 2.0)], None);
        let v = get("1").await;
        assert_eq!((v["history"]["cycles"].as_u64(), v["history"]["servers"][0]["stats"]["up_pct"].as_f64()), (Some(2), Some(100.0)));
        assert_eq!(v["last"].as_i64(), Some(now - 3_600_000));
        a.call("DELETE", "/api/ntp/monitor/history", Value::Null).await.unwrap();
        assert_eq!(get("1").await["history"]["cycles"].as_u64(), Some(0));
    }

    #[test]
    fn a_cleanup_keeps_a_run_that_could_not_be_saved() {
        let a = app();
        let old = bench::now_ms() - 200 * 86_400_000;
        a.store.save_run("old", old, None, "done", &json!({}), "{}").unwrap();
        for id in ["old", "unsaved"] {
            a.runs.lock().unwrap().insert(id.into(), Arc::new(bench::tests::handle(&["google"])));
        }
        assert_eq!(a.cleanup_runs(), 1);
        assert!(a.run_handle("old").is_none());
        assert!(a.export("unsaved", false).is_some());
    }

    #[tokio::test]
    async fn runs_are_saved_cleared_and_cleaned_up_by_the_housekeeping_setting() {
        let a = app();
        let get = |s: String| serde_json::from_str::<Value>(&s).unwrap();
        let now = bench::now_ms();
        let day = 86_400_000;
        for (i, id) in ["r1", "r2", "r3"].iter().enumerate() {
            a.store.save_run(id, now - (3 - i as i64) * 100 * day, None, "done", &json!({}), "{}").unwrap();
        }
        a.store.save_run("r4", now, None, "done", &json!({}), "{}").unwrap();
        // Defaults: 50 runs, 90 days.
        let cfg = get(a.call("GET", "/api/housekeeping", Value::Null).await.unwrap());
        assert_eq!(cfg, json!({ "keep_runs": 50, "keep_days": 90 }));
        assert_eq!(a.call("PUT", "/api/runs/zzz/saved", json!({ "saved": true })).await.unwrap_err().status, 404);
        assert_eq!(a.call("PUT", "/api/runs/r1/saved", json!({})).await.unwrap_err().status, 400);
        let r = get(a.call("PUT", "/api/runs/r1/saved", json!({ "saved": true })).await.unwrap());
        assert_eq!(r, json!({ "id": "r1", "saved": true }));
        let rows = get(a.call("GET", "/api/runs", Value::Null).await.unwrap());
        assert_eq!(rows[3]["saved"], true);
        // The 90-day rule: r2 and r3 are 200 and 100 days old, r1 is saved and 300 days old.
        assert_eq!(a.cleanup_runs(), 2);
        let ids = |rows: Value| rows.as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(get(a.call("GET", "/api/runs", Value::Null).await.unwrap())), ["r4", "r1"]);
        // Days off, keep one run: still nothing but unsaved runs beyond the newest go.
        let saved = get(a.call("PUT", "/api/housekeeping", json!({ "keep_runs": 1, "keep_days": null })).await.unwrap());
        assert_eq!(saved, json!({ "keep_runs": 1, "keep_days": null }));
        a.store.save_run("r5", now + 1, None, "done", &json!({}), "{}").unwrap();
        assert_eq!(a.cleanup_runs(), 1);
        assert_eq!(ids(get(a.call("GET", "/api/runs", Value::Null).await.unwrap())), ["r5", "r1"]);
        // Out-of-range values are clamped, and a bad body is refused.
        let saved = get(a.call("PUT", "/api/housekeeping", json!({ "keep_runs": 0, "keep_days": 99999 })).await.unwrap());
        assert_eq!(saved, json!({ "keep_runs": 1, "keep_days": 3650 }));
        assert_eq!(a.call("PUT", "/api/housekeeping", json!({ "keep_runs": "many" })).await.unwrap_err().status, 400);
        assert_eq!(a.call("PUT", "/api/housekeeping", json!({ "keep_run": 5 })).await.unwrap_err().status, 400);
        assert_eq!(a.call("PUT", "/api/housekeeping", json!(7)).await.unwrap_err().status, 400);
        // A key left out keeps that rule.
        let saved = get(a.call("PUT", "/api/housekeeping", json!({ "keep_runs": 20 })).await.unwrap());
        assert_eq!(saved, json!({ "keep_runs": 20, "keep_days": 3650 }));
        let saved = get(a.call("PUT", "/api/housekeeping", json!({})).await.unwrap());
        assert_eq!(saved, json!({ "keep_runs": 20, "keep_days": 3650 }));
        // Clear all: the saved run stays, and the count says how many went.
        let r = get(a.call("DELETE", "/api/runs", Value::Null).await.unwrap());
        assert_eq!(r, json!({ "deleted": 1 }));
        assert_eq!(ids(get(a.call("GET", "/api/runs", Value::Null).await.unwrap())), ["r1"]);
    }

    #[tokio::test]
    async fn routes_and_errors() {
        let a = app();
        assert!(!a.resolvers().is_empty());
        // The prefix is optional and the query string is parsed.
        let m: Value = serde_json::from_str(&a.call("GET", "monitor?hours=5", Value::Null).await.unwrap()).unwrap();
        assert!(m["config"].is_object());
        assert_eq!(a.call("GET", "/api/nope", Value::Null).await.unwrap_err().status, 404);
        assert_eq!(a.call("GET", "/apiruns", Value::Null).await.unwrap_err().status, 404);
        assert_eq!(a.call("GET", "/api/runs/zzz", Value::Null).await.unwrap_err().status, 404);
        assert_eq!(a.call("POST", "/api/runs", Value::Null).await.unwrap_err().status, 400);
        assert_eq!(a.call("POST", "/api/runs", json!({"resolvers": []})).await.unwrap_err().status, 400);
        // A custom entry for the system resolver's address names that row; it isn't listed twice.
        *a.system.write().unwrap() = vec!["192.0.2.53".parse().unwrap()];
        let row: Value =
            serde_json::from_str(&a.call("POST", "/api/resolvers", json!({"ip": "192.0.2.53", "name": "Pi-hole"})).await.unwrap()).unwrap();
        assert_eq!((row["id"].as_str(), row["provider"].as_str()), (Some("system-0"), Some("Pi-hole")));
        assert_eq!(row["custom_id"], "custom-192-0-2-53");
        assert_eq!(a.resolvers().iter().filter(|r| r.name == "192.0.2.53").count(), 1);
        a.call("DELETE", "/api/resolvers/custom-192-0-2-53", Value::Null).await.unwrap();
        assert_eq!(a.resolvers()[0].provider, "System resolver");
        // A system resolver that is a catalog entry is labelled and left out of Defaults.
        *a.system.write().unwrap() = vec!["1.1.1.1".parse().unwrap()];
        let sys = a.resolvers().into_iter().next().unwrap();
        assert_eq!((sys.variant.as_str(), sys.default), ("Primary · Cloudflare Standard", false));
        for (ip, why) in
            [("255.255.255.255", "not a server"), ("224.0.0.251", "not a server"), ("::", "not a server"), ("1.1.1.1", "Cloudflare")]
        {
            let e = a.call("POST", "/api/resolvers", json!({ "ip": ip })).await.unwrap_err();
            assert!(e.status == 400 && e.error.contains(why), "{ip}: {}", e.error);
        }
        let mapped: Value =
            serde_json::from_str(&a.call("POST", "/api/resolvers", json!({"ip": "::ffff:192.0.2.9"})).await.unwrap()).unwrap();
        assert_eq!(mapped["ipv4"][0], "192.0.2.9");
        let mut cfg: Value = serde_json::from_str(&a.call("GET", "/api/bootstrap", Value::Null).await.unwrap()).unwrap();
        cfg["defaults"]["tests"] = json!([]);
        assert_eq!(a.call("POST", "/api/runs", cfg["defaults"].clone()).await.unwrap_err().error, "Pick at least one test.");
        let bad = a.call("POST", "/api/resolvers", json!({"ip": "not-an-ip"})).await.unwrap_err();
        assert_eq!((bad.status, bad.error.as_str()), (400, "That isn't an IPv4 or IPv6 address."));
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", a.store.path.display()));
        }
    }

    #[tokio::test]
    async fn the_run_csv_defuses_names_that_look_like_formulas() {
        let a = app();
        let body = json!({
            "targets": [{ "resolver_id": "custom-1", "provider": "=HYPERLINK(\"x\")", "variant": "@home, v2", "transport": "udp", "family": "v4", "ip": "192.0.2.1" }],
            "samples": [{ "t": 0, "us": 1500, "k": "cached", "i": 0, "o": "ok", "at": 10, "x": false }],
        });
        a.store.save_run("r1", bench::now_ms(), None, "done", &json!({}), &body.to_string()).unwrap();
        let csv = a.export("r1", true).unwrap().body;
        assert!(csv.starts_with("schema_version,resolver_id,"));
        assert_eq!(
            csv.lines().nth(1),
            Some("1,custom-1,\"'=HYPERLINK(\"\"x\"\")\",\"'@home, v2\",udp,v4,192.0.2.1,cached,0,ok,1.500,10,0")
        );
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", a.store.path.display()));
        }
    }

    #[tokio::test]
    async fn both_run_exports_leave_out_resolvers_on_the_own_ipv6_prefix() {
        let a = app();
        let own = "custom-2001-db8-aa-bb02--53";
        let target =
            |id: &str, ip: &str| json!({ "resolver_id": id, "provider": "P", "variant": "", "transport": "udp", "family": "v6", "ip": ip });
        let sample = |t: u32| json!({ "t": t, "us": 1500, "k": "cached", "i": 0, "o": "ok", "at": 10, "x": false });
        let body = json!({
            "env": { "vantage": { "ipv6": "2001:db8:aa:bb01::7" } },
            "resolvers": [
                { "id": "system-0", "group": "system", "custom_id": "custom-2001-db8-aa-bb03--53" },
                { "id": own, "group": "custom" },
                { "id": "custom-2001-db8-ff--1", "group": "custom" }
            ],
            "targets": [target(own, "2001:db8:aa:bb02::53"), target("custom-2001-db8-ff--1", "2001:db8:ff::1")],
            "samples": [sample(0), sample(1)],
            "probes": { own: { "ok": true } },
        });
        a.store.save_run("r1", bench::now_ms(), None, "done", &json!({}), &body.to_string()).unwrap();
        let csv = a.export("r1", true).unwrap().body;
        assert_eq!(csv.lines().nth(1), Some("1,custom-own-2,P,,udp,v6,this network,cached,0,ok,1.500,10,0"));
        assert_eq!(csv.lines().nth(2), Some("1,custom-2001-db8-ff--1,P,,udp,v6,2001:db8:ff::1,cached,0,ok,1.500,10,0"));
        let text = a.export("r1", false).unwrap().body;
        assert!(!text.contains("db8-aa") && !text.contains("db8:aa"), "{text}");
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["resolvers"][0]["custom_id"], "custom-own-1");
        assert_eq!(out["resolvers"][1]["id"], "custom-own-2");
        assert_eq!(out["probes"]["custom-own-2"]["ok"], true);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", a.store.path.display()));
        }
    }

    #[test]
    fn a_family_with_ipv6_falls_back_to_ipv4_only_where_ipv6_does_not_work() {
        use bench::Family::{Both, V4, V6};
        assert_eq!(v6_family(Both, false), (V4, true));
        assert_eq!(v6_family(V6, false), (V4, true));
        assert_eq!(v6_family(V4, false), (V4, false));
        assert_eq!(v6_family(Both, true), (Both, false));
        assert_eq!(v6_family(V6, true), (V6, false));
    }

    #[tokio::test]
    async fn the_run_json_leaves_out_the_database_path_and_public_address() {
        let a = app();
        let body = json!({
            "env": {
                "platform": "macos",
                "db": "/Users/someone/Library/recursa.db",
                "vantage": { "ipv4": "203.0.113.9", "ipv6": "2001:db8::9", "ipv6_reachable": true,
                             "network": { "ip": "203.0.113.9", "asn": 64500, "holder": "Example" } }
            },
            "samples": []
        });
        a.store.save_run("r1", bench::now_ms(), None, "done", &json!({}), &body.to_string()).unwrap();
        let out: Value = serde_json::from_str(&a.export("r1", false).unwrap().body).unwrap();
        assert_eq!(out["schema_version"], RUN_SCHEMA_VERSION);
        assert_eq!(
            out["env"],
            json!({ "platform": "macos", "vantage": { "ipv6_reachable": true, "network": { "asn": 64500, "holder": "Example" } } })
        );
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", a.store.path.display()));
        }
    }

    use crate::store::{DOWNLOADED, HISTORY};

    /// An app on a database in its own directory, with one row in every table, the settings the Data pane touches, an
    /// `isp` folder (not Recursa's, outside the default data folder).
    fn seeded() -> (Arc<AppState>, PathBuf) {
        crate::install_crypto_provider();
        let dir = std::env::temp_dir().join(format!("recursa-data-test-{:x}", fastrand::u64(..)));
        let a = AppState::open(Some(dir.join("recursa.db")), false, crate::caps::Caps::BROWSER).unwrap();
        let c = rusqlite::Connection::open(&a.store.path).unwrap();
        c.execute_batch(
            "INSERT INTO runs(id, started_at, status, summary, body, saved) VALUES('r1', 1, 'done', '{}', '{}', 1);
             INSERT INTO monitor(ts, resolver_id, test, us, ok) VALUES(1, 'x', 't', 5, 1);
             INSERT INTO cache VALUES('k', 1, '{}');
             INSERT INTO custom VALUES('c', '{}');
             INSERT INTO monitor_hour(hour, resolver_id, n, ok, cycles, up, first_ts, last_ts, lat) VALUES(1, 'x', 1, 1, 1, 1, 1, 1, x'00');
             INSERT INTO monitor_outage(resolver_id, started, ended, cycles, recovered) VALUES('x', 1, 2, 1, NULL);
             INSERT INTO monitor_gap VALUES(1, 2, 'sleep');
             INSERT INTO ntp_sample(ts, server, ok) VALUES(1, 's', 1);
             INSERT INTO ntp_clock VALUES(1, 0.5, 1.0, 3, 2);
             INSERT INTO border_pair(cdn, target, near, near_ttl, far, far_ttl, kind, found_at) VALUES('c', 't', 'n', 1, 'f', 2, 'k', 1);
             INSERT INTO border_sample(ts, pair) VALUES(1, 1);
             INSERT INTO pfx2as VALUES(24, 1, 64500, 0);
             INSERT INTO pfx2as6 VALUES(32, x'00', 64500, 0);
             INSERT INTO asrel VALUES(1, 2, 0);
             INSERT INTO netmap_run VALUES(1, 1, '{}');
             INSERT INTO pdb_sync VALUES('ix', 1, NULL);
             INSERT INTO pdb_ix(id) VALUES(1);
             INSERT INTO pdb_ixpfx(id) VALUES(1);
             INSERT INTO pdb_netixlan(id) VALUES(1);
             INSERT INTO pdb_fac(id) VALUES(1);
             INSERT INTO pdb_netfac(id) VALUES(1);
             INSERT INTO pdb_net(id) VALUES(1);
             INSERT INTO rdap_block VALUES(x'00', x'01', '{}', 1);",
        )
        .unwrap();
        for k in forgotten_settings() {
            a.store.put(k, &"x");
        }
        for k in [crate::netmap::pdb::ACCEPTED, crate::netmap::rdap::ACCEPTED, crate::netmap::RDNS] {
            a.store.put(k, &true);
        }
        let on = MonitorConfig { enabled: true, interval_min: 15, ..Default::default() };
        a.set_monitor(on);
        a.store.put("cached_lists", &json!([{ "name": "Home", "names": ["a.com"] }]));
        a.store.put("housekeeping", &json!({ "keep_runs": 5, "keep_days": null }));
        a.store.put("ntp_asked", &json!({ "s": 1 }));
        a.store.put(UPDATE_CHECK, &false);
        std::fs::create_dir_all(dir.join("isp")).unwrap();
        std::fs::write(dir.join("isp").join("x.json"), "{}").unwrap();
        (a, dir)
    }

    fn count(a: &AppState, table: &str) -> i64 {
        let c = rusqlite::Connection::open(&a.store.path).unwrap();
        c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    fn setting_keys(a: &AppState) -> Vec<String> {
        let c = rusqlite::Connection::open(&a.store.path).unwrap();
        let mut q = c.prepare("SELECT key FROM settings ORDER BY key").unwrap();
        q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[tokio::test]
    async fn clear_cache_removes_downloaded_data_and_keeps_the_rest() {
        let (a, dir) = seeded();
        let r: Value = serde_json::from_str(&a.call("DELETE", "/api/cache", Value::Null).await.unwrap()).unwrap();
        assert!(r["freed"].is_u64());
        for t in DOWNLOADED {
            assert_eq!(count(&a, t), 0, "{t}");
        }
        for t in HISTORY {
            assert_eq!(count(&a, t), 1, "{t}");
        }
        let keys = setting_keys(&a);
        for gone in forgotten_settings() {
            assert!(!keys.iter().any(|k| k == gone), "{gone}");
        }
        for kept in [
            "netmap.peeringdb_accepted",
            "netmap.rdap_accepted",
            "netmap.rdns",
            "monitor",
            "cached_lists",
            "housekeeping",
            "ntp_asked",
            UPDATE_CHECK,
        ] {
            assert!(keys.iter().any(|k| k == kept), "{kept}");
        }
        assert!(a.monitor.borrow().enabled);
        assert!(dir.join("isp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clear_all_data_returns_to_a_fresh_install() {
        let (a, dir) = seeded();
        a.ntp_monitor.send_replace(NtpMonitorConfig { enabled: true, ..Default::default() });
        a.border_monitor.send_replace(BorderMonitorConfig { enabled: true, ..Default::default() });
        *a.edges.lock().unwrap() = Some(Default::default());
        let watching = a.monitor.subscribe();
        let r: Value = serde_json::from_str(&a.call("DELETE", "/api/data", Value::Null).await.unwrap()).unwrap();
        assert!(r["freed"].is_u64());
        for t in DOWNLOADED.iter().chain(HISTORY.iter()) {
            assert_eq!(count(&a, t), 0, "{t}");
        }
        // Only the NTP politeness ledger stays; the monitors are at their defaults, here and for any other process.
        assert_eq!(setting_keys(&a), ["ntp_asked"]);
        assert!(watching.has_changed().unwrap());
        assert_eq!(*a.monitor.borrow(), MonitorConfig::default());
        assert_eq!(*a.ntp_monitor.borrow(), NtpMonitorConfig::default());
        assert_eq!(*a.border_monitor.borrow(), BorderMonitorConfig::default());
        assert!(a.edges.lock().unwrap().is_none());
        assert!(dir.join("isp").exists());
        // Every table is in one of the lists, so a new one can't be missed.
        let c = rusqlite::Connection::open(&a.store.path).unwrap();
        let mut q = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").unwrap();
        for t in q.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap) {
            assert!(t == "settings" || DOWNLOADED.contains(&t.as_str()) || HISTORY.contains(&t.as_str()), "{t}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_newer_release_is_offered_unless_the_check_is_off() {
        let (a, dir) = seeded();
        let get = async || serde_json::from_str::<Value>(&a.call("GET", "/api/update", Value::Null).await.unwrap()).unwrap();
        a.store.cache_put("release:latest", &json!("999.0.0"));
        assert_eq!(get().await, json!({ "on": false, "available": null }));
        a.call("PUT", "/api/update", json!({ "on": true })).await.unwrap();
        assert_eq!(get().await, json!({ "on": true, "available": "999.0.0" }));
        assert_eq!(a.bootstrap()["update"], json!({ "on": true, "available": "999.0.0" }));
        a.store.cache_put("release:latest", &json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(get().await, json!({ "on": true, "available": null }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clearing_is_refused_while_a_run_is_active() {
        let (a, dir) = seeded();
        a.run_active.store(true, Ordering::SeqCst);
        for path in ["/api/cache", "/api/data"] {
            assert_eq!(a.call("DELETE", path, Value::Null).await.unwrap_err().status, 409, "{path}");
        }
        assert_eq!(count(&a, "runs"), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_leak_test_is_refused_while_a_run_is_active() {
        let (a, dir) = seeded();
        a.run_active.store(true, Ordering::SeqCst);
        assert_eq!(a.call("POST", "/api/leak", Value::Null).await.unwrap_err().status, 409);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_leak_result_is_carried_in_the_environment() {
        let (a, dir) = seeded();
        assert!(a.env()["leak"].is_null());
        *a.leak.write().unwrap() = json!({"verdict": "x"});
        assert_eq!(a.env()["leak"]["verdict"], "x");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clearing_is_refused_while_a_download_is_going_and_claims_the_slot() {
        let (a, dir) = seeded();
        a.netmap.fetching.store(true, Ordering::SeqCst);
        assert_eq!(a.call("DELETE", "/api/cache", Value::Null).await.unwrap_err().status, 409);
        assert_eq!(count(&a, "asrel"), 1);
        a.netmap.fetching.store(false, Ordering::SeqCst);
        // Either download: the prefix table's has a flag of its own.
        a.netmap.fetching_pfx2as.store(true, Ordering::SeqCst);
        assert_eq!(a.call("DELETE", "/api/cache", Value::Null).await.unwrap_err().status, 409);
        assert!(!a.netmap.fetching.load(Ordering::SeqCst), "the refused clear let the other flag go");
        a.netmap.fetching_pfx2as.store(false, Ordering::SeqCst);
        // A feed or status fetch in flight: the same answer.
        let fetch = a.intel.fetches.clone().try_read_owned().unwrap();
        assert_eq!(a.call("DELETE", "/api/cache", Value::Null).await.unwrap_err().status, 409);
        assert!(!a.netmap.fetching.load(Ordering::SeqCst) && !a.netmap.fetching_pfx2as.load(Ordering::SeqCst));
        drop(fetch);
        a.call("DELETE", "/api/cache", Value::Null).await.unwrap();
        // Released with the clear: the next refresh may start.
        assert!(!a.netmap.fetching.load(Ordering::SeqCst) && !a.netmap.fetching_pfx2as.load(Ordering::SeqCst));
        assert!(a.intel.fetches.try_write().is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closing_waits_for_a_run_s_snapshot_and_leaves_no_journal() {
        let (a, dir) = seeded();
        let wal = PathBuf::from(format!("{}-wal", a.store.path.display()));
        assert!(std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0));
        // A run holds its prefix snapshot until it sees the cancel that closing sets.
        let snapshot = crate::netmap::attr::Pfx2as::open(&a.store).unwrap();
        let run = a.clone();
        let t = std::thread::spawn(move || {
            while !run.netmap.cancel.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            drop(snapshot);
        });
        a.close();
        t.join().unwrap();
        assert!(!wal.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn leftover_isp_folder_goes_only_beside_the_shared_database() {
        let dir = std::env::temp_dir().join(format!("recursa-isp-test-{:x}", fastrand::u64(..)));
        std::fs::create_dir_all(dir.join("isp")).unwrap();
        std::fs::write(dir.join("isp").join("x.json"), "{}").unwrap();
        assert_eq!(remove_leftovers(&dir, false), 0);
        assert!(dir.join("isp").is_dir());
        assert_eq!(remove_leftovers(&dir, true), 2);
        assert!(!dir.join("isp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
