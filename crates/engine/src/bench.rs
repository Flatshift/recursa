//! Benchmark orchestration.
//!
//! A run moves through: setup (bootstrap DoH/DoT endpoints, prepare filter test sets,
//! open connections) → warm-up (prime ARP/NAT/route caches and resolver caches; detect
//! unreachable targets) → measured phases (cached, uncached, TLD) → path check
//! (interception) → capability probes → CDN mapping → network intel. Measurement happens
//! on dedicated, prioritized OS threads. Within each round every target gets one query in
//! a freshly shuffled order, so no resolver gains from when it was tested. No other
//! network activity is allowed while measured phases run.

use crate::catalog::Resolver;
use crate::dns::{self, QuerySpec};
use crate::endpoints;
use crate::intel::{Feed, Intel};
use crate::net::{self, Endpoint, Exchanger, Transport, UdpX, XErr};
use crate::probes::{self, check, rand_label};
use crate::rov;
use crate::{cdn, clock, deepdive, link, stats};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Pause after each query in Accurate mode; the Deep Dive spaces its few queries the same way.
pub(crate) const ACCURATE_GAP: Duration = Duration::from_millis(4);

/// One TLD query every 100 ms to a resolver across all its transports (10 q/s), because random-label NXDOMAIN
/// traffic is what abuse heuristics key on. A four-transport resolver's TLD phase takes about 12 s at 30 samples
/// instead of about 4 s. Cached and Uncached are not paced this way.
pub(crate) const TLD_RESOLVER_GAP: Duration = Duration::from_millis(100);

pub(crate) const CACHED_NAMES: &[&str] = &[
    "www.google.com",
    "www.youtube.com",
    "www.wikipedia.org",
    "www.amazon.com",
    "www.apple.com",
    "www.microsoft.com",
    "www.netflix.com",
    "www.reddit.com",
];
/// Unsigned wildcard zones: every random label resolves, and no aggressive-NSEC
/// synthesis is possible, so each query forces the resolver to ask the authority.
/// Each is hosted by a different DNS provider (NS1, Vercel, Google Cloud DNS, Route 53),
/// so the Uncached test isn't a measure of the path to one of them. Setup checks them first.
pub(crate) const UNCACHED_ZONES: &[&str] = &["github.io", "vercel.app", "firebaseapp.com", "onrender.com"];
/// TLDs for the TLD test, each run by a different registry operator (Verisign, Identity Digital, Nominet).
/// Each proves a name doesn't exist with hashed, opt-out NSEC3, from which no resolver may answer a different
/// name (RFC 8198). Setup checks them first.
const TLD_ZONES: &[&str] = &["com", "org", "uk"];

/// The zones the random-name tests rotate through, after the setup checks.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fresh {
    pub zones: Vec<String>,
    pub tlds: Vec<String>,
}

impl Fresh {
    pub(crate) fn defaults() -> Self {
        Fresh { zones: UNCACHED_ZONES.iter().map(|z| z.to_string()).collect(), tlds: TLD_ZONES.iter().map(|t| t.to_string()).collect() }
    }
}

/// What a timeout or a failed answer costs, in ms, when the composite counts it: a stub resolver waits about a
/// second before it asks again, and the user is without an answer either way. The UI mirrors this.
pub(crate) const TIMEOUT_COST_MS: f64 = 1000.0;
/// Failures from this many distinct resolvers inside one window of this length are a network blip from here (mirrors the UI).
pub(crate) const BLIP_WINDOW_MS: u32 = 2000;
pub(crate) const BLIP_RESOLVERS: usize = 3;
/// Share of the resolvers measuring in a test that must fail in one bucket for a blip, once that passes [`BLIP_RESOLVERS`].
pub(crate) const BLIP_SHARE: f64 = 0.5;

/// Consecutive timeouts after which a target is dropped from the rest of the run.
const DROP_AFTER: u32 = 6;
/// Share of reliable answers needed to rank (mirrors the UI).
pub(crate) const RELIABLE: f64 = 0.98;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestKind {
    Cached,
    Uncached,
    Tld,
}

impl TestKind {
    const ALL: [TestKind; 3] = [TestKind::Cached, TestKind::Uncached, TestKind::Tld];

    pub fn key(self) -> &'static str {
        match self {
            TestKind::Cached => "cached",
            TestKind::Uncached => "uncached",
            TestKind::Tld => "tld",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Accurate,
    Quick,
    /// Two to four resolvers asked one name every slot (75, 300 or 600 ms, see [`Pacing`]), 5,000 or 10,000 times (see [`crate::extended`]).
    Extended,
}

/// How fast an Extended run asks: one slot every `gap_ms`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pacing {
    /// Saved runs from before the rename hold "quick".
    #[serde(alias = "quick")]
    Fast,
    #[default]
    Standard,
    Thorough,
}

impl Pacing {
    pub fn gap_ms(self) -> u64 {
        match self {
            Pacing::Fast => 75,
            Pacing::Standard => 300,
            Pacing::Thorough => 600,
        }
    }

    /// Connections per resolver: enough that a query lost to the timeout doesn't hold up the next sends.
    pub(crate) fn workers(self) -> usize {
        match self {
            Pacing::Fast => 32,
            Pacing::Standard | Pacing::Thorough => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    #[default]
    V4,
    V6,
    Both,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilterProbes {
    /// Malware and phishing blocking, with the test names blocking services publish. Live feed hosts are only
    /// looked up from a Deep Dive or a run's live threat test (see [`crate::deepdive::live_blocking`]).
    #[serde(default = "yes")]
    pub threats: bool,
    #[serde(default = "yes")]
    pub ads: bool,
    /// Adult-content blocking, with published test names. Off by default: the lookups are visible to the network.
    #[serde(default)]
    pub adult: bool,
}

impl Default for FilterProbes {
    fn default() -> Self {
        FilterProbes { threats: true, ads: true, adult: false }
    }
}

pub(crate) fn yes() -> bool {
    true
}
fn default_transports() -> Vec<Transport> {
    vec![Transport::Udp]
}
fn default_tests() -> Vec<TestKind> {
    TestKind::ALL.to_vec()
}
fn default_samples() -> u32 {
    60
}
pub(crate) const QUERY_TIMEOUT_MS: u64 = 2000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunConfig {
    pub resolvers: Vec<String>,
    #[serde(default = "default_transports")]
    pub transports: Vec<Transport>,
    #[serde(default)]
    pub family: Family,
    #[serde(default = "default_tests")]
    pub tests: Vec<TestKind>,
    #[serde(default = "default_samples")]
    pub samples: u32,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "yes")]
    pub probes: bool,
    #[serde(default)]
    pub filters: FilterProbes,
    /// Test how well each resolver maps this client onto CDN edges.
    #[serde(default = "yes")]
    pub cdn: bool,
    /// Look up live malware hosts through every resolver after the other checks.
    #[serde(default)]
    pub live: bool,
    /// The names the Cached test asks, in rotation. Checked when the run starts; a name that doesn't resolve
    /// is left out and said so. A run made before this existed used the default list.
    #[serde(default = "crate::names::defaults")]
    pub cached_names: Vec<String>,
    /// Extended only: the one resolver given is opened twice, as targets A and B, to check the test against itself.
    #[serde(default)]
    pub aa: bool,
    /// Extended only: the time between slots.
    #[serde(default)]
    pub pace: Pacing,
}

impl RunConfig {
    pub fn with_resolvers(resolvers: Vec<String>) -> Self {
        RunConfig {
            resolvers,
            transports: default_transports(),
            family: Family::default(),
            tests: default_tests(),
            samples: default_samples(),
            mode: Mode::default(),
            probes: true,
            filters: FilterProbes::default(),
            cdn: true,
            live: false,
            cached_names: crate::names::defaults(),
            aa: false,
            pace: Pacing::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Nxdomain,
    Nodata,
    Servfail,
    Refused,
    Rcode,
    Hijack,
    /// A filter's block answer (0.0.0.0, a loopback address, or a "blocked" or "filtered" error code).
    Blocked,
    /// An Uncached answer that came from a cache (its TTL was below the authority's). Left out of the stats.
    FromCache,
    Timeout,
    Unreachable,
    Neterr,
}

impl Outcome {
    /// The user got no answer they could use and the cause sits at the resolver or on the path to it, so the
    /// speed score charges it like a timeout. A filter's block or rewrite is the resolver doing as configured.
    pub(crate) fn costs(self) -> bool {
        matches!(self, Outcome::Servfail | Outcome::Refused | Outcome::Rcode | Outcome::Neterr | Outcome::Unreachable)
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Sample {
    /// Target index.
    pub t: u16,
    pub k: TestKind,
    /// Round.
    pub i: u32,
    /// Round trip in microseconds (0 when there was no answer).
    pub us: u32,
    pub o: Outcome,
    /// Milliseconds since the run started, when the query was sent.
    pub at: u32,
    /// IP TTL the answer arrived with (0 = unknown or not UDP).
    pub h: u8,
    /// DNS TTL of the first answer record, in seconds (none for negative or empty answers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d: Option<u32>,
    /// Excused: this failure hit several resolvers at once, so it is a network blip from here and counts as nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub x: bool,
}

/// A warm-up answer, shown live and never recorded: warm-up queries prime caches and paths and do not count.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct WarmSample {
    /// Target index.
    pub t: u16,
    pub k: TestKind,
    /// Round trip in microseconds.
    pub us: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct TargetInfo {
    pub idx: usize,
    pub resolver_id: String,
    pub provider: String,
    pub variant: String,
    pub transport: Transport,
    pub family: &'static str,
    pub ip: String,
    pub endpoint: String,
    /// How a DoT/DoH address was found (bypassing the system resolver).
    pub bootstrap: Option<String>,
    /// pending | ready | failed | unreachable | dropped
    pub state: String,
    /// Why a target isn't ready.
    pub reason: Option<String>,
    pub setup_ms: Option<f64>,
    /// DoT and DoH: the TLS version and key exchange the handshake settled on.
    pub tls: Option<net::TlsInfo>,
    pub stats: BTreeMap<String, stats::Summary>,
    /// Plain-DNS answers arrived faster than the network path allows, or with a TTL
    /// showing they never crossed a router: a device on this network answered.
    pub intercepted: bool,
    /// Median router hops the plain-DNS answers crossed (from their IP TTL).
    pub hops: Option<u8>,
    /// Share of Cached-test answers the resolver gave from its cache, judged by TTL (none when no answer could be judged).
    pub cache_hits: Option<f64>,
}

impl TargetInfo {
    fn new(r: &Resolver, transport: Transport, v6: bool, ip: IpAddr) -> Self {
        TargetInfo {
            idx: 0,
            resolver_id: r.id.clone(),
            provider: r.provider.clone(),
            variant: r.variant.clone(),
            transport,
            family: if v6 { "v6" } else { "v4" },
            ip: ip.to_string(),
            endpoint: String::new(),
            bootstrap: None,
            state: "pending".into(),
            reason: None,
            setup_ms: None,
            tls: None,
            stats: BTreeMap::new(),
            intercepted: false,
            hops: None,
            cache_hits: None,
        }
    }

    pub(crate) fn fail(&mut self, state: &str, reason: impl Into<String>) {
        self.state = state.into();
        self.reason = Some(reason.into());
    }
}

/// Network round trip to a resolver's address, from TCP handshakes. Physics sets the
/// floor: no genuine answer can arrive faster than this.
#[derive(Clone, Debug, Serialize)]
pub struct PathInfo {
    pub rtt_ms: Option<f64>,
    pub port: u16,
    pub samples: Vec<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Note {
    pub level: &'static str,
    pub text: String,
    pub resolver_id: Option<String>,
}

/// One resolver's CDN lookups, before the edges are timed: what each CDN has handed out so far and, once
/// `finished`, how many hostnames answered from their CDN.
#[derive(Clone, Debug, Serialize, Default)]
pub struct CdnLookup {
    pub answered: u32,
    pub asked: u32,
    pub finished: bool,
    pub cells: BTreeMap<String, CdnCell>,
}

/// One resolver's lookups for one CDN so far.
#[derive(Clone, Debug, Serialize, Default)]
pub struct CdnCell {
    /// Usable edges handed out, first answer first.
    pub ips: Vec<String>,
    /// Hostnames that answered with an edge.
    pub ok: Vec<String>,
    /// Hostnames that haven't answered with one (yet): an error, a block or no answer at all.
    pub missed: Vec<String>,
}

/// How far the CDN edge timing has got: handshakes done of those planned, over `edges` addresses.
#[derive(Clone, Debug, Serialize)]
pub struct CdnTiming {
    pub timed: u32,
    pub total: u32,
    pub edges: u32,
    /// Each edge's best round trip so far.
    pub best: BTreeMap<String, f64>,
    /// Edges that didn't answer the first handshake, so are timed no further.
    pub silent: BTreeSet<String>,
}

/// How far the CDN edge naming has got during intel, for the live view only.
#[derive(Clone, Debug, Serialize)]
pub struct CdnNaming {
    pub done: u32,
    pub total: u32,
    /// The edge named last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunState {
    pub id: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// running | done | cancelled | failed
    pub status: String,
    pub phase: String,
    pub done: u32,
    pub total: u32,
    pub config: RunConfig,
    pub env: Value,
    pub resolvers: Vec<Resolver>,
    pub targets: Vec<TargetInfo>,
    pub samples: Vec<Sample>,
    /// Warm-up answers, for the live view only. Cleared when the run ends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warm: Vec<WarmSample>,
    pub probes: BTreeMap<String, probes::ProbeReport>,
    pub intel: BTreeMap<String, Value>,
    /// The run's live threat test, per resolver: the same live hosts through each. Absent unless the run asked for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub live: BTreeMap<String, deepdive::LiveBlocking>,
    pub notes: Vec<Note>,
    /// The zones the Uncached test rotated through, round by round, once setup has checked them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<String>,
    pub cdn: Option<cdn::CdnReport>,
    /// Resolvers whose CDN lookups are done, while the edges are still to be timed: for the live view only.
    /// Cleared when the CDN report lands.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cdn_lookups: BTreeMap<String, CdnLookup>,
    /// The edge timing after the lookups, for the live view only. Cleared when the CDN report lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdn_timing: Option<CdnTiming>,
    /// The edge naming during intel, for the live view only. Cleared when the run ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdn_naming: Option<CdnNaming>,
    /// How the link to the gateway behaved while measuring (see [`link`]); absent in runs from before the check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Value>,
    pub paths: BTreeMap<String, PathInfo>,
    /// The route to each resolver from the path check, as [`crate::trace::Trace`]s. Absent in older runs and where
    /// tracing isn't available.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Value>,
    /// The most queries per second Recursa sent to each resolver in any one second (all its transports count:
    /// limits are per client address), from the measured phases.
    pub rates: BTreeMap<String, f64>,
    /// When each phase began, in ms since the run started: where a run's time went. Absent in older runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timings: Vec<(String, i64)>,
    /// The Extended test's schedule, bins and result. Absent in other runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extended: Option<crate::extended::ExtendedState>,
    /// Forwarder detection ran before this run, so each local resolver's `forwarder` is what it was then (none means
    /// not a forwarder). False in runs made before detection, whose readers fall back to what is known now.
    #[serde(default)]
    pub forwarders_checked: bool,
    pub seq: u64,
}

pub struct RunHandle {
    pub id: String,
    pub cancel: AtomicBool,
    state: Mutex<RunState>,
    tx: broadcast::Sender<Arc<str>>,
}

impl RunHandle {
    /// The run state. A panic on the run thread must not lock everyone out, so a
    /// poisoned lock is recovered rather than propagated.
    pub fn state(&self) -> MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Mutate state and broadcast the resulting event atomically. Snapshots are taken
    /// under the same lock, so a subscriber sees each change exactly once: either in
    /// the snapshot or as an event with a higher `seq`.
    pub(crate) fn publish(&self, f: impl FnOnce(&mut RunState) -> Value) {
        let mut s = self.state();
        let mut v = f(&mut s);
        s.seq += 1;
        v["seq"] = json!(s.seq);
        let _ = self.tx.send(v.to_string().into());
    }
    /// [`publish`](Self::publish) for an event the caller serialises itself, from the state it just changed and the new
    /// `seq`, which it must carry. Same lock, same `seq` order.
    pub(crate) fn publish_text(&self, f: impl FnOnce(&mut RunState, u64) -> String) {
        let mut s = self.state();
        s.seq += 1;
        let seq = s.seq;
        let text = f(&mut s, seq);
        let _ = self.tx.send(text.into());
    }
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut RunState) -> R) -> R {
        f(&mut self.state())
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    /// Note when a step began, for `timings`.
    pub(crate) fn mark(&self, step: &str) {
        self.with(|s| s.timings.push((step.into(), now_ms() - s.started_at)));
    }
    pub(crate) fn phase(&self, phase: &str, total: u32) {
        self.mark(phase);
        self.publish(|s| {
            s.phase = phase.into();
            s.done = 0;
            s.total = total;
            json!({"type": "phase", "phase": phase, "total": total})
        });
    }
    pub(crate) fn emit_targets(&self) {
        self.publish(|s| json!({"type": "targets", "targets": s.targets}));
    }
    pub(crate) fn note(&self, level: &'static str, text: String, resolver_id: Option<String>) {
        let n = Note { level, text, resolver_id };
        self.publish(|s| {
            s.notes.push(n.clone());
            json!({"type": "note", "note": n})
        });
    }
    pub(crate) fn set_target(&self, idx: usize, f: impl FnOnce(&mut TargetInfo)) {
        self.with(|s| f(&mut s.targets[idx]));
    }
    /// Subscribe and take a consistent snapshot in one step.
    pub fn subscribe(&self) -> (broadcast::Receiver<Arc<str>>, String) {
        let s = self.state();
        let rx = self.tx.subscribe();
        let snap = serde_json::to_string(&Snapshot { kind: "snapshot", run: &s, seq: s.seq }).expect("the run state serialises");
        (rx, snap)
    }
}

/// The event a subscriber starts from, serialised straight from the state.
#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    run: &'a RunState,
    seq: u64,
}

/// On a run that ended on another network than it started on.
pub(crate) const MOVED_NOTE: &str = "The network changed during this run, so its results mix two connections. Run it again.";

/// Stores a finished run, or says why it couldn't.
pub type OnFinish = Box<dyn FnOnce(&RunState) -> Result<(), String> + Send>;

pub struct Deps {
    pub resolvers: Vec<Resolver>,
    pub intel: Arc<Intel>,
    pub rt: tokio::runtime::Handle,
    pub env: Value,
    pub client_v6: bool,
    pub measuring: Arc<AtomicBool>,
    pub run_active: Arc<AtomicBool>,
    pub store: Arc<crate::store::Store>,
    pub on_finish: OnFinish,
    /// Whether the computer is on another network than the one the run started on. Asked once, when the run ends.
    pub moved: Box<dyn Fn() -> bool + Send>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn new_id() -> String {
    format!("{:x}{:04x}", now_ms(), fastrand::u16(..))
}

pub(crate) fn spawn(mut cfg: RunConfig, mut deps: Deps) -> Arc<RunHandle> {
    if cfg.mode == Mode::Extended {
        // Lookups per resolver, a whole number of bins; one transport and one family.
        cfg.samples = cfg.samples.clamp(500, 10000) / 50 * 50;
        cfg.transports.truncate(1);
        if cfg.family == Family::Both {
            cfg.family = Family::V4;
        }
    } else {
        cfg.samples = cfg.samples.clamp(3, 500);
    }
    cfg.tests.sort();
    cfg.tests.dedup();
    // Each transport once, in the order given ([udp, tcp, udp] would measure UDP twice).
    let mut seen = std::collections::HashSet::new();
    cfg.transports.retain(|t| seen.insert(*t));
    let selected: Vec<Resolver> = cfg.resolvers.iter().filter_map(|id| deps.resolvers.iter().find(|r| &r.id == id).cloned()).collect();
    let (tx, _) = broadcast::channel(4096);
    let id = new_id();
    let state = RunState {
        id: id.clone(),
        started_at: now_ms(),
        finished_at: None,
        status: "running".into(),
        phase: "setup".into(),
        done: 0,
        total: 0,
        config: cfg.clone(),
        env: deps.env.clone(),
        resolvers: selected.clone(),
        targets: vec![],
        samples: vec![],
        warm: vec![],
        probes: BTreeMap::new(),
        intel: BTreeMap::new(),
        live: BTreeMap::new(),
        notes: vec![],
        zones: vec![],
        cdn: None,
        cdn_lookups: BTreeMap::new(),
        cdn_timing: None,
        cdn_naming: None,
        link: None,
        paths: BTreeMap::new(),
        routes: BTreeMap::new(),
        rates: BTreeMap::new(),
        timings: vec![],
        extended: None,
        forwarders_checked: true,
        seq: 0,
    };
    let h = Arc::new(RunHandle { id, cancel: AtomicBool::new(false), state: Mutex::new(state), tx });
    let hh = h.clone();
    deps.run_active.store(true, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("recursa-run".into())
        .spawn(move || {
            clock::prioritize_thread();
            let on_finish = std::mem::replace(&mut deps.on_finish, Box::new(|_| Ok(())));
            let (measuring, run_active) = (deps.measuring.clone(), deps.run_active.clone());
            let crashed = catch_unwind(AssertUnwindSafe(|| run(&hh, &cfg, &selected, &deps))).is_err();
            // Always leave the app able to start another run, even after a panic.
            measuring.store(false, Ordering::SeqCst);
            if crashed {
                hh.note("warn", "Recursa hit an internal error and stopped this run early. The results so far are kept.".into(), None);
            }
            // Nothing looks at the network while a run measures, so a move shows only now.
            if catch_unwind(AssertUnwindSafe(|| (deps.moved)())).unwrap_or(false) {
                hh.note("warn", MOVED_NOTE.into(), None);
            }
            let cancelled = hh.cancelled();
            hh.with(|s| {
                s.status = if crashed {
                    "failed"
                } else if cancelled {
                    "cancelled"
                } else {
                    "done"
                }
                .into();
                s.phase = "done".into();
                s.finished_at = Some(now_ms());
                s.timings.push(("done".into(), now_ms() - s.started_at));
                s.warm.clear();
                s.cdn_lookups.clear();
                s.cdn_timing = None;
                s.cdn_naming = None;
            });
            store_run(&hh, on_finish);
            run_active.store(false, Ordering::SeqCst);
            hh.publish(|s| json!({"type": "done", "run": &*s}));
        })
        .expect("spawn run thread");
    h
}

/// Hand the finished run over to be stored, and say so on the run when it couldn't be.
fn store_run(h: &RunHandle, on_finish: OnFinish) {
    let finished = h.with(|s| s.clone());
    let stored = catch_unwind(AssertUnwindSafe(|| on_finish(&finished))).unwrap_or(Err("internal error".into()));
    if let Err(e) = stored {
        h.note("warn", format!("Recursa couldn't save this run ({e}). Export it if you want to keep it."), None);
    }
}

pub(crate) fn query_name(test: TestKind, round: u32) -> String {
    query_name_in(test, round, &crate::names::defaults(), &Fresh::defaults())
}

/// The zone an Uncached query in this round asks under (every target gets the same zone in a round).
fn zone_for(round: u32, zones: &[String]) -> &str {
    zones.get(round as usize % zones.len().max(1)).map(String::as_str).unwrap_or(UNCACHED_ZONES[0])
}

/// The TLD a TLD-test query in this round asks under, likewise.
fn tld_for(round: u32, tlds: &[String]) -> &str {
    tlds.get(round as usize % tlds.len().max(1)).map(String::as_str).unwrap_or(TLD_ZONES[0])
}

/// The name for one query: the Cached test rotates through `cached`, the Uncached and TLD tests through `fresh`.
pub(crate) fn query_name_in(test: TestKind, round: u32, cached: &[String], fresh: &Fresh) -> String {
    match test {
        TestKind::Cached if !cached.is_empty() => cached[round as usize % cached.len()].clone(),
        TestKind::Cached => CACHED_NAMES[round as usize % CACHED_NAMES.len()].to_string(),
        TestKind::Uncached => format!("ub{}.{}", rand_label(12), zone_for(round, &fresh.zones)),
        TestKind::Tld => format!("ub{}.{}", rand_label(14), tld_for(round, &fresh.tlds)),
    }
}

/// A filter's block answer: 0.0.0.0/8 or a loopback address in place of the real one, or an
/// extended error saying the name was blocked, censored or filtered (EDE 15 to 17).
fn blocked(m: &dns::Message) -> bool {
    m.ede().iter().any(|(c, _)| matches!(c, 15..=17))
        || m.ipv4_answers().iter().any(|a| a.octets()[0] == 0 || a.is_loopback())
        || m.ipv6_answers().iter().any(|a| a.is_unspecified() || a.is_loopback())
}

/// A real NXDOMAIN for a name directly under a TLD carries that TLD's own SOA. One without it was made up on the
/// way (a filter that answers random-looking names itself, say), not fetched from the registry.
fn from_registry(m: &dns::Message) -> bool {
    let tld = m.qname.trim_end_matches('.').rsplit('.').next().unwrap_or("");
    !tld.is_empty() && m.authority.iter().any(|r| r.rtype == dns::TYPE_SOA && r.name.trim_end_matches('.').eq_ignore_ascii_case(tld))
}

/// The outcome, the round trip in µs, and the TTL of the first answer record. The reply is parsed after
/// the receive stamp, so none of this is inside the measured interval.
pub(crate) fn classify(test: TestKind, r: &Result<net::Reply, XErr>) -> (Outcome, u32, Option<u32>) {
    let reply = match r {
        Ok(r) => r,
        Err(XErr::Timeout) => return (Outcome::Timeout, 0, None),
        Err(XErr::Refused) => return (Outcome::Unreachable, 0, None),
        Err(_) => return (Outcome::Neterr, 0, None),
    };
    let us = (reply.rtt_ns / 1000).min(u32::MAX as u64) as u32;
    let b = &reply.bytes;
    if b.len() < 12 {
        return (Outcome::Neterr, us, None);
    }
    // Negative answers carry the zone's SOA, whose TTL says nothing about this name, so only answer records count.
    let msg = dns::parse(b).ok();
    let ttl = msg.as_ref().and_then(|m| m.answers.first()).map(|r| r.ttl);
    if msg.as_ref().is_some_and(blocked) {
        return (Outcome::Blocked, us, ttl);
    }
    let rcode = (b[3] & 0x0F) as u16;
    let ancount = u16::from_be_bytes([b[6], b[7]]);
    let o = match (test, rcode) {
        (TestKind::Tld, dns::RCODE_NXDOMAIN) if msg.as_ref().is_some_and(|m| !from_registry(m)) => Outcome::Blocked,
        (TestKind::Tld, dns::RCODE_NXDOMAIN) => Outcome::Ok,
        (TestKind::Tld, dns::RCODE_NOERROR) if ancount > 0 => Outcome::Hijack,
        (_, dns::RCODE_NOERROR) if ancount > 0 => Outcome::Ok,
        (_, dns::RCODE_NOERROR) => Outcome::Nodata,
        (_, dns::RCODE_NXDOMAIN) => Outcome::Nxdomain,
        (_, dns::RCODE_SERVFAIL) => Outcome::Servfail,
        (_, dns::RCODE_REFUSED) => Outcome::Refused,
        _ => Outcome::Rcode,
    };
    (o, us, ttl)
}

/// Endpoints this run already bootstrapped for a resolver.
fn planned_for(plan: &[(TargetInfo, Option<Endpoint>)], resolver_id: &str) -> Vec<Endpoint> {
    plan.iter().filter(|(t, _)| t.resolver_id == resolver_id).filter_map(|(_, e)| e.clone()).collect()
}

pub(crate) fn offers(r: &Resolver, t: Transport) -> bool {
    match t {
        Transport::Udp | Transport::Tcp => r.udp,
        Transport::Dot => r.dot.is_some(),
        Transport::Doh => r.doh.is_some(),
    }
}

pub(crate) fn expand(
    set: Setup,
    cfg: &RunConfig,
    selected: &[Resolver],
    client_v6: bool,
    timeout: Duration,
    h: &RunHandle,
) -> Vec<(TargetInfo, Option<Endpoint>)> {
    let families: &[bool] = match cfg.family {
        Family::V4 => &[false],
        Family::V6 => &[true],
        Family::Both => &[false, true],
    };
    let mut out = Vec::new();
    let mut not_offered: Vec<String> = Vec::new();
    for r in selected {
        let mut transports: Vec<Transport> = cfg.transports.iter().copied().filter(|t| offers(r, *t)).collect();
        if r.udp {
            let missing: Vec<&str> = cfg.transports.iter().filter(|t| !offers(r, **t)).map(|t| t.label()).collect();
            if !missing.is_empty() {
                not_offered.push(format!("{} ({})", r.label(), missing.join(", ")));
            }
        } else if transports.is_empty() {
            let t = if r.doh.is_some() { Transport::Doh } else { Transport::Dot };
            transports.push(t);
            h.note(
                "info",
                format!("{} doesn't answer plain DNS, so it was measured over {} instead.", r.label(), t.label()),
                Some(r.id.clone()),
            );
        }
        for &v6 in families {
            let Some(ip) = r.primary(v6) else {
                if v6 {
                    h.note("info", format!("{} publishes no IPv6 address.", r.label()), Some(r.id.clone()));
                }
                continue;
            };
            for &t in &transports {
                let mut info = TargetInfo::new(r, t, v6, ip);
                let ep = if v6 && !client_v6 {
                    info.fail("failed", "This network has no IPv6 connectivity.");
                    None
                } else if matches!(t, Transport::Udp | Transport::Tcp) {
                    let ep = endpoints::plain(r, t, v6);
                    info.endpoint = ep.as_ref().map(|e| e.addr.to_string()).unwrap_or_default();
                    ep
                } else if set.over(h) {
                    info.fail("failed", "Setup stopped before this endpoint's address was found.");
                    None
                } else {
                    match endpoints::encrypted(r, t, v6, timeout, set.plain) {
                        Some((ep, how)) => {
                            info.ip = ep.addr.ip().to_string();
                            info.endpoint = ep.url.clone().unwrap_or_else(|| format!("{}:853", ep.host.as_deref().unwrap_or_default()));
                            info.bootstrap = Some(how);
                            Some(ep)
                        }
                        None => {
                            info.fail("failed", "Couldn't find an address for this endpoint.");
                            None
                        }
                    }
                };
                out.push((info, ep));
            }
        }
    }
    for (i, (t, _)) in out.iter_mut().enumerate() {
        t.idx = i;
    }
    if !not_offered.is_empty() {
        h.note("info", format!("No endpoint known for these, so they weren't measured over them: {}.", not_offered.join("; ")), None);
    }
    out
}

fn prepare_filter_sets(set: Setup, cfg: &RunConfig, h: &RunHandle) -> probes::FilterSets {
    let mut sets = probes::FilterSets::default();
    if !cfg.probes || set.over(h) {
        return sets;
    }
    if cfg.filters.threats {
        let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        sets.categories.push(("malware".into(), names(probes::MALWARE), "Vendor blocking-test domains".into()));
        sets.categories.push(("phishing".into(), names(probes::PHISHING), "Vendor blocking-test domains".into()));
    }
    if cfg.filters.ads {
        sets.categories.push(("ads".into(), probes::ADS.iter().map(|s| s.to_string()).collect(), "Common ad and tracker hosts".into()));
    }
    if cfg.filters.adult {
        sets.categories.push((
            "adult".into(),
            probes::ADULT.iter().map(|s| s.to_string()).collect(),
            "Vendor blocking-test domains".into(),
        ));
    }
    // The test zones and names belong to others and can change: check them once through an unfiltered resolver.
    let timeout = Duration::from_millis(QUERY_TIMEOUT_MS);
    let Some(mut base) = crate::deepdive::unfiltered_baseline(timeout) else {
        h.note("warn", "Couldn't reach an unfiltered resolver (8.8.8.8 or 1.1.1.1 over DoT) to check the third-party test names, so the capability results assume they still behave as designed.".to_string(), None);
        return sets;
    };
    // Each check can wait out a timeout, so a cancelled or over-budget run stops asking; unchecked names are kept.
    if !set.over(h) {
        sets.zones = probes::check_zones(base.as_mut(), timeout);
    }
    let mut gone = Vec::new();
    sets.categories.retain_mut(|(cat, names, _)| {
        let dead = probes::dead_names(base.as_mut(), names, timeout, &|| set.over(h));
        names.retain(|n| !dead.contains(n));
        gone.extend(dead);
        if names.is_empty() {
            sets.untested.push((cat.clone(), "its test names no longer resolve through an unfiltered resolver".into()));
        }
        !names.is_empty()
    });
    if !gone.is_empty() {
        h.note(
            "info",
            format!("These test names no longer resolve through an unfiltered resolver, so they were left out: {}.", gone.join(", ")),
            None,
        );
    }
    sets
}

/// Open every planned target's transport in parallel (handshakes are timed separately).
pub(crate) fn open_targets(
    set: Setup,
    h: &RunHandle,
    plan: &[(TargetInfo, Option<Endpoint>)],
    timeout: Duration,
) -> Vec<Option<Box<dyn Exchanger>>> {
    let opened: Vec<Option<Result<Box<dyn Exchanger>, XErr>>> = std::thread::scope(|sc| {
        let handles: Vec<_> = plan
            .iter()
            .map(|(info, ep)| {
                sc.spawn(move || ep.as_ref().filter(|_| info.state == "pending" && !set.over(h)).map(|ep| net::open(ep, timeout)))
            })
            .collect();
        handles.into_iter().map(|hd| hd.join().ok().flatten()).collect()
    });
    opened
        .into_iter()
        .enumerate()
        .map(|(i, res)| match res {
            // Not opened because setup stopped: a planned, still pending target.
            None => {
                if plan[i].1.is_some() && plan[i].0.state == "pending" {
                    h.set_target(i, |t| t.fail("failed", "Setup stopped before this target was opened."));
                }
                None
            }
            Some(Ok(x)) => {
                let setup = x.setup_ns().map(|n| n as f64 / 1e6);
                let tls = x.tls();
                h.set_target(i, |t| {
                    t.state = "ready".into();
                    t.setup_ms = setup;
                    t.tls = tls;
                });
                Some(x)
            }
            Some(Err(e)) => {
                h.set_target(i, |t| t.fail("failed", format!("Couldn't connect: {e}")));
                None
            }
        })
        .collect()
}

/// Whether `x` answers `name` with at least one address.
fn resolves(x: &mut dyn Exchanger, name: &str, timeout: Duration) -> bool {
    dns::ask(x, &QuerySpec::new(name, dns::TYPE_A), timeout).is_ok_and(|a| !a.msg.ipv4_answers().is_empty())
}

/// The names the Cached test will ask. The default list is known to resolve. A list you changed is checked
/// first, because a name that doesn't resolve (a typo, a private zone) would fail every query for every
/// resolver and pull every success rate under the ranking threshold: such names are left out, and said so.
fn effective_cached_names(h: &RunHandle, set: Setup, cfg: &RunConfig, selected: &[Resolver], timeout: Duration) -> Vec<String> {
    let names = cfg.cached_names.clone();
    if !cfg.tests.contains(&TestKind::Cached) || names == crate::names::defaults() {
        return names;
    }
    // Two of the chosen resolvers are asked; a name counts if either one answers it with an address.
    let mut asks: Vec<Box<dyn Exchanger>> =
        selected.iter().take_while(|_| !set.over(h)).filter_map(|r| set.open(r, timeout)).take(2).collect();
    // A resolver that can't answer a name known to resolve says nothing about yours: don't blame the names for it.
    let control = crate::names::defaults().remove(0);
    asks.retain_mut(|x| resolves(x.as_mut(), &control, timeout));
    if asks.is_empty() {
        return names;
    }
    let (keep, left_out): (Vec<String>, Vec<String>) =
        names.into_iter().partition(|n| set.over(h) || asks.iter_mut().any(|x| resolves(x.as_mut(), n, timeout)));
    if left_out.is_empty() {
        return keep;
    }
    let (list_text, kept_text) = (left_out.join(", "), keep.len());
    if keep.is_empty() {
        h.note(
            "warn",
            format!("None of the names in your Cached list resolved ({list_text}), so the Cached test used the default names."),
            None,
        );
        let defaults = crate::names::defaults();
        h.with(|s| s.config.cached_names = defaults.clone());
        return defaults;
    }
    h.note(
        "warn",
        format!("These names didn't resolve, so the Cached test left them out: {list_text}. It used the other {kept_text}."),
        None,
    );
    h.with(|s| s.config.cached_names = keep.clone());
    keep
}

/// One query through `x`, parsed.
fn ask(x: &mut dyn Exchanger, name: &str, qtype: u16, rd: bool, timeout: Duration) -> Option<dns::Message> {
    dns::ask_msg(x, &QuerySpec { rd, ..QuerySpec::new(name, qtype) }, timeout).ok()
}

/// The setup checks before the measured phases: when they stop, and whether they may use plain DNS. A run on
/// encrypted transports only sends none, so a resolver without a DoT or DoH endpoint is simply not asked.
#[derive(Clone, Copy)]
pub(crate) struct Setup {
    until: Instant,
    pub(crate) plain: bool,
}

/// The longest the setup checks may take in all; what is unfinished then is taken as it stands.
const SETUP_BUDGET: Duration = Duration::from_secs(40);

impl Setup {
    pub(crate) fn new(cfg: &RunConfig) -> Self {
        Setup { until: Instant::now() + SETUP_BUDGET, plain: cfg.transports.iter().any(|t| matches!(t, Transport::Udp | Transport::Tcp)) }
    }

    pub(crate) fn over(&self, h: &RunHandle) -> bool {
        h.cancelled() || Instant::now() >= self.until
    }

    fn open(&self, r: &Resolver, timeout: Duration) -> Option<Box<dyn Exchanger>> {
        open_for_run(r, &[], timeout, false, self.plain).map(|(x, _)| x)
    }
}

/// The connection a run's own checks use: the best one, or an encrypted one when the run sends no plain DNS.
fn open_for_run(
    r: &Resolver,
    planned: &[Endpoint],
    timeout: Duration,
    avoid_udp: bool,
    plain: bool,
) -> Option<(Box<dyn Exchanger>, &'static str)> {
    if plain { endpoints::open_best(r, planned, timeout, avoid_udp) } else { endpoints::open_encrypted(r, planned, timeout, false) }
}

/// Up to two of the chosen resolvers, each shown to answer a name known to resolve. Checked on first use and
/// kept for the run; an `Exchanger` is `&mut`, so each user opens its own connection to them.
fn helpers<'c, 's>(
    verified: &'c OnceLock<Vec<&'s Resolver>>,
    h: &RunHandle,
    set: Setup,
    selected: &'s [Resolver],
    timeout: Duration,
) -> &'c [&'s Resolver] {
    verified.get_or_init(|| {
        let control = crate::names::defaults().remove(0);
        selected
            .iter()
            .take_while(|_| !set.over(h))
            .filter(|r| set.open(r, timeout).is_some_and(|mut x| resolves(x.as_mut(), &control, timeout)))
            .take(2)
            .collect()
    })
}

/// The zones the Uncached test will use. Each must still be unsigned (in a signed zone a resolver may answer random
/// names from NSEC records it already holds, RFC 8198) and still answer any label (a wildcard). A zone that changed is
/// left out, and said so. If none passes, or no resolver could be asked, the built-in list is used.
fn effective_uncached_zones<'s>(
    h: &RunHandle,
    set: Setup,
    cfg: &RunConfig,
    selected: &'s [Resolver],
    verified: &OnceLock<Vec<&'s Resolver>>,
    timeout: Duration,
) -> Vec<String> {
    let zones: Vec<String> = UNCACHED_ZONES.iter().map(|z| z.to_string()).collect();
    if !cfg.tests.contains(&TestKind::Uncached) {
        return zones;
    }
    let mut asks: Vec<Box<dyn Exchanger>> =
        helpers(verified, h, set, selected, timeout).iter().filter_map(|r| set.open(r, timeout)).collect();
    if asks.is_empty() {
        return zones;
    }
    let (mut keep, mut changed) = (Vec::new(), Vec::new());
    for z in zones.iter() {
        if set.over(h) {
            return zones;
        }
        let signed = asks.iter_mut().any(|x| {
            ask(x.as_mut(), z, dns::TYPE_DNSKEY, true, timeout).is_some_and(|m| m.answers.iter().any(|r| r.rtype == dns::TYPE_DNSKEY))
        });
        let wildcard = asks.iter_mut().any(|x| {
            ask(x.as_mut(), &format!("ub{}.{z}", rand_label(12)), dns::TYPE_A, true, timeout)
                .is_some_and(|m| m.rcode == dns::RCODE_NOERROR && !m.answers.is_empty())
        });
        match (signed, wildcard) {
            (false, true) => keep.push(z.clone()),
            (true, _) => changed.push(format!("{z} (now signed with DNSSEC)")),
            (false, false) => changed.push(format!("{z} (no longer answers every name)")),
        }
    }
    if changed.is_empty() {
        return keep;
    }
    if keep.is_empty() {
        h.note(
            "warn",
            format!("None of the Uncached test's zones passed the setup check ({}), so it used them anyway. Its results may include cached answers.", changed.join("; ")),
            None,
        );
        return zones;
    }
    h.note("warn", format!("The Uncached test left out {}, and used {}.", list(&changed), list(&keep)), None);
    keep
}

/// How a TLD proved that a random name under it doesn't exist.
#[derive(Debug, PartialEq)]
enum Denial {
    /// Hashed, opt-out NSEC3: no resolver may answer another name from it (RFC 8198).
    OptOut,
    /// Plain NSEC, or NSEC3 without opt-out: a resolver may answer later names from proofs it holds. With
    /// plain NSEC every `ub…` name sorts into the same gap, so after the first query none would be a miss.
    Reusable,
}

fn denial(m: &dns::Message, tld: &str) -> Option<Denial> {
    if m.rcode != dns::RCODE_NXDOMAIN {
        return None;
    }
    let under = |r: &&dns::Record| r.name.trim_end_matches('.').to_ascii_lowercase().ends_with(&format!(".{tld}"));
    let proofs: Vec<&dns::Record> =
        m.authority.iter().filter(|r| matches!(r.rtype, dns::TYPE_NSEC | dns::TYPE_NSEC3)).filter(under).collect();
    if proofs.is_empty() {
        return None;
    }
    let opt_out =
        |r: &&dns::Record| r.rtype == dns::TYPE_NSEC3 && matches!(&r.data, dns::RData::Other(d) if d.get(1).is_some_and(|f| f & 1 == 1));
    Some(if proofs.iter().all(opt_out) { Denial::OptOut } else { Denial::Reusable })
}

/// The TLDs the TLD test will use: each must still deny random names with opt-out NSEC3. One whose proof can't be
/// seen (the resolvers asked don't pass DNSSEC records on) is kept; one that changed is left out, and said so.
fn effective_tlds<'s>(
    h: &RunHandle,
    set: Setup,
    cfg: &RunConfig,
    selected: &'s [Resolver],
    verified: &OnceLock<Vec<&'s Resolver>>,
    timeout: Duration,
) -> Vec<String> {
    let tlds = Fresh::defaults().tlds;
    if !cfg.tests.contains(&TestKind::Tld) {
        return tlds;
    }
    let mut asks: Vec<Box<dyn Exchanger>> =
        helpers(verified, h, set, selected, timeout).iter().filter_map(|r| set.open(r, timeout)).collect();
    if asks.is_empty() {
        return tlds;
    }
    let (mut keep, mut changed) = (Vec::new(), Vec::new());
    for t in tlds.iter() {
        if set.over(h) {
            return tlds;
        }
        let spec = QuerySpec::new(format!("ub{}.{t}", rand_label(14)), dns::TYPE_A).with_edns(|e| e.dnssec_ok = true);
        let Ok(q) = dns::encode_query(dns::new_id(), &spec) else { continue };
        let seen = asks.iter_mut().find_map(|x| denial(&dns::ask_wire(x.as_mut(), &q, timeout).ok()?.msg, t));
        match seen {
            Some(Denial::Reusable) => changed.push(format!(".{t} (its proofs that a name doesn't exist can now answer other names)")),
            _ => keep.push(t.clone()),
        }
    }
    if changed.is_empty() {
        return keep;
    }
    if keep.is_empty() {
        h.note(
            "warn",
            format!("None of the TLD test's TLDs passed the setup check ({}), so it used them anyway. Its results may include answers made from cache.", changed.join("; ")),
            None,
        );
        return tlds;
    }
    let dotted: Vec<String> = keep.iter().map(|t| format!(".{t}")).collect();
    h.note("warn", format!("The TLD test left out {}, and used {}.", list(&changed), list(&dotted)), None);
    keep
}

/// Each Cached-test name's TTL at its own name server, so an answer can be judged: at the full TTL the resolver just
/// fetched it (a miss), below it the answer came from its cache. Asked with recursion off, and only replies marked
/// authoritative count, so a device on this network that answers DNS itself can't supply one. Names whose
/// authority can't be found are left out of the judgement. The name servers are asked over plain DNS, so a run on
/// encrypted transports only skips this.
fn authority_ttls<'s>(
    h: &RunHandle,
    set: Setup,
    cfg: &RunConfig,
    cached: &[String],
    selected: &'s [Resolver],
    verified: &OnceLock<Vec<&'s Resolver>>,
    timeout: Duration,
) -> BTreeMap<String, u32> {
    if !set.plain || !cfg.tests.contains(&TestKind::Cached) || selected.is_empty() {
        return BTreeMap::new();
    }
    let chunks: Vec<&[String]> = cached.chunks(cached.len().div_ceil(8).max(1)).collect();
    std::thread::scope(|sc| {
        let workers: Vec<_> = chunks
            .into_iter()
            .map(|names| {
                sc.spawn(move || {
                    let Some(mut x) = helpers(verified, h, set, selected, timeout).iter().find_map(|r| set.open(r, timeout)) else {
                        return Vec::new();
                    };
                    names
                        .iter()
                        .take_while(|_| !set.over(h))
                        .filter_map(|n| authority_ttl(x.as_mut(), n, timeout).map(|t| (n.clone(), t)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().filter_map(|w| w.join().ok()).flatten().collect()
    })
}

fn authority_ttl(x: &mut dyn Exchanger, name: &str, timeout: Duration) -> Option<u32> {
    // The zone: the nearest ancestor (or the name itself) with NS records of its own.
    let labels: Vec<&str> = name.trim_end_matches('.').split('.').collect();
    let servers = (0..labels.len().saturating_sub(1)).find_map(|i| {
        let zone = labels[i..].join(".");
        let m = ask(x, &zone, dns::TYPE_NS, true, timeout)?;
        let ns: Vec<String> = m
            .answers
            .iter()
            .filter(|r| r.rtype == dns::TYPE_NS && r.name.trim_end_matches('.').eq_ignore_ascii_case(&zone))
            .filter_map(|r| if let dns::RData::Name(n) = &r.data { Some(n.clone()) } else { None })
            .collect();
        (!ns.is_empty()).then_some(ns)
    })?;
    for ns in servers.iter().take(2) {
        let Some(ip) = dns::routable_a(x, ns, timeout) else { continue };
        let Ok(mut auth) = UdpX::connect(SocketAddr::new(IpAddr::V4(ip), 53)) else { continue };
        let Some(m) = ask(&mut auth, name, dns::TYPE_A, false, timeout) else { continue };
        if !m.aa() {
            continue;
        }
        let first = m.answers.first().filter(|r| r.name.trim_end_matches('.').eq_ignore_ascii_case(name.trim_end_matches('.')));
        if let Some(r) = first {
            return Some(r.ttl);
        }
    }
    None
}

/// A fresh Uncached answer carries the authority's full TTL, because its name is new. One more than 2 s below the
/// highest TTL the same target gave in the same zone came from a cache, so it isn't a cache miss: it is marked and
/// left out of the stats. A resolver that rewrites TTLs (a floor or a cap) gives the same TTL every time, so nothing
/// of its is marked.
fn flag_cached_answers(h: &RunHandle, zones: &[String]) {
    let (changed, flagged) = h.with(|s| mark_cached_answers(&mut s.samples, zones));
    if changed.is_empty() {
        return;
    }
    h.publish(|_| json!({"type": "outcomes", "samples": changed}));
    for (t, answered, cached) in flagged {
        let Some(tg) = h.with(|s| s.targets.get(t as usize).cloned()) else { continue };
        h.note(
            "warn",
            format!(
                "{} {} over {} gave {cached} of its {answered} Uncached answers from a cache (their TTL was below the zone's). They aren't cache misses, so its Uncached numbers leave them out.",
                tg.provider,
                tg.variant,
                tg.transport.label()
            ),
            Some(tg.resolver_id.clone()),
        );
    }
}

/// The marking for [`flag_cached_answers`]: the changed samples, and per target (answered, from cache) where any were.
fn mark_cached_answers(samples: &mut [Sample], zones: &[String]) -> (Vec<Value>, Vec<(u16, usize, usize)>) {
    let answered = |x: &Sample| x.k == TestKind::Uncached && x.o == Outcome::Ok;
    let mut top: BTreeMap<(u16, &str), u32> = BTreeMap::new();
    for x in samples.iter().filter(|x| answered(x)) {
        if let Some(d) = x.d {
            let e = top.entry((x.t, zone_for(x.i, zones))).or_default();
            *e = (*e).max(d);
        }
    }
    let (mut changed, mut per) = (Vec::new(), BTreeMap::<u16, (usize, usize)>::new());
    for x in samples.iter_mut().filter(|x| answered(x)) {
        let e = per.entry(x.t).or_default();
        e.0 += 1;
        if let (Some(d), Some(t)) = (x.d, top.get(&(x.t, zone_for(x.i, zones))))
            && d.saturating_add(2) < *t
        {
            x.o = Outcome::FromCache;
            e.1 += 1;
            changed.push(json!({"t": x.t, "k": x.k, "i": x.i, "o": x.o}));
        }
    }
    (changed, per.into_iter().filter(|(_, (_, c))| *c > 0).map(|(t, (n, c))| (t, n, c)).collect())
}

/// How often each target answered the Cached test from its cache, judged by TTL against the authority's.
/// A TTL above the authority's means the resolver raises short TTLs, so that answer can't be judged.
fn cache_hit_rates(h: &RunHandle, cached: &[String], auth: &BTreeMap<String, u32>, custom: bool) {
    if auth.is_empty() {
        return;
    }
    let rates: Vec<(usize, f64)> = h.with(|s| {
        let mut per: BTreeMap<u16, (u32, u32)> = BTreeMap::new(); // judged, hits
        for x in s.samples.iter().filter(|x| x.k == TestKind::Cached && x.o == Outcome::Ok) {
            let name = query_name_in(TestKind::Cached, x.i, cached, &Fresh::default());
            let (Some(d), Some(&a)) = (x.d, auth.get(&name)) else { continue };
            if a < 10 || d > a {
                continue;
            }
            let e = per.entry(x.t).or_default();
            e.0 += 1;
            if d + 1 < a {
                e.1 += 1;
            }
        }
        let rates: Vec<(usize, f64)> =
            per.into_iter().filter(|(_, (n, _))| *n >= 10).map(|(t, (n, hits))| (t as usize, hits as f64 / n as f64)).collect();
        for &(t, r) in &rates {
            if let Some(tg) = s.targets.get_mut(t) {
                tg.cache_hits = Some(r);
            }
        }
        rates
    });
    let low: Vec<String> = h.with(|s| {
        let mut seen = BTreeSet::new();
        rates
            .iter()
            .filter(|(_, r)| *r < 0.7)
            .filter_map(|&(t, r)| s.targets.get(t).map(|tg| (tg.provider.clone(), r)))
            .filter(|(p, _)| seen.insert(p.clone()))
            .map(|(p, r)| format!("{p} ({:.0}%)", r * 100.0))
            .collect()
    });
    if low.is_empty() {
        return;
    }
    let why = "Large services run many separate caches behind one address, and a query reaches one of them";
    if custom {
        h.note(
            "warn",
            format!("Many Cached-test answers were fresh lookups, not cache hits, for {}. {why}, so names that aren't popular often miss. Those numbers are closer to Uncached than Cached.", list(&low)),
            None,
        );
    } else {
        h.note("info", format!("Share of Cached-test answers given from cache: {}. {why}.", list(&low)), None);
    }
}

/// A filter's block answer counts as an error, so a resolver that blocks some of the Cached test's names (a Pi-hole
/// with your own list of names, say) can fall under the ranking threshold for a reason that has nothing to do with
/// speed. One note per resolver: which names, and whether it cost the resolver its place in the ranking.
fn blocked_notes(s: &RunState, cached: &[String]) -> Vec<(String, String)> {
    #[derive(Default)]
    struct Seen {
        provider: String,
        names: BTreeSet<String>,
        random: u32,
        tests: BTreeSet<&'static str>,
        unranked: bool,
    }
    let mut per: BTreeMap<&str, Seen> = BTreeMap::new();
    for x in s.samples.iter().filter(|x| x.o == Outcome::Blocked) {
        let Some(tg) = s.targets.get(x.t as usize) else { continue };
        let e = per.entry(&tg.resolver_id).or_insert_with(|| Seen { provider: tg.provider.clone(), ..Default::default() });
        match x.k {
            TestKind::Cached => {
                e.names.insert(query_name_in(TestKind::Cached, x.i, cached, &Fresh::default()));
            }
            k => {
                e.random += 1;
                e.tests.insert(if k == TestKind::Tld { "TLD" } else { "Uncached" });
            }
        }
    }
    for tg in &s.targets {
        if let Some(e) = per.get_mut(tg.resolver_id.as_str()) {
            e.unranked |= success(tg) < RELIABLE;
        }
    }
    let threshold = format!("It answered under {:.0}% of queries, so it isn't ranked.", RELIABLE * 100.0);
    per.into_iter()
        .map(|(id, e)| {
            let mut parts = Vec::new();
            if !e.names.is_empty() {
                let n = e.names.len();
                let mut shown: Vec<String> = e.names.iter().take(5).cloned().collect();
                if n > 5 {
                    shown.push(format!("{} more", n - 5));
                }
                let (them, it) = if n == 1 { ("it", "name") } else { ("them", "names") };
                parts.push(format!(
                    "{} blocked {n} of the Cached test's {it} ({}), and a blocked answer counts as an error. To compare it on speed alone, take {them} out of the Cached list.",
                    e.provider,
                    list(&shown)
                ));
            }
            if e.random > 0 {
                let tests: Vec<String> = e.tests.iter().map(|t| t.to_string()).collect();
                parts.push(format!(
                    "{} blocked {} of the random names the {} test asks, which count as errors: its filter may treat names that look random as a threat.",
                    e.provider,
                    e.random,
                    tests.join(" and ")
                ));
            }
            if e.unranked {
                parts.push(threshold.clone());
            }
            (id.to_string(), parts.join(" "))
        })
        .collect()
}

/// The most queries per second sent to each resolver in any one-second window, from the samples.
fn peak_rates(s: &RunState) -> BTreeMap<String, f64> {
    let mut times: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for x in &s.samples {
        if let Some(t) = s.targets.get(x.t as usize) {
            times.entry(t.resolver_id.as_str()).or_default().push(x.at);
        }
    }
    times
        .into_iter()
        .map(|(id, mut at)| {
            at.sort_unstable();
            let (mut lo, mut peak) = (0, 0);
            for hi in 0..at.len() {
                while at[hi] - at[lo] >= 1000 {
                    lo += 1;
                }
                peak = peak.max(hi - lo + 1);
            }
            (id.to_string(), peak as f64)
        })
        .collect()
}

/// A run of answers that then stops: `(target, test, answered before, then not answered, how)`.
pub struct Stall {
    pub target: usize,
    pub test: TestKind,
    pub answered: usize,
    pub stopped: usize,
    pub how: &'static str,
}

/// Where a resolver answered normally and then went silent, or began refusing: at least five unanswered
/// queries in a row at the end, after at least five answered with almost none lost. That is what a rate
/// limit looks like from here, though so is a network that dropped; the note says which it can't tell.
pub(crate) fn stalls(s: &RunState) -> Vec<Stall> {
    let mut seq: BTreeMap<(u16, TestKind), Vec<(u32, Outcome)>> = BTreeMap::new();
    for x in s.samples.iter().filter(|x| !x.x) {
        seq.entry((x.t, x.k)).or_default().push((x.i, x.o));
    }
    let mut out = Vec::new();
    for ((t, test), mut v) in seq {
        v.sort_by_key(|(i, _)| *i);
        let bad = |o: Outcome| o.costs() || o == Outcome::Timeout;
        let tail = v.iter().rev().take_while(|(_, o)| bad(*o)).count();
        if tail < 5 || v.len() - tail < 5 {
            continue;
        }
        let head = &v[..v.len() - tail];
        let lost = head.iter().filter(|(_, o)| bad(*o)).count();
        if lost * 10 > head.len() {
            continue;
        }
        let how = match v[v.len() - 1].1 {
            Outcome::Refused => "began refusing queries",
            Outcome::Servfail => "began returning SERVFAIL",
            Outcome::Rcode => "began returning errors",
            _ => "stopped answering",
        };
        out.push(Stall { target: t as usize, test, answered: head.len() - lost, stopped: tail, how });
    }
    out
}

/// How many distinct resolvers must fail in one bucket for it to be a blip, with `n` resolvers measuring in the test:
/// [`BLIP_RESOLVERS`], or [`BLIP_SHARE`] of them when that is more, so coincident failures among many resolvers are not.
fn blip_need(n: usize) -> usize {
    BLIP_RESOLVERS.max((BLIP_SHARE * n as f64).ceil() as usize)
}

/// Excuses failures that hit [`blip_need`] or more distinct resolvers inside one [`BLIP_WINDOW_MS`] bucket (stamped at
/// send): that is the network from here, not any resolver. Sets the flag either way, so running it again only adds excusals.
fn excuse_blips(s: &mut RunState) {
    let failed = |x: &Sample| x.o == Outcome::Timeout || x.o.costs();
    let mut measuring: BTreeMap<TestKind, BTreeSet<&str>> = BTreeMap::new();
    let mut buckets: BTreeMap<(TestKind, u32), BTreeSet<&str>> = BTreeMap::new();
    for x in &s.samples {
        if let Some(t) = s.targets.get(x.t as usize) {
            measuring.entry(x.k).or_default().insert(t.resolver_id.as_str());
            if failed(x) {
                buckets.entry((x.k, x.at / BLIP_WINDOW_MS)).or_default().insert(t.resolver_id.as_str());
            }
        }
    }
    let hit: BTreeSet<(TestKind, u32)> =
        buckets.into_iter().filter(|((k, _), r)| r.len() >= blip_need(measuring[k].len())).map(|(b, _)| b).collect();
    for x in s.samples.iter_mut().filter(|x| failed(x)) {
        x.x = hit.contains(&(x.k, x.at / BLIP_WINDOW_MS));
    }
}

/// Marks each stalled target's summary for `test` as limited, so scoring leaves it out.
fn mark_limited(s: &mut RunState, test: TestKind) {
    for st in stalls(s).into_iter().filter(|st| st.test == test) {
        if let Some(sum) = s.targets.get_mut(st.target).and_then(|t| t.stats.get_mut(test.key())) {
            sum.limited = true;
        }
    }
}

/// What the published limits make of the load Recursa sent, as notes. A resolver with a published rate gets a
/// warning only when the run came within half of it; a stall is said plainly, with the limit set beside what was sent.
fn load_notes(s: &RunState, selected: &[Resolver]) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for r in selected {
        let (Some(l), Some(peak)) = (&r.limits, s.rates.get(&r.id)) else { continue };
        if let Some(qps) = l.qps.filter(|q| *peak >= q * 0.5) {
            out.push((
                format!("This run sent {} up to {peak:.0} queries per second, within reach of the {qps:.0} it publishes{}. Wait before running again.", r.label(), l.per.as_ref().map(|p| format!(" for {p}")).unwrap_or_default()),
                Some(r.id.clone()),
            ));
        }
    }
    for st in stalls(s) {
        let Some(t) = s.targets.get(st.target) else { continue };
        let r = selected.iter().find(|r| r.id == t.resolver_id);
        let peak = s.rates.get(&t.resolver_id).copied();
        let context = match (r.and_then(|r| r.limits.as_ref()), peak) {
            (Some(l), Some(p)) if l.qps.is_some() => {
                format!(
                    " {} publishes {:.0} queries per second and this run sent at most {p:.0}, so the network is the likelier cause.",
                    t.provider,
                    l.qps.unwrap_or(0.0)
                )
            }
            (Some(l), _) => format!(" {}", l.text),
            (None, _) => " It publishes no limit to compare with.".to_string(),
        };
        let left_out = if st.test == TestKind::Tld { " Its TLD result is left out of its score." } else { "" };
        out.push((
            format!(
                "{} {} over {} after {} answered {} queries, and then {} the next {}. That can be a rate limit on this address, or the network.{context}{left_out}",
                t.provider, t.variant, t.transport.label(), st.answered, st.test.key(), st.how, st.stopped
            ),
            Some(t.resolver_id.clone()),
        ));
    }
    let excused: Vec<&Sample> = s.samples.iter().filter(|x| x.x).collect();
    if !excused.is_empty() {
        let mut buckets: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
        for x in &excused {
            if let Some(t) = s.targets.get(x.t as usize) {
                buckets.entry(x.at / BLIP_WINDOW_MS).or_default().insert(t.resolver_id.as_str());
            }
        }
        let m = buckets.values().map(|r| r.len()).max().unwrap_or(0);
        out.push((
            format!(
                "{} failed queries that hit {m} resolvers within the same {} seconds were excused as a network blip from here and count as nothing.",
                excused.len(),
                BLIP_WINDOW_MS / 1000
            ),
            None,
        ));
    }
    out
}

fn report_load(h: &RunHandle, selected: &[Resolver]) {
    let notes = h.with(|s| {
        s.rates = peak_rates(s);
        excuse_blips(s);
        load_notes(s, selected)
    });
    for (text, id) in notes {
        h.note("warn", text, id);
    }
}

/// The spacing between sends in the measured phases, which warm-up keeps too so it cannot trip a rate limit first.
fn send_gap(mode: Mode) -> Duration {
    match mode {
        Mode::Accurate => ACCURATE_GAP,
        Mode::Quick | Mode::Extended => Duration::from_millis(1),
    }
}

/// Prime caches along the path and in the resolver; set aside targets that never answer. Sends are paced as in the
/// measured phases: one shared pacer at `gap`, and the TLD names also spaced per resolver.
fn warm_up(
    set: Setup,
    h: &RunHandle,
    xs: &mut [Option<Box<dyn Exchanger>>],
    timeout: Duration,
    cached: &[String],
    fresh: &Fresh,
    gap: Duration,
) {
    let ready: Vec<usize> = (0..xs.len()).filter(|i| xs[*i].is_some()).collect();
    let planned = (cached.len() + fresh.zones.len() + fresh.tlds.len()) as u32;
    h.phase("warmup", planned * ready.len() as u32);
    let mut slots: Vec<(usize, Box<dyn Exchanger>)> = ready.iter().map(|&i| (i, xs[i].take().unwrap())).collect();
    let pacer = Pacer::new(gap);
    let pacer = &pacer;
    let resolver_ids: Vec<String> = h.with(|s| s.targets.iter().map(|t| t.resolver_id.clone()).collect());
    let mut by_resolver: BTreeMap<&str, Pacer> = BTreeMap::new();
    for &i in &ready {
        by_resolver.entry(resolver_ids[i].as_str()).or_insert_with(|| Pacer::new(TLD_RESOLVER_GAP));
    }
    let by_resolver = &by_resolver;
    let resolver_ids = &resolver_ids;
    // Target, answers, last error if none answered, cut off, and the answers' TTLs.
    type Warmed = (usize, u32, Option<XErr>, bool, Vec<u8>);
    let results: Vec<Warmed> = std::thread::scope(|sc| {
        let workers: Vec<_> = slots
            .iter_mut()
            .map(|(i, x)| {
                let i = *i;
                sc.spawn(move || {
                    let names = cached
                        .iter()
                        .map(|n| (TestKind::Cached, n.clone()))
                        .chain(fresh.zones.iter().map(|z| (TestKind::Uncached, format!("ub{}.{z}", rand_label(12)))))
                        .chain(fresh.tlds.iter().map(|t| (TestKind::Tld, format!("ub{}.{t}", rand_label(14)))));
                    let (mut answered, mut failures, mut last_err, mut consumed, mut stopped) = (0u32, 0u32, None, 0u32, false);
                    let mut ttls = Vec::new();
                    for (k, n) in names {
                        if set.over(h) {
                            stopped = true;
                            break;
                        }
                        consumed += 1;
                        let Ok(q) = dns::encode_query(dns::new_id(), &QuerySpec::new(n, dns::TYPE_A)) else {
                            h.publish(|s| {
                                s.done += 1;
                                json!({"type": "warm", "samples": [], "done": s.done, "total": s.total})
                            });
                            continue;
                        };
                        if k == TestKind::Tld {
                            by_resolver[resolver_ids[i].as_str()].wait();
                        }
                        pacer.wait();
                        let r = dns::ask_wire(x.as_mut(), &q, timeout);
                        let sample =
                            r.as_ref().ok().map(|a| WarmSample { t: i as u16, k, us: (a.reply.rtt_ns / 1000).min(u32::MAX as u64) as u32 });
                        h.publish(|s| {
                            s.warm.extend(sample);
                            s.done += 1;
                            json!({"type": "warm", "samples": sample.as_slice(), "done": s.done, "total": s.total})
                        });
                        match r {
                            Ok(a) => {
                                answered += 1;
                                ttls.extend(a.reply.ttl);
                            }
                            Err(e) => {
                                failures += 1;
                                last_err = Some(e);
                            }
                        }
                        if answered == 0 && failures >= 3 {
                            break;
                        }
                    }
                    // The queries skipped after an early stop still count, so the bar completes.
                    if consumed < planned {
                        h.publish(|s| {
                            s.done += planned - consumed;
                            json!({"type": "warm", "samples": [], "done": s.done, "total": s.total})
                        });
                    }
                    (i, answered, last_err.filter(|_| answered == 0), stopped, ttls)
                })
            })
            .collect();
        workers.into_iter().filter_map(|w| w.join().ok()).collect()
    });
    for (i, x) in slots {
        xs[i] = Some(x);
    }
    // Judged before the measured phases, so the live ranking leaves out answers from a device on this network.
    h.with(|s| {
        let mut ttls = vec![Vec::new(); s.targets.len()];
        for r in &results {
            ttls[r.0] = vec![r.4.clone()];
        }
        judge_hops(s, ttls);
    });
    let cut = results.iter().filter(|r| r.3).count();
    if cut > 0 && !h.cancelled() {
        h.note(
            "warn",
            format!(
                "Warm-up ran out of time for {cut} of {} targets, so their cached test may include lookups that weren't cached yet.",
                results.len()
            ),
            None,
        );
    }
    for (i, answered, err, stopped, _) in results {
        // A target cut off by the budget or a cancel was not shown to be dead; it keeps its place.
        if answered > 0 || stopped {
            continue;
        }
        xs[i] = None;
        let reason = match err {
            Some(XErr::Refused) => "Port closed: the server refused the connection (ICMP unreachable).".to_string(),
            Some(XErr::Timeout) | None => "No answer to any warm-up query.".to_string(),
            Some(e) => format!("No answer to any warm-up query ({e})."),
        };
        h.set_target(i, |t| t.fail("unreachable", reason));
    }
}

fn run(h: &RunHandle, cfg: &RunConfig, selected: &[Resolver], deps: &Deps) {
    if cfg.mode == Mode::Extended {
        return crate::extended::run(h, cfg, selected, deps);
    }
    let timeout = Duration::from_millis(QUERY_TIMEOUT_MS);
    let t0 = Instant::now();

    // ---- Setup: everything that touches the network beyond measurement happens here.
    h.phase("setup", 0);
    let set = Setup::new(cfg);
    let sets = prepare_filter_sets(set, cfg, h);
    let plan = expand(set, cfg, selected, deps.client_v6, timeout, h);
    h.publish(|s| {
        s.targets = plan.iter().map(|(t, _)| t.clone()).collect();
        json!({"type": "targets", "targets": s.targets})
    });

    deps.measuring.store(true, Ordering::SeqCst);
    let mut xs = open_targets(set, h, &plan, timeout);
    h.emit_targets();
    let cached = effective_cached_names(h, set, cfg, selected, timeout);
    // Uncached, TLD and the authority workers share one check of the helper resolvers.
    let verified = OnceLock::new();
    let fresh = Fresh {
        zones: effective_uncached_zones(h, set, cfg, selected, &verified, timeout),
        tlds: effective_tlds(h, set, cfg, selected, &verified, timeout),
    };
    h.publish(|s| {
        s.zones = fresh.zones.clone();
        json!({"type": "zones", "zones": s.zones})
    });
    let auth = authority_ttls(h, set, cfg, &cached, selected, &verified, timeout);
    // The link check pings the gateway from the start of warm-up to the end of the measured phases.
    let pinger = (!link::disabled()).then(|| link::start(move || t0.elapsed().as_millis() as u32));
    // Warm-up gets a budget of its own: setup may have used most of the shared one, and a target
    // left unwarmed would measure cold lookups in its cached test.
    let gap = send_gap(cfg.mode);
    warm_up(Setup::new(cfg), h, &mut xs, timeout, &cached, &fresh, gap);
    h.emit_targets();

    // ---- Measured phases.
    for &test in &cfg.tests {
        if h.cancelled() {
            break;
        }
        run_phase(h, test, &mut xs, cfg, &PhaseInputs { cached: &cached, fresh: &fresh, timeout, gap, t0 });
        match test {
            TestKind::Uncached => flag_cached_answers(h, &fresh.zones),
            TestKind::Cached => cache_hit_rates(h, &cached, &auth, cached != crate::names::defaults()),
            TestKind::Tld => {}
        }
        compute_stats(h, test);
        h.with(|s| judge_hops(s, answer_ttls(s)));
        h.emit_targets();
    }
    if let Some(pinger) = pinger {
        let (value, noisy) = link::report(pinger.map(link::LinkProbe::stop));
        h.publish(|s| {
            s.link = Some(value);
            json!({"type": "link", "link": s.link})
        });
        if let Some(text) = noisy {
            h.note("warn", text, None);
        }
    }
    for (id, text) in h.with(|s| blocked_notes(s, &cached)) {
        h.note("warn", text, Some(id));
    }
    drop(xs);
    deps.measuring.store(false, Ordering::SeqCst);
    report_load(h, selected);

    // A resolver that answered nothing gets no path check, probes or CDN lookups: each of
    // those queries would only wait out its timeout (one dead server cost ~50 s).
    let answered: BTreeSet<String> =
        h.with(|s| s.targets.iter().filter(|t| t.stats.values().any(|x| x.ok > 0)).map(|t| t.resolver_id.clone()).collect());
    let silent: Vec<String> = selected.iter().filter(|r| !answered.contains(&r.id)).map(|r| r.label()).collect();
    let selected: Vec<Resolver> = selected.iter().filter(|r| answered.contains(&r.id)).cloned().collect();
    let selected = selected.as_slice();
    if !silent.is_empty() && !h.cancelled() && (cfg.probes || cfg.cdn || cfg.live) {
        let skipped: Vec<String> = [(cfg.probes, "capability probes"), (cfg.cdn, "CDN mapping"), (cfg.live, "the live threat test")]
            .into_iter()
            .filter(|&(on, _)| on)
            .map(|(_, name)| name.to_string())
            .collect();
        let verb = if skipped.len() == 1 && !cfg.probes { "was" } else { "were" };
        let pronoun = if silent.len() == 1 { "it" } else { "them" };
        h.note("info", format!("No answers from {}, so {} {verb} skipped for {pronoun}.", list(&silent), list(&skipped)), None);
    }

    // ---- Path check: true network RTT per resolver, and interception detection.
    // The setup budget ran out long ago, with the measured phases: this check gets its own.
    let intercepted: Vec<String> = if h.cancelled() {
        // A stopped run skips the check, but the answers' TTLs alone can show a device on this network sent them.
        let flagged: Vec<String> = h.with(|s| s.targets.iter().filter(|t| t.intercepted).map(|t| t.resolver_id.clone()).collect());
        let names: Vec<String> = selected.iter().filter(|r| flagged.contains(&r.id)).map(|r| r.label()).collect();
        // One flagged in the warm-up may have measured nothing, and then has no row to warn about.
        if !names.is_empty() {
            h.note(
                "warn",
                format!(
                    "Plain-DNS answers from {} came from a device on your local network: they crossed no router (their IP TTL was untouched). Something on this network, such as a Wi-Fi access point or router DNS feature (UniFi DNS Assistance, for example) or a DNAT rule, is answering port 53 itself. Those UDP rows aren't ranked. Add TCP, DoT or DoH to the plan to measure the real services.",
                    names.join(", ")
                ),
                None,
            );
        }
        vec![]
    } else {
        check_paths(Setup::new(cfg), h, selected, deps)
    };

    // ---- Capability probes.
    if cfg.probes && !h.cancelled() {
        h.phase("probes", selected.len() as u32);
        run_probes(h, selected, &intercepted, &ProbeCtx { plan: &plan, sets: &sets, timeout, client_v6: deps.client_v6, plain: set.plain });
    }

    // ---- Health check: if plain DNS stopped answering during the probes (a security
    // appliance reacting, or a network change), say so and avoid it from here on.
    let mut avoid_udp = intercepted.clone();
    if cfg.probes && set.plain && !h.cancelled() && plain_dns_stopped() {
        h.note(
            "warn",
            "Plain DNS (UDP 53) from this computer stopped getting answers during the probes, while TCP and encrypted DNS still work. A threat-protection, IPS or firewall rule on your network may have blocked this computer's DNS, or the network changed mid-run. Check your router or firewall's security log. The rest of this run uses encrypted DNS.".into(),
            None,
        );
        avoid_udp = selected.iter().map(|r| r.id.clone()).collect();
    }

    // ---- CDN mapping: resolve CDN hostnames through every resolver, time the edges.
    if cfg.cdn && !h.cancelled() {
        h.phase("cdn", selected.len() as u32);
        let report = run_cdn(h, selected, &plan, timeout, &avoid_udp, set.plain);
        h.publish(|s| {
            // The live lookups and timing stay until the run ends: the UI keeps its live grid through intel.
            s.cdn = Some(report);
            json!({"type": "cdn", "cdn": s.cdn})
        });
    }

    // ---- Intel: egress networks (cached on disk) and the live route-origin filtering test. Never during measurement.
    if !h.cancelled() {
        h.phase("intel", selected.len() as u32);
        let egress: BTreeMap<String, Option<String>> =
            h.with(|s| s.probes.iter().map(|(k, p)| (k.clone(), p.egress.first().cloned())).collect());
        let families: BTreeMap<String, rov::Families> =
            h.with(|s| s.probes.iter().map(|(k, p)| (k.clone(), rov::Families::of(&p.egress))).collect());
        let jobs: Vec<_> = selected
            .iter()
            .map(|r| {
                let (r, planned, avoid_udp) = (r.clone(), planned_for(&plan, &r.id), intercepted.contains(&r.id));
                let plain = set.plain;
                let id = r.id.clone();
                let sends = families.get(&id).copied().unwrap_or_default();
                let eg = egress.get(&id).cloned().flatten();
                let ip = r.any_ip();
                // The beacon name goes to the endpoint the run measured, over the run's transport.
                let resolve = move |dn: &str| -> rov::Lookup {
                    let Some((mut x, _)) = open_for_run(&r, &planned, timeout, avoid_udp, plain) else {
                        return rov::Lookup::Local("no connection to this resolver for this run's transports".into());
                    };
                    match dns::ask_msg(x.as_mut(), &QuerySpec::new(dn, dns::TYPE_A), rov::LOOKUP_WAIT) {
                        Ok(m) => {
                            let ok = m.rcode == dns::RCODE_NOERROR && !m.ipv4_answers().is_empty();
                            rov::Lookup::Answered { ok, err: if ok { String::new() } else { dns::rcode_name(m.rcode).into() } }
                        }
                        Err(XErr::Timeout) => rov::Lookup::Timeout,
                        Err(e) => rov::Lookup::Local(e.to_string()),
                    }
                };
                (id, ip, eg, sends, resolve)
            })
            .collect();
        // Each resolver reports as its checks finish, and the CDN edges are named meanwhile: naming
        // needs only the network lookups, so it does not wait for the ROV sessions.
        h.mark("cdn-owners");
        let intel = deps.intel.clone();
        let owners = deps.rt.block_on(async {
            let checks = futures_util::future::join_all(jobs.into_iter().map(|(id, ip, eg, sends, resolve)| {
                let intel = intel.clone();
                async move {
                    let (mut v, rov) = tokio::join!(intel.resolver_intel(ip, eg), rov::probe(&intel.ws, resolve, sends));
                    v["rov"] = rov.to_json();
                    h.publish(|s| {
                        s.intel.insert(id.clone(), v.clone());
                        s.done += 1;
                        json!({"type": "intel", "resolver_id": id, "intel": v, "done": s.done})
                    });
                }
            }));
            let (_, owners) = tokio::join!(checks, name_edges(h, deps));
            owners
        });
        explain_egress(h);
        finish_cdn(h, deps, owners);
    }

    // ---- Live threats: the same live malware hosts through every resolver. Opt-in, last, since
    // security tools on the network may react to the lookups.
    if cfg.live && !h.cancelled() {
        run_live(h, selected, timeout, deps, set.plain);
    }
}

/// What `run_phase` needs from the run beyond the handle, the test and the transports.
struct PhaseInputs<'a> {
    cached: &'a [String],
    fresh: &'a Fresh,
    timeout: Duration,
    gap: Duration,
    t0: Instant,
}

/// The values every measuring thread of one phase shares; `tx` is that thread's own sender.
struct PhaseCtx<'a> {
    test: TestKind,
    samples: u32,
    cached: &'a [String],
    fresh: &'a Fresh,
    timeout: Duration,
    t0: Instant,
    cancel: &'a AtomicBool,
    board: &'a Board,
    tx: mpsc::Sender<Sample>,
}

/// How long after a streak of two or more ends it still counts as network-wide timing out, for a target whose own
/// streak reaches [`DROP_AFTER`] a little later (its queries were sent later in the same stall).
const BOARD_RECENT: Duration = Duration::from_secs(5);

/// Every active target's current timeout streak, shared by a phase's threads: a streak that reaches [`DROP_AFTER`]
/// while enough other resolvers are timing out too is the network's (see [`blip_need`]), so that target keeps asking.
struct Board {
    /// Each target's current streak, and when it was last on a streak of two or more.
    streaks: Mutex<Vec<(u32, Option<Instant>)>>,
    /// Each target's resolver, as an index.
    resolver: Vec<usize>,
    /// How many distinct resolvers measure in this phase.
    resolvers: usize,
}

impl Board {
    fn new(resolver_ids: &[String], active: &[usize]) -> Self {
        let mut ids: Vec<&str> = resolver_ids.iter().map(String::as_str).collect();
        ids.sort();
        ids.dedup();
        let resolver = resolver_ids.iter().map(|r| ids.binary_search(&r.as_str()).unwrap_or(0)).collect();
        let resolvers = active.iter().map(|&i| resolver_ids[i].as_str()).collect::<BTreeSet<_>>().len();
        Board { streaks: Mutex::new(vec![(0, None); resolver_ids.len()]), resolver, resolvers }
    }

    /// Records target `ti`'s streak and says whether it should stop asking: it has reached [`DROP_AFTER`] and either
    /// the timeouts are not network-wide (at least [`blip_need`] distinct resolvers, its own included, on a streak of two
    /// or more now or within [`BOARD_RECENT`], so one that recovered a moment earlier still counts) or the streak has
    /// reached three times that, so a link down for good still ends the phase.
    fn dead(&self, ti: usize, streak: u32) -> bool {
        let mut streaks = self.streaks.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        streaks[ti].0 = streak;
        if streak >= 2 {
            streaks[ti].1 = Some(now);
        }
        if streak < DROP_AFTER {
            return false;
        }
        let recent = |(n, at): &(u32, Option<Instant>)| *n >= 2 || at.is_some_and(|t| now - t <= BOARD_RECENT);
        let timing_out: BTreeSet<usize> = (0..streaks.len()).filter(|&j| recent(&streaks[j])).map(|j| self.resolver[j]).collect();
        streak >= 3 * DROP_AFTER || timing_out.len() < blip_need(self.resolvers)
    }
}

fn run_phase(h: &RunHandle, test: TestKind, xs: &mut [Option<Box<dyn Exchanger>>], cfg: &RunConfig, inputs: &PhaseInputs) {
    let PhaseInputs { cached, fresh, timeout, gap, t0 } = *inputs;
    let mut active: Vec<usize> = (0..xs.len()).filter(|i| xs[*i].is_some()).collect();
    if active.is_empty() {
        return;
    }
    let accurate = cfg.mode == Mode::Accurate;
    // Accurate: one single-target group per thread (see `measure_paced`), in a random first-round order.
    // Quick: up to eight groups through `measure`.
    let k = if accurate {
        fastrand::shuffle(&mut active);
        active.len()
    } else {
        active.len().clamp(1, 8)
    };
    let mut groups: Vec<Vec<(usize, Box<dyn Exchanger>)>> = (0..k).map(|_| Vec::new()).collect();
    for (j, &i) in active.iter().enumerate() {
        groups[j % k].push((i, xs[i].take().unwrap()));
    }
    h.phase(test.key(), (active.len() as u32) * cfg.samples);

    let (stx, srx) = mpsc::channel::<Sample>();
    let samples = cfg.samples;
    let cancel = &h.cancel;
    let pacer = Pacer::new(gap);
    let pacer = &pacer;
    // The TLD test also spaces queries per resolver, so its transports interleave instead of bursting together.
    let resolver_ids: Vec<String> = h.with(|s| s.targets.iter().map(|t| t.resolver_id.clone()).collect());
    let mut by_resolver: BTreeMap<&str, Pacer> = BTreeMap::new();
    if test == TestKind::Tld {
        for &i in &active {
            by_resolver.entry(resolver_ids[i].as_str()).or_insert_with(|| Pacer::new(TLD_RESOLVER_GAP));
        }
    }
    let mut per_target: Vec<Option<&Pacer>> = vec![None; xs.len()];
    for &i in &active {
        per_target[i] = by_resolver.get(resolver_ids[i].as_str());
    }
    let per_target = &per_target;
    let gate = RoundGate::new(xs.len(), &active);
    let gate = &gate;
    let board = Board::new(&resolver_ids, &active);
    let board = &board;
    let dropped: Vec<usize> = std::thread::scope(|sc| {
        let workers: Vec<_> = groups
            .iter_mut()
            .map(|g| {
                let ctx = PhaseCtx { test, samples, cached, fresh, timeout, t0, cancel, board, tx: stx.clone() };
                sc.spawn(move || {
                    if accurate {
                        let (ti, x) = &mut g[0];
                        measure_paced(*ti, x.as_mut(), pacer, per_target[*ti], gate, &ctx).into_iter().collect()
                    } else {
                        measure(g, per_target, gap, &ctx)
                    }
                })
            })
            .collect();
        drop(stx);

        // Batch samples to the UI at ~8 Hz so rendering never competes with measuring.
        let mut batch: Vec<Sample> = Vec::with_capacity(256);
        let mut last = Instant::now();
        let flush = |batch: &mut Vec<Sample>| {
            if batch.is_empty() {
                return;
            }
            h.publish(|s| {
                s.samples.extend_from_slice(batch);
                s.done += batch.len() as u32;
                json!({"type": "samples", "samples": batch, "done": s.done, "total": s.total})
            });
            batch.clear();
            // A device here that answers only cached names passes the warm-up, so it is judged as its answers come in.
            if h.with(rejudge_hops) {
                h.emit_targets();
            }
        };
        loop {
            match srx.recv_timeout(Duration::from_millis(100)) {
                Ok(s) => batch.push(s),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last.elapsed() >= Duration::from_millis(125) || batch.len() >= 256 {
                flush(&mut batch);
                last = Instant::now();
            }
        }
        flush(&mut batch);
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    });
    for (i, x) in groups.into_iter().flatten() {
        xs[i] = Some(x);
    }
    let (dropped, stopped) = h.with(|s| sort_drops(s, test, &dropped));
    for i in stopped {
        xs[i] = None;
    }
    for i in dropped {
        xs[i] = None;
        h.set_target(i, |t| t.fail("dropped", format!("Stopped after {DROP_AFTER} consecutive timeouts during the {} test.", test.key())));
    }
}

/// Of the targets that hit [`DROP_AFTER`] timeouts in a row in `test`, returns those to drop and those only to stop
/// asking. A streak excused as a network blip was the network's, so that target carries on; a TLD stall is scored as a
/// limit (left out, see [`mark_limited`]), so that target stops but isn't marked dropped.
fn sort_drops(s: &mut RunState, test: TestKind, hit: &[usize]) -> (Vec<usize>, Vec<usize>) {
    excuse_blips(s);
    let limited: BTreeSet<usize> = if test == TestKind::Tld {
        stalls(s).into_iter().filter(|st| st.test == test).map(|st| st.target).collect()
    } else {
        BTreeSet::new()
    };
    let (mut drop, mut stop) = (Vec::new(), Vec::new());
    for &i in hit {
        let mut own: Vec<&Sample> = s.samples.iter().filter(|x| x.t as usize == i && x.k == test).collect();
        own.sort_by_key(|x| std::cmp::Reverse(x.i));
        let streak: Vec<&Sample> = own.into_iter().take_while(|x| x.o == Outcome::Timeout).collect();
        if !streak.is_empty() && streak.iter().all(|x| x.x) {
            continue;
        }
        if limited.contains(&i) { stop.push(i) } else { drop.push(i) }
    }
    (drop, stop)
}

/// One measured query: encode, exchange, classify, update the target's timeout streak and send the sample.
/// Returns whether the target is now dead (`DROP_AFTER` consecutive timeouts).
fn query_once(x: &mut dyn Exchanger, ti: usize, round: u32, ctx: &PhaseCtx, streak: &mut u32) -> bool {
    let PhaseCtx { test, cached, fresh, timeout, t0, board, tx, .. } = ctx;
    let (test, timeout) = (*test, *timeout);
    // Encoding happens before the send stamp, outside the measured interval.
    let Ok(q) = dns::encode_query(dns::new_id(), &QuerySpec::new(query_name_in(test, round, cached, fresh), dns::TYPE_A)) else {
        return false;
    };
    let sent = t0.elapsed().as_millis() as u32;
    let res = x.exchange(&q, timeout);
    let (mut o, us, d) = classify(test, &res);
    // A query re-sent after a reset may find its random name already resolved: a cache hit, not a fresh lookup, so
    // it is left out of the stats rather than timed or charged.
    if x.retried() && o == Outcome::Ok && test != TestKind::Cached {
        o = Outcome::FromCache;
    }
    let h = res.as_ref().ok().and_then(|r| r.ttl).unwrap_or(0);
    if o == Outcome::Timeout {
        *streak += 1;
    } else {
        *streak = 0;
    }
    let dead = board.dead(ti, *streak);
    let _ = tx.send(Sample { t: ti as u16, k: test, i: round, us, o, at: sent, h, d, x: false });
    dead
}

/// Spaces sends from all measuring threads at least `gap` apart. The lock is held only to
/// reserve a slot, never while sleeping or exchanging.
struct Pacer {
    next: Mutex<Instant>,
    gap: Duration,
}

impl Pacer {
    fn new(gap: Duration) -> Self {
        Pacer { next: Mutex::new(Instant::now()), gap }
    }

    fn wait(&self) {
        let at = {
            let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
            let at = (*next).max(Instant::now());
            *next = at + self.gap;
            at
        };
        if let Some(d) = at.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
    }
}

/// How many rounds a target may run ahead of the slowest target still measuring.
const ROUND_LEAD: u32 = 2;

/// Keeps Accurate mode's targets within [`ROUND_LEAD`] rounds of each other, so every resolver is measured over the
/// same stretch of time and congestion on the link lands on all of them. A slow target sets the pace without
/// serialising anyone: queries still go out one per target, through the shared pacer.
struct RoundGate {
    /// Rounds each target has finished; `None` once it has left (finished, dropped, cancelled) or never took part.
    done: Mutex<Vec<Option<u32>>>,
    moved: std::sync::Condvar,
}

impl RoundGate {
    fn new(n: usize, active: &[usize]) -> Self {
        let mut done = vec![None; n];
        for &i in active {
            done[i] = Some(0);
        }
        RoundGate { done: Mutex::new(done), moved: std::sync::Condvar::new() }
    }

    /// Waits until `round` is no more than [`ROUND_LEAD`] ahead of every target still measuring, or the run is cancelled.
    fn wait(&self, round: u32, cancel: &AtomicBool) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !cancel.load(Ordering::Relaxed) && done.iter().flatten().min().is_some_and(|&m| round > m + ROUND_LEAD) {
            done = self.moved.wait_timeout(done, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn set(&self, ti: usize, v: Option<u32>) {
        self.done.lock().unwrap_or_else(|e| e.into_inner())[ti] = v;
        self.moved.notify_all();
    }
}

/// Takes a target out of the gate however its loop ends, so the others never wait on it.
struct LeaveGate<'a>(&'a RoundGate, usize);

impl Drop for LeaveGate<'_> {
    fn drop(&mut self) {
        self.0.set(self.1, None);
    }
}

/// Accurate mode: one target, one query in flight, every send reserved through the shared pacer, and no more than
/// [`ROUND_LEAD`] rounds ahead of the other targets. Returns the target index if it was dropped.
fn measure_paced(ti: usize, x: &mut dyn Exchanger, pacer: &Pacer, per: Option<&Pacer>, gate: &RoundGate, ctx: &PhaseCtx) -> Option<usize> {
    clock::prioritize_thread();
    let _leave = LeaveGate(gate, ti);
    let mut streak = 0u32;
    for round in 0..ctx.samples {
        gate.wait(round, ctx.cancel);
        if ctx.cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Some(p) = per {
            p.wait();
        }
        pacer.wait();
        if query_once(x, ti, round, ctx, &mut streak) {
            return Some(ti);
        }
        gate.set(ti, Some(round + 1));
    }
    None
}

fn measure(g: &mut [(usize, Box<dyn Exchanger>)], per: &[Option<&Pacer>], gap: Duration, ctx: &PhaseCtx) -> Vec<usize> {
    clock::prioritize_thread();
    let mut streak = vec![0u32; g.len()];
    let mut dead = vec![false; g.len()];
    let mut order: Vec<usize> = (0..g.len()).collect();
    'rounds: for round in 0..ctx.samples {
        fastrand::shuffle(&mut order);
        for &j in &order {
            if ctx.cancel.load(Ordering::Relaxed) {
                break 'rounds;
            }
            if dead[j] {
                continue;
            }
            let (ti, x) = &mut g[j];
            if let Some(p) = per[*ti] {
                p.wait();
            }
            dead[j] = query_once(x.as_mut(), *ti, round, ctx, &mut streak[j]);
            std::thread::sleep(gap);
        }
    }
    dead.iter().enumerate().filter(|(_, d)| **d).map(|(j, _)| g[j].0).collect()
}

fn compute_stats(h: &RunHandle, test: TestKind) {
    h.with(|s| compute_stats_in(s, test));
}

fn compute_stats_in(s: &mut RunState, test: TestKind) {
    excuse_blips(s);
    for (t, v) in summaries(s, test).into_iter().enumerate() {
        if let Some(v) = v {
            s.targets[t].stats.insert(test.key().into(), v);
        }
    }
    if test == TestKind::Tld {
        mark_limited(s, test);
    }
}

/// Each target's figures for `test` from the samples so far, or `None` where no query has counted.
pub fn summaries(s: &RunState, test: TestKind) -> Vec<Option<stats::Summary>> {
    let n = s.targets.len();
    let mut ms: Vec<Vec<f64>> = vec![Vec::new(); n];
    let mut counts = vec![(0u32, 0u32, 0u32, 0u32); n]; // sent, timeouts, errors, failures
    // An Uncached answer that came from a cache measured nothing the test is for, and an excused failure was the
    // network's: neither is counted at all.
    for smp in s.samples.iter().filter(|x| x.k == test && x.o != Outcome::FromCache && !x.x) {
        let t = smp.t as usize;
        counts[t].0 += 1;
        match smp.o {
            Outcome::Ok => ms[t].push(smp.us as f64 / 1000.0),
            Outcome::Timeout => counts[t].1 += 1,
            o => {
                counts[t].2 += 1;
                counts[t].3 += o.costs() as u32;
            }
        }
    }
    let each = ms.iter_mut().zip(counts);
    each.map(|(v, (sent, to, err, fail))| (sent > 0).then(|| stats::summarize(v, sent, to, err, fail))).collect()
}

/// The values every resolver probe of one run shares.
struct ProbeCtx<'a> {
    plan: &'a [(TargetInfo, Option<Endpoint>)],
    sets: &'a probes::FilterSets,
    timeout: Duration,
    client_v6: bool,
    plain: bool,
}

fn run_probes(h: &RunHandle, selected: &[Resolver], intercepted: &[String], ctx: &ProbeCtx) {
    let targets = h.with(|s| s.targets.clone());
    // Eight resolvers at a time, each worker taking the next as soon as it finishes, so one slow resolver
    // doesn't hold up the rest.
    let next = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..selected.len().min(8) {
            sc.spawn(|| {
                while !h.cancelled() {
                    let Some(r) = selected.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    let avoid_udp = intercepted.contains(&r.id);
                    // A probe that panics loses only its own report, as when each had a thread of its own.
                    let probe = || probe_resolver(r, &targets, avoid_udp, ctx);
                    let Some(rep) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe)).ok().flatten() else {
                        continue;
                    };
                    let id = rep.resolver_id.clone();
                    h.publish(|s| {
                        s.probes.insert(id.clone(), rep.clone());
                        s.done += 1;
                        json!({"type": "probe", "resolver_id": id, "report": rep, "done": s.done})
                    });
                }
            });
        }
    });
}

fn run_live(h: &RunHandle, selected: &[Resolver], timeout: Duration, deps: &Deps, plain: bool) {
    h.phase("live", selected.len() as u32);
    let feed = deps.rt.block_on(deps.intel.threat_feed());
    // One sample for the whole run, so every resolver is asked the same hosts.
    let quick = timeout.min(Duration::from_millis(1500));
    let sample = match deepdive::live_sample(feed, quick, &h.cancel) {
        Ok(sample) => sample,
        Err(e) => {
            h.note("warn", e, None);
            return;
        }
    };
    // Each result carries a copy of these, so they're said once here.
    for text in &sample.notes {
        h.note("info", text.clone(), None);
    }
    if sample.categories.values().all(|c| c.hosts.is_empty()) {
        return;
    }
    // Eight resolvers at a time, as in the probes.
    let next = AtomicUsize::new(0);
    let untested = Mutex::new(Vec::new());
    let plain_used = AtomicBool::new(false);
    std::thread::scope(|sc| {
        for _ in 0..selected.len().min(8) {
            sc.spawn(|| {
                while !h.cancelled() {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(r) = selected.get(i) else { break };
                    let ask = || deepdive::live_blocking(r, Some(sample.clone()), Feed::default(), false, timeout, &h.cancel);
                    let Ok(out) = catch_unwind(AssertUnwindSafe(ask)) else { continue };
                    let Ok((live, _)) = out else {
                        untested.lock().unwrap_or_else(|e| e.into_inner()).push(i);
                        continue;
                    };
                    // A resolver that was cut short has a partial result, which would compare unfairly.
                    if h.cancelled() {
                        break;
                    }
                    if matches!(live.transport.as_str(), "UDP" | "TCP") {
                        plain_used.store(true, Ordering::Relaxed);
                    }
                    let id = r.id.clone();
                    h.publish(|s| {
                        s.live.insert(id.clone(), live.clone());
                        s.done += 1;
                        json!({"type": "live", "resolver_id": id, "live": live, "done": s.done})
                    });
                }
            });
        }
    });
    let mut untested = untested.into_inner().unwrap_or_else(|e| e.into_inner());
    if !untested.is_empty() && !h.cancelled() {
        untested.sort_unstable();
        let names: Vec<String> = untested.iter().map(|&i| selected[i].label()).collect();
        let were = if names.len() == 1 { "wasn't" } else { "weren't" };
        h.note(
            "info",
            format!(
                "{} {were} given the live threat test: live threat names go only over DoT or DoH, or plain DNS to your own resolver on this network, and no encrypted connection opened from here.",
                list(&names)
            ),
            None,
        );
    }
    if plain && plain_used.load(Ordering::Relaxed) && !h.cancelled() && plain_dns_stopped() {
        h.note(
            "warn",
            "Plain DNS (UDP 53) from this computer stopped getting answers during the live threat test. A threat-protection, IPS or firewall rule on your network may have flagged the lookups and blocked this computer's DNS. Check your router or firewall's security log.".into(),
            None,
        );
    }
}

/// A resolver on this network's own address space: RFC 1918, unique-local or link-local. Not shared (CGNAT,
/// Tailscale) space or a loopback stub, which forward to somewhere else.
pub(crate) fn on_local_network(ip: &IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_private() || v.is_link_local(),
        IpAddr::V6(v) => v.is_unique_local() || v.is_unicast_link_local(),
    }
}

fn probe_resolver(r: &Resolver, targets: &[TargetInfo], avoid_udp: bool, ctx: &ProbeCtx) -> Option<probes::ProbeReport> {
    use probes::Status::{Fail, Info, Pass, Unknown};
    let ProbeCtx { plan, sets, timeout, client_v6, plain } = *ctx;
    let planned = planned_for(plan, &r.id);
    let (mut ex, via) = open_for_run(r, &planned, timeout, avoid_udp, plain)?;
    let mut rep = probes::probe(&r.id, via, ex.as_mut(), timeout, sets);
    drop(ex);

    // Transports already measured in this run need no extra connection.
    let measured = |t: Transport| {
        targets
            .iter()
            .find(|x| x.resolver_id == r.id && x.transport == t && x.stats.values().any(|s| s.ok > 0))
            .map(|x| x.stats.values().map(|s| s.p50).filter(|p| p.is_finite()).fold(f64::INFINITY, f64::min))
    };
    let quick = timeout.min(Duration::from_millis(2500));
    let try_ep_tls = |ep: &Endpoint| -> Result<(f64, Option<net::TlsInfo>), XErr> {
        let mut x = net::open(ep, quick)?;
        let ms = dns::ask(x.as_mut(), &QuerySpec::new("example.com", dns::TYPE_A), quick)?.reply.rtt_ns as f64 / 1e6;
        Ok((ms, x.tls()))
    };
    let try_ep = |ep: &Endpoint| -> Result<f64, XErr> { try_ep_tls(ep).map(|(ms, _)| ms) };
    // The handshake a measured target already made, so the probe needs no extra connection for it.
    let measured_tls = |t: Transport| targets.iter().find(|x| x.resolver_id == r.id && x.transport == t).and_then(|x| x.tls.clone());

    rep.checks.push(match (measured(Transport::Tcp), endpoints::plain_reachable(r, Transport::Tcp).filter(|_| r.udp)) {
        (Some(p50), _) => check("tcp", Pass, Some(true), "Yes", format!("measured in this run, median {p50:.1} ms")),
        (None, Some(_)) if !plain => check("tcp", Unknown, None, "Untested", "this run sent no plain DNS"),
        (None, Some(ep)) => match try_ep(&ep) {
            Ok(ms) => check("tcp", Pass, Some(true), "Yes", format!("{} answered over TCP in {ms:.1} ms", ep.addr)),
            Err(e) => check("tcp", Fail, Some(false), "No", format!("{} over TCP: {e}", ep.addr)),
        },
        (None, None) => check("tcp", Info, Some(false), "Not offered", "no plain DNS service"),
    });

    let mut handshakes: Vec<(&str, net::TlsInfo)> = Vec::new();
    for (key, t) in [("dot", Transport::Dot), ("doh", Transport::Doh)] {
        let name = if t == Transport::Dot { r.dot.as_deref() } else { r.doh.as_deref() };
        let label = if t == Transport::Dot { "DoT" } else { "DoH" };
        rep.checks.push(match (measured(t), name) {
            (Some(p50), _) => {
                let tls = measured_tls(t);
                let note = tls.as_ref().map(tls_note).unwrap_or_default();
                handshakes.extend(tls.map(|i| (label, i)));
                check(key, Pass, Some(true), "Yes", format!("measured in this run, median {p50:.1} ms{note}"))
            }
            (None, Some(name)) => match endpoints::encrypted_reachable(r, &planned, t, quick, plain).map(|ep| try_ep_tls(&ep)) {
                Some(Ok((ms, tls))) => {
                    let note = tls.as_ref().map(tls_note).unwrap_or_default();
                    handshakes.extend(tls.map(|i| (label, i)));
                    check(key, Pass, Some(true), "Yes", format!("{name} answered in {ms:.1} ms (after handshake){note}"))
                }
                Some(Err(e)) => check(key, Fail, Some(false), "Failed", format!("{name}: {e}")),
                None => check(key, Unknown, None, "Couldn't resolve", format!("couldn't find an address for {name}")),
            },
            // Nothing to measure. Whether the operator offers it is published data, not a
            // measurement, so the UI takes it from the catalog.
            (None, None) if matches!(r.group.as_str(), "system" | "custom") => {
                check(key, Unknown, None, "Not set", "no endpoint was given for this resolver")
            }
            (None, None) => check(key, Unknown, None, "Not offered", "the operator publishes no endpoint for it"),
        });
    }
    rep.checks.push(pq_tls_check(&handshakes));

    rep.checks.push(match (endpoints::plain(r, Transport::Udp, true), client_v6, r.udp) {
        (None, _, _) => check("ipv6", Info, Some(false), "No IPv6 address", "none published"),
        (Some(_), false, _) => check("ipv6", Unknown, None, "Untested", "this network has no IPv6 connectivity"),
        (Some(_), true, true) if !plain => check("ipv6", Unknown, None, "Untested", "this run sent no plain DNS"),
        (Some(ep), true, true) => match try_ep(&ep) {
            Ok(ms) => check("ipv6", Pass, Some(true), "Reachable", format!("[{}]:53 answered in {ms:.1} ms", ep.addr.ip())),
            Err(e) => check("ipv6", Fail, Some(false), "Unreachable", format!("[{}]:53: {e}", ep.addr.ip())),
        },
        (Some(ep), true, false) => check("ipv6", Info, Some(true), "Published", format!("{} (encrypted transports only)", ep.addr.ip())),
    });
    Some(rep)
}

/// ", TLS 1.3, X25519MLKEM768", appended to a DoT or DoH check's detail.
fn tls_note(i: &net::TlsInfo) -> String {
    format!(", {}, {}", i.version, i.kx)
}

/// Whether the resolver's encrypted transports agreed a post-quantum key exchange, from this run's handshakes.
fn pq_tls_check(handshakes: &[(&str, net::TlsInfo)]) -> probes::Check {
    use probes::Status::{Fail, Pass, Unknown};
    if handshakes.is_empty() {
        return probes::check("pq_tls", Unknown, None, "Untested", "no DoT or DoH handshake completed in this run");
    }
    let detail = handshakes.iter().map(|(t, i)| format!("{t}: {} {}", i.version, i.kx)).collect::<Vec<_>>().join(" · ");
    match handshakes.iter().filter(|(_, i)| i.pq).count() {
        0 => probes::check("pq_tls", Fail, Some(false), "Classical", detail),
        n if n == handshakes.len() => probes::check("pq_tls", Pass, Some(true), "Yes", detail),
        _ => probes::check("pq_tls", Pass, Some(true), "Partly", detail),
    }
}

/// True when well-known public resolvers stop answering plain DNS while TCP 53 still
/// works: the signature of this computer's UDP DNS being blocked on the path.
fn plain_dns_stopped() -> bool {
    let ask = |t: Transport, ip: &str| {
        let ep = Endpoint::new(t, SocketAddr::new(ip.parse().unwrap(), 53));
        let mut x = net::open(&ep, Duration::from_millis(1500)).ok()?;
        dns::ask(x.as_mut(), &QuerySpec::new("www.google.com", dns::TYPE_A), Duration::from_millis(1500)).ok()
    };
    let udp_dead = ["1.1.1.1", "8.8.8.8"].iter().all(|ip| ask(Transport::Udp, ip).is_none());
    udp_dead && ask(Transport::Tcp, "1.1.1.1").is_some()
}

/// Whether a public address's plain-DNS answers came from a device on this network: they crossed one router or none.
/// An ISP's own resolver can really sit that close, so the system resolver is not judged on hops unless the port-53 check found DNS intercepted.
fn answered_on_lan(hops: Option<u8>, system: bool, port53_intercepted: bool) -> bool {
    hops.is_some_and(|h| h <= 1) && !(system && !port53_intercepted)
}

/// Resolvers at a private address: a device on this network is meant to answer for them.
fn private_ids(s: &RunState) -> BTreeSet<String> {
    s.resolvers.iter().filter(|r| r.any_ip().is_some_and(|ip| crate::catalog::is_private(&ip))).map(|r| r.id.clone()).collect()
}

/// The IP TTLs each target's measured answers arrived with, by target index and then test.
fn answer_ttls(s: &RunState) -> Vec<Vec<Vec<u8>>> {
    let mut ttls = vec![vec![Vec::new(); TestKind::ALL.len()]; s.targets.len()];
    for x in s.samples.iter().filter(|x| x.o == Outcome::Ok && x.h > 0) {
        ttls[x.t as usize][x.k as usize].push(x.h);
    }
    ttls
}

/// Set how many routers each plain-DNS target's answers crossed, and flag the public ones a device on this network
/// answered. Such a device can answer only the names it has cached and forward the rest, so one answer in ten from here
/// is enough, in any one test: the names it forwards in the others don't count against that. `ttls` is by target index
/// and then test. A target with no TTLs keeps what was found before.
pub(crate) fn judge_hops(s: &mut RunState, ttls: Vec<Vec<Vec<u8>>>) {
    let private = private_ids(s);
    let system: BTreeSet<&str> = s.resolvers.iter().filter(|r| r.group == "system").map(|r| r.id.as_str()).collect();
    let port53_intercepted = s.env.pointer("/interception/verdict").and_then(Value::as_str) == Some("intercepted");
    for t in s.targets.iter_mut().filter(|t| t.transport == Transport::Udp) {
        let sorted = |ttls: &[u8]| {
            let mut hops: Vec<u8> = ttls.iter().map(|ttl| net::hops(*ttl)).collect();
            hops.sort_unstable();
            hops
        };
        let all = sorted(&ttls[t.idx].concat());
        let nearest = ttls[t.idx].iter().map(|test| sorted(test)).filter_map(|hops| hops.get(hops.len() / 10).copied()).min();
        let (Some(&median), Some(nearest)) = (all.get(all.len() / 2), nearest) else { continue };
        t.intercepted = !private.contains(&t.resolver_id)
            && answered_on_lan(Some(nearest), system.contains(t.resolver_id.as_str()), port53_intercepted);
        t.hops = Some(if t.intercepted { nearest } else { median });
    }
}

/// Judge the hops of the answers so far. Whether that changed which targets are flagged.
fn rejudge_hops(s: &mut RunState) -> bool {
    let flags = |s: &RunState| s.targets.iter().map(|t| t.intercepted).collect::<Vec<_>>();
    let before = flags(s);
    judge_hops(s, answer_ttls(s));
    flags(s) != before
}

/// Whether a target's address is of the same family (IPv4 or IPv6) as `path`. An address that doesn't parse is not.
fn same_family(target: &str, path: IpAddr) -> bool {
    target.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6() == path.is_ipv6())
}

/// Time TCP handshakes to each public resolver's address (DoT port first, then HTTPS,
/// then 53), interleaved over five rounds. Then flag plain-DNS targets whose answers
/// beat that floor: a device on this network answered them. Meanwhile, trace the route to each address.
fn check_paths(set: Setup, h: &RunHandle, selected: &[Resolver], deps: &Deps) -> Vec<String> {
    const ROUNDS: usize = 5;
    const TRACE_ROUNDS: usize = 4;
    let jobs: Vec<(String, IpAddr, Vec<u16>)> = selected
        .iter()
        .filter(|r| r.group != "system")
        .filter_map(|r| {
            let ip = r.any_ip().filter(|ip| !crate::catalog::is_private(ip))?;
            let ports: Vec<u16> = [(r.dot.is_some(), 853), (r.doh.is_some(), 443), (r.udp && set.plain, 53)]
                .into_iter()
                .filter(|(on, _)| *on)
                .map(|(_, p)| p)
                .collect();
            Some((r.id.clone(), ip, ports)).filter(|(_, _, ports)| !ports.is_empty())
        })
        .collect();
    let traces: Vec<(String, IpAddr)> = if crate::trace::available() == crate::trace::TraceCap::Ok {
        jobs.iter().map(|(id, ip, _)| (id.clone(), *ip)).collect()
    } else {
        vec![]
    };
    h.phase("path", (jobs.len() * ROUNDS + traces.len() * TRACE_ROUNDS) as u32);
    let mut paths: BTreeMap<String, PathInfo> = BTreeMap::new();
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    std::thread::scope(|sc| {
        // Each trace streams its hops round by round. They run side by side, told apart by their probe identifiers.
        for (i, (id, ip)) in traces.iter().enumerate() {
            sc.spawn(move || {
                let on_round = |t: &crate::trace::Trace| {
                    h.publish(|s| {
                        s.done += 1;
                        s.routes.insert(id.clone(), json!(t));
                        json!({"type": "route", "resolver_id": id, "trace": t, "done": s.done})
                    })
                };
                // A trace that can't start leaves its resolver without a route; the handshakes still count.
                let _ = crate::trace::run_live(*ip, 0x5200 + i as u16, &on_round);
            });
        }
        for _ in 0..ROUNDS {
            fastrand::shuffle(&mut order);
            for &j in &order {
                if set.over(h) {
                    break;
                }
                let (id, ip, ports) = &jobs[j];
                // Once a port answers, keep using it so every sample measures the same path.
                let candidates: Vec<u16> = paths.get(id).map(|p| vec![p.port]).unwrap_or_else(|| ports.clone());
                for port in candidates {
                    let start = clock::now_ns();
                    if std::net::TcpStream::connect_timeout(&SocketAddr::new(*ip, port), Duration::from_millis(1500)).is_ok() {
                        let ms = clock::since(start) as f64 / 1e6;
                        let p = paths.entry(id.clone()).or_insert(PathInfo { rtt_ms: None, port, samples: vec![] });
                        p.samples.push((ms * 1000.0).round() / 1000.0);
                        p.rtt_ms = Some(p.rtt_ms.map_or(ms, |x| x.min(ms)));
                        break;
                    }
                }
                h.publish(|s| {
                    s.done += 1;
                    json!({"type": "progress", "done": s.done})
                });
                std::thread::sleep(Duration::from_millis(3));
            }
            // Each round's best handshakes so far, so the wire floors draw in as the check goes.
            h.publish(|s| {
                s.paths = paths.clone();
                json!({"type": "paths", "paths": s.paths, "targets": s.targets})
            });
        }
    });
    name_route_hops(h, deps);
    let mut flagged: Vec<String> = Vec::new();
    let mut local: Vec<String> = Vec::new();
    h.publish(|s| {
        judge_hops(s, answer_ttls(s));
        let mut ok_us: Vec<Vec<u32>> = vec![Vec::new(); s.targets.len()];
        for x in s.samples.iter().filter(|x| x.o == Outcome::Ok) {
            ok_us[x.t as usize].push(x.us);
        }
        let private = private_ids(s);
        for t in s.targets.iter_mut().filter(|t| t.transport == Transport::Udp && !private.contains(&t.resolver_id)) {
            let on_lan = t.intercepted;
            let ok = &ok_us[t.idx];
            // The floor was timed to one address: a target of the other family took another path and isn't judged by it.
            let floor = jobs.iter().find(|(id, _, _)| *id == t.resolver_id).filter(|(_, ip, _)| same_family(&t.ip, *ip));
            let too_fast = floor.and_then(|_| paths.get(&t.resolver_id)).and_then(|p| p.rtt_ms).is_some_and(|rtt| {
                rtt >= 4.0 && !ok.is_empty() && ok.iter().filter(|us| (**us as f64 / 1000.0) < rtt * 0.5).count() * 5 >= ok.len()
            });
            if on_lan || too_fast {
                t.intercepted = true;
                if !flagged.contains(&t.resolver_id) {
                    flagged.push(t.resolver_id.clone());
                }
                if on_lan && !local.contains(&t.resolver_id) {
                    local.push(t.resolver_id.clone());
                }
            }
        }
        s.paths = paths;
        json!({"type": "paths", "paths": s.paths, "targets": s.targets})
    });
    let names: Vec<String> = selected.iter().filter(|r| flagged.contains(&r.id)).map(|r| r.label()).collect();
    if !names.is_empty() {
        let evidence = if local.is_empty() {
            "arrived faster than physics allows: quicker than a TCP handshake to the same address"
        } else {
            "came from a device on your local network: they crossed no router (their IP TTL was untouched), and some arrived faster than a TCP handshake to the real address"
        };
        h.note(
            "warn",
            format!(
                "Plain-DNS answers from {} {evidence}. Something on this network, such as a Wi-Fi access point or router DNS feature (UniFi DNS Assistance, for example) or a DNAT rule, is answering port 53 itself. Those UDP rows aren't ranked, and their probes and CDN lookups used encrypted DNS instead. Add TCP, DoT or DoH to the plan to measure the real services.",
                names.join(", ")
            ),
            None,
        );
    }
    flagged
}

fn run_cdn(
    h: &RunHandle,
    selected: &[Resolver],
    plan: &[(TargetInfo, Option<Endpoint>)],
    timeout: Duration,
    intercepted: &[String],
    plain: bool,
) -> cdn::CdnReport {
    let mut answers: cdn::Answers = std::thread::scope(|sc| {
        let workers: Vec<_> = selected
            .iter()
            .map(|r| {
                let avoid_udp = intercepted.contains(&r.id);
                let planned = planned_for(plan, &r.id);
                sc.spawn(move || {
                    let heard = &mut |x: cdn::Heard| {
                        h.publish(|s| {
                            let c = s.cdn_lookups.entry(r.id.clone()).or_default().cells.entry(x.cdn.into()).or_default();
                            let host = x.host.to_string();
                            if x.outcome == "ok" {
                                c.missed.retain(|m| *m != host);
                                if !c.ok.contains(&host) {
                                    c.ok.push(host);
                                }
                                for ip in x.ips {
                                    if !c.ips.contains(ip) {
                                        c.ips.push(ip.clone());
                                    }
                                }
                            } else if !c.ok.contains(&host) && !c.missed.contains(&host) {
                                c.missed.push(host);
                            }
                            json!({"type": "cdn_cell", "resolver_id": r.id, "cdn": x.cdn, "cell": c, "outcome": x.outcome})
                        })
                    };
                    let a = open_for_run(r, &planned, timeout, avoid_udp, plain)
                        .map(|(mut ex, _)| cdn::resolve_all(ex.as_mut(), timeout, heard));
                    let answered =
                        a.iter().flat_map(|a| a.values().flat_map(|hs| hs.values())).filter(|m| m.status == cdn::HostStatus::Ok).count();
                    h.publish(|s| {
                        let l = s.cdn_lookups.entry(r.id.clone()).or_default();
                        l.answered = answered as u32;
                        l.asked = cdn::CDNS.iter().map(|c| c.hosts.len() as u32).sum();
                        l.finished = true;
                        s.done += 1;
                        json!({"type": "cdn_lookup", "resolver_id": r.id, "lookup": l, "done": s.done})
                    });
                    a.map(|a| (r.id.clone(), a))
                })
            })
            .collect();
        workers.into_iter().filter_map(|w| w.join().ok().flatten()).collect()
    });
    // The name each hostname finally answers for, as most resolvers saw it.
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    for h in cdn::CDNS.iter().flat_map(|c| c.hosts) {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for m in answers.values().flat_map(|a| a.values()).filter_map(|hs| hs.get(h.name)) {
            if let (Some(t), cdn::HostStatus::Ok) = (&m.target, m.status) {
                *counts.entry(t.as_str()).or_default() += 1;
            }
        }
        if let Some((t, _)) = counts.into_iter().max_by_key(|(_, n)| *n) {
            targets.insert(h.name.to_string(), t.to_string());
        }
    }
    // The references ask each CDN's name servers over plain DNS, so an encrypted-only run skips them.
    let refs = selected
        .iter()
        .filter(|_| plain)
        .find_map(|r| open_for_run(r, &planned_for(plan, &r.id), timeout, intercepted.contains(&r.id), plain))
        .map(|(mut ex, _)| cdn::references(ex.as_mut(), &targets, timeout, !intercepted.is_empty()))
        .unwrap_or_default();
    let ips: BTreeSet<String> = answers
        .values()
        .flat_map(|c| c.values().flat_map(|h| h.values().flat_map(|x| x.ips.iter().cloned())))
        .chain(refs.values().flat_map(|r| r.ips.iter().cloned()))
        .collect();
    // Handshakes land from several threads; batch them into an update every 60 ms or so, each
    // carrying only what changed.
    let pending: Mutex<(BTreeMap<String, f64>, Vec<String>, Instant)> = Mutex::new((BTreeMap::new(), Vec::new(), Instant::now()));
    let edges = cdn::time_edges(&ips, 443, &|t| {
        let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ms) = t.ms {
            let b = p.0.entry(t.ip.to_string()).or_insert(ms);
            *b = b.min(ms);
        }
        if t.silent {
            p.1.push(t.ip.to_string());
        }
        if t.done < t.total && p.2.elapsed() < Duration::from_millis(60) {
            return;
        }
        let (best, silent) = (std::mem::take(&mut p.0), std::mem::take(&mut p.1));
        p.2 = Instant::now();
        h.publish(|s| {
            let tm = s.cdn_timing.get_or_insert_with(|| CdnTiming {
                timed: 0,
                total: t.total,
                edges: ips.len() as u32,
                best: BTreeMap::new(),
                silent: BTreeSet::new(),
            });
            // The probe threads can report out of order; keep the furthest.
            if tm.timed < t.done {
                (tm.timed, tm.total) = (t.done, t.total);
            }
            for (ip, ms) in &best {
                let b = tm.best.entry(ip.clone()).or_insert(*ms);
                *b = b.min(*ms);
            }
            tm.silent.extend(silent.iter().cloned());
            json!({"type": "cdn_timing", "timing": {"timed": tm.timed, "total": tm.total, "edges": tm.edges}, "best": best, "silent": silent})
        });
    });
    cdn::mark_unreachable(&mut answers, &edges);
    let noise = cdn::noise_floor(&edges);
    cdn::score(answers, refs, edges, noise)
}

/// Name the network behind each public hop of the path check's routes.
fn name_route_hops(h: &RunHandle, deps: &Deps) {
    let ips: BTreeSet<IpAddr> = h.with(|s| {
        s.routes
            .values()
            .flat_map(|t| t["hops"].as_array().cloned().unwrap_or_default())
            .filter(|hop| hop["private"] == false)
            .flat_map(|hop| hop["addrs"].as_array().cloned().unwrap_or_default())
            .filter_map(|a| a.as_str()?.parse().ok())
            .collect()
    });
    if ips.is_empty() {
        return;
    }
    let intel = deps.intel.clone();
    let owners: BTreeMap<String, Value> = deps.rt.block_on(async move {
        use futures_util::StreamExt;
        futures_util::stream::iter(ips.into_iter().map(|ip| {
            let intel = intel.clone();
            async move { (ip.to_string(), intel.asn_of(ip).await) }
        }))
        .buffer_unordered(8)
        .collect()
        .await
    });
    h.publish(|s| {
        for t in s.routes.values_mut() {
            for hop in t["hops"].as_array_mut().into_iter().flatten() {
                let Some(o) = hop["addrs"].get(0).and_then(Value::as_str).and_then(|a| owners.get(a)) else { continue };
                hop["asn"] = o["asn"].clone();
                hop["holder"] = o["holder"].clone();
            }
        }
        json!({"type": "routes", "routes": s.routes})
    });
    // The named routes are the path check's payoff on screen; hold them a moment before the next phase takes over.
    std::thread::sleep(Duration::from_millis(1500));
}

/// Name the network behind each CDN edge, six at a time, publishing each as it lands with a count for the live view.
async fn name_edges(h: &RunHandle, deps: &Deps) -> Vec<(String, Value)> {
    use futures_util::StreamExt;
    let Some(ips) = h.with(|s| s.cdn.as_ref().map(|c| c.edges.keys().cloned().collect::<Vec<_>>())) else { return vec![] };
    let total = ips.len() as u32;
    h.with(|s| s.cdn_naming = Some(CdnNaming { done: 0, total, latest: None }));
    let intel = deps.intel.clone();
    let client_asn = deps.env.pointer("/vantage/network/asn").and_then(Value::as_u64);
    futures_util::stream::iter(ips.into_iter().map(|ip| {
        let intel = intel.clone();
        async move {
            let v = match ip.parse::<IpAddr>() {
                Ok(a) => intel.asn_of(a).await,
                Err(_) => Value::Null,
            };
            (ip, v)
        }
    }))
    .buffer_unordered(6)
    .inspect(|(ip, v)| {
        let asn = v["asn"].as_u64();
        let on_net = client_asn.is_some() && asn == client_asn;
        h.publish(|s| {
            let n = s.cdn_naming.get_or_insert(CdnNaming { done: 0, total, latest: None });
            n.done += 1;
            n.latest = Some(ip.clone());
            json!({"type": "cdn_owner", "ip": ip, "asn": asn, "holder": v["holder"], "on_net": on_net, "done": n.done, "total": n.total})
        });
    })
    .collect()
    .await
}

/// Fold the named edges into the CDN report and settle each resolver's basis, which needs the intel egress.
fn finish_cdn(h: &RunHandle, deps: &Deps, owners: Vec<(String, Value)>) {
    if h.with(|s| s.cdn.is_none()) {
        return;
    }
    let client_asn = deps.env.pointer("/vantage/network/asn").and_then(Value::as_u64);
    let client_v4: Option<std::net::Ipv4Addr> = deps.env.pointer("/vantage/ipv4").and_then(Value::as_str).and_then(|s| s.parse().ok());
    h.publish(|s| {
        let RunState { cdn, probes, intel, .. } = s;
        if let Some(c) = cdn.as_mut() {
            for (ip, v) in owners {
                if let Some(e) = c.edges.get_mut(&ip) {
                    e.asn = v["asn"].as_u64();
                    e.holder = v["holder"].as_str().map(str::to_string);
                    e.on_net = client_asn.is_some() && e.asn == client_asn;
                }
            }
            for (id, r) in c.resolvers.iter_mut() {
                let egress_asn = intel.get(id).and_then(|v| v.pointer("/egress/asn")).and_then(Value::as_u64);
                r.ecs = probes.get(id).and_then(|p| p.ecs.clone());
                r.ecs_akamai = probes.get(id).and_then(|p| p.ecs_akamai.clone());
                r.ecs_is_client = r.ecs.as_deref().and_then(|e| ecs_contains(e, client_v4));
                r.basis = if client_asn.is_some() && egress_asn == client_asn {
                    "on_net"
                } else if r.ecs_is_client == Some(false) {
                    "ecs_substitute"
                } else if r.ecs.is_some() {
                    "ecs"
                } else if probes.contains_key(id) {
                    "resolver_location"
                } else {
                    "unknown"
                }
                .into();
            }
        }
        json!({"type": "cdn", "cdn": cdn})
    });
}

/// Does an ECS value like "203.0.113.0/24" cover the client's public IPv4 address?
fn ecs_contains(ecs: &str, client: Option<std::net::Ipv4Addr>) -> Option<bool> {
    let client = client?;
    let (net, len) = ecs.split_once('/')?;
    let net: std::net::Ipv4Addr = net.parse().ok()?;
    let len: u32 = len.parse().ok().filter(|l| (1..=32).contains(l))?;
    let mask = u32::MAX << (32 - len);
    Some(u32::from(net) & mask == u32::from(client) & mask)
}

/// Compare egress addresses (where each resolver's lookups reach authoritative servers
/// from) with the system resolver's. One matching operator means the system resolver
/// forwards there. Several unrelated operators sharing one egress means something on this
/// network is redirecting port 53, unless the port-53 check showed DNS reaching resolvers
/// directly. With no exact match, fall back to comparing egress networks.
fn explain_egress(h: &RunHandle) {
    let (sys, others, port53_direct) = h.with(|s| {
        // (address, first egress) for every system resolver that has an egress.
        let sys: Vec<(String, String)> = s
            .resolvers
            .iter()
            .filter(|r| r.group == "system")
            .filter_map(|r| {
                let egress = s.probes.get(&r.id)?.egress.first()?.clone();
                Some((r.ipv4.first().or(r.ipv6.first()).cloned().unwrap_or_default(), egress))
            })
            .collect();
        // (provider, label, first egress) for every other resolver.
        let others: Vec<(String, String, Option<String>)> = other_operators(&s.resolvers)
            .map(|r| (r.provider.clone(), r.label(), s.probes.get(&r.id).and_then(|p| p.egress.first().cloned())))
            .collect();
        (sys, others, s.env.pointer("/interception/verdict").and_then(Value::as_str) == Some("direct"))
    });
    if sys.is_empty() {
        return;
    }
    let groups = egress_matches(&sys, &others);
    if groups.is_empty() {
        return infer_forwarder(h);
    }
    for (egress, sys_ips, hits) in groups {
        let providers: BTreeSet<&str> = hits.iter().map(|(p, _)| p.as_str()).collect();
        let names = list(&hits.iter().map(|(_, l)| l.clone()).collect::<Vec<_>>());
        let (res, sys_ip, verb) =
            if sys_ips.len() > 1 { ("resolvers", list(&sys_ips), "appear") } else { ("resolver", list(&sys_ips), "appears") };
        match providers.len() {
            1 => h.note(
                "info",
                format!(
                    "Your system {res} ({sys_ip}) {verb} to forward to {}: lookups through either one reached authoritative servers from the same {0} address, {egress}.",
                    providers.first().unwrap()
                ),
                None,
            ),
            _ if port53_direct => h.note(
                "info",
                format!(
                    "Lookups through {names} reached authoritative servers from {egress}, the same address as your system {res} ({sys_ip}). The port-53 check found DNS reaching resolvers directly, so they probably share an upstream or infrastructure."
                ),
                None,
            ),
            _ => h.note(
                "warn",
                format!(
                    "Lookups sent to {names} reached authoritative servers from {egress}, the same address as your system {res} ({sys_ip}). Separate operators don't share a recursive address, so something on this network is probably redirecting port 53 to one resolver: these results may describe that resolver, not the services named."
                ),
                None,
            ),
        }
    }
}

/// (egress, system resolver addresses behind it, matching (provider, label) pairs).
type EgressMatch = (String, Vec<String>, Vec<(String, String)>);

/// For each distinct system egress address that another operator also egressed from: the egress, the system
/// resolver addresses behind it, and the matching (provider, label) pairs.
fn egress_matches(sys: &[(String, String)], others: &[(String, String, Option<String>)]) -> Vec<EgressMatch> {
    let mut egresses: Vec<&String> = Vec::new();
    for (_, e) in sys {
        if !egresses.contains(&e) {
            egresses.push(e);
        }
    }
    egresses
        .into_iter()
        .filter_map(|egress| {
            let hits: Vec<(String, String)> =
                others.iter().filter(|(_, _, e)| e.as_deref() == Some(egress.as_str())).map(|(p, l, _)| (p.clone(), l.clone())).collect();
            let ips = sys.iter().filter(|(_, e)| e == egress).map(|(ip, _)| ip.clone()).collect();
            (!hits.is_empty()).then(|| (egress.clone(), ips, hits))
        })
        .collect()
}

/// Resolvers other than the system resolver. An entry for the system resolver's own
/// address (a custom "Pi-hole" entry, say) is the same server, not another operator.
fn other_operators(resolvers: &[Resolver]) -> impl Iterator<Item = &Resolver> {
    let system: Vec<&String> = resolvers.iter().filter(|r| r.group == "system").flat_map(|r| r.ipv4.iter().chain(&r.ipv6)).collect();
    resolvers.iter().filter(move |r| r.group != "system" && !r.ipv4.iter().chain(&r.ipv6).any(|ip| system.contains(&ip)))
}

/// "A", "A and B", "A, B and C".
fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// When egress addresses differ (IPv4 vs IPv6, several nodes), the egress network can
/// still show where the system resolver forwards: one public operator egressing from
/// the same AS (and not the client's own ISP) is a strong hint.
fn infer_forwarder(h: &RunHandle) {
    let (sys_asn, sys_net, client_asn, others) = h.with(|s| {
        let asn = |id: &str| s.intel.get(id).and_then(|v| v.pointer("/egress/asn")).and_then(Value::as_u64);
        let system = s.resolvers.iter().find(|r| r.group == "system" && asn(&r.id).is_some());
        let sys = system.and_then(|r| asn(&r.id));
        // "AS2495 (Kansas Research and Education Network)" when the name is known: PeeringDB's, else the registry's
        // without its "KANREN - " prefix.
        let holder = system.and_then(|r| {
            let egress = s.intel.get(&r.id)?.get("egress")?;
            let name = egress
                .get("brand")
                .and_then(Value::as_str)
                .or_else(|| egress.get("holder")?.as_str().map(crate::netmap::attr::short_holder));
            name.map(str::to_owned)
        });
        let net = sys.map(|a| holder.map_or_else(|| format!("AS{a}"), |h| format!("AS{a} ({h})")));
        let client = s.env.pointer("/vantage/network/asn").and_then(Value::as_u64);
        let others: Vec<(String, Option<u64>)> = other_operators(&s.resolvers).map(|r| (r.provider.clone(), asn(&r.id))).collect();
        (sys, net, client, others)
    });
    let (Some(sys), Some(net)) = (sys_asn, sys_net) else { return };
    if Some(sys) == client_asn {
        h.note(
            "info",
            format!("Your system resolver reaches authoritative servers from your own ISP's network, {net}, so it is probably your ISP's resolver or recurses on its own."),
            None,
        );
        return;
    }
    let providers: BTreeSet<String> = others.into_iter().filter(|(_, a)| *a == Some(sys)).map(|(p, _)| p).collect();
    if providers.len() == 1 {
        h.note(
            "info",
            format!(
                "Your system resolver appears to forward to {}: lookups through either one reach authoritative servers from the same network, {net}.",
                providers.first().unwrap()
            ),
            None,
        );
    }
}

/// What each test counts for in the overall latency. Cached answers are most of what people get; uncached lookups
/// (cache misses) are the delays they notice; TLD lookups (NXDOMAIN) are a small share of real traffic, so they count
/// least. The UI mirrors this.
pub(crate) const TEST_WEIGHTS: [(&str, f64); 3] = [("cached", 0.50), ("uncached", 0.40), ("tld", 0.10)];

/// One test's cost: its capped mean (each answer capped at [`stats::CAP_MEDIANS`] times the median), so
/// one straggler cannot move it. Tail and jitter stay visible as the p95 and Jitter columns; they are not folded in.
fn cost(s: &stats::Summary) -> Option<f64> {
    s.wmean.is_finite().then_some(s.wmean)
}

/// The speed score the fastest pick ranks by, in ms: each test's cost ([`cost`]), weighted by [`TEST_WEIGHTS`], plus
/// what its timeouts and failed answers cost on average ([`TIMEOUT_COST_MS`] for each one, each test's share weighted alike). A limited test
/// is left out of both.
pub(crate) fn composite(t: &TargetInfo) -> Option<f64> {
    score(&t.stats, &TEST_WEIGHTS)
}

/// [`composite`] of a target in a stored run, from its `stats`.
pub fn stored_composite(stats: &Value) -> Option<f64> {
    score(&serde_json::from_value(stats.clone()).ok()?, &TEST_WEIGHTS)
}

/// The weights of the fresh-lookups half: only the uncached and TLD tests, which a cache cannot answer. The UI mirrors this.
pub(crate) const FRESH_WEIGHTS: [(&str, f64); 2] = [("uncached", 0.8), ("tld", 0.2)];

/// The speed score over the fresh lookups only ([`FRESH_WEIGHTS`]).
pub fn fresh(t: &TargetInfo) -> Option<f64> {
    score(&t.stats, &FRESH_WEIGHTS)
}

/// [`composite`] over the given weights: tests not named are left out of the mean and of the failure cost.
fn score(stats: &BTreeMap<String, stats::Summary>, weights: &[(&str, f64)]) -> Option<f64> {
    let (mut sum, mut w) = (0.0, 0.0);
    for (k, wt) in weights.iter().copied() {
        if let Some(v) = stats.get(k).filter(|s| !s.limited).and_then(cost) {
            sum += v * wt;
            w += wt;
        }
    }
    (w > 0.0).then(|| sum / w + failure_cost_of(stats, weights))
}

/// The average wait timeouts and failed answers add to each lookup: each test's share of queries that timed out or
/// failed, times [`TIMEOUT_COST_MS`], weighted like the test itself in `weights`, so a timeout costs what its kind of
/// lookup is worth in the mix.
fn failure_cost_of(stats: &BTreeMap<String, stats::Summary>, weights: &[(&str, f64)]) -> f64 {
    let (mut sum, mut w) = (0.0, 0.0);
    for (k, wt) in weights.iter().copied() {
        if let Some(s) = stats.get(k).filter(|s| !s.limited && s.sent > 0 && wt > 0.0) {
            sum += wt * (s.timeouts + s.failures) as f64 / s.sent as f64;
            w += wt;
        }
    }
    if w > 0.0 { TIMEOUT_COST_MS * sum / w } else { 0.0 }
}

pub(crate) fn success(t: &TargetInfo) -> f64 {
    let (ok, sent) = t.stats.values().filter(|s| !s.limited).fold((0u32, 0u32), |(o, n), s| (o + s.ok, n + s.sent));
    if sent == 0 { 0.0 } else { ok as f64 / sent as f64 }
}

/// A target's CDN penalty (its resolver's median extra round trip to CDN edges), if mapped.
pub fn cdn_penalty(s: &RunState, t: &TargetInfo) -> Option<f64> {
    s.cdn.as_ref()?.resolvers.get(&t.resolver_id)?.penalty_ms
}

/// A local forwarder (dnsmasq, Pi-hole, the gateway's DNS proxy) among the resolvers this computer is set
/// to use or that were added by hand. It is measured and ranked as a reference line but never named the best pick: it isn't an
/// alternative to choose, its cache answers from your own network, and what you choose is what it forwards to.
/// An ISP's resolver is no forwarder of this kind and competes like any other.
pub fn is_baseline(s: &RunState, t: &TargetInfo) -> bool {
    s.resolvers.iter().find(|r| r.id == t.resolver_id).is_some_and(|r| r.forwarder.is_some())
}

/// Whether the target's resolver is one this computer is set to use (the system resolver).
pub fn is_system(s: &RunState, t: &TargetInfo) -> bool {
    s.resolvers.iter().find(|r| r.id == t.resolver_id).is_some_and(|r| r.group == "system")
}

/// Whether a device on this network answered for every resolver that was measured, so the run says nothing about them.
pub fn all_intercepted(s: &RunState) -> bool {
    let measured: BTreeSet<u16> = s.samples.iter().map(|x| x.t).collect();
    let mut candidates = measured.iter().map(|t| &s.targets[*t as usize]).filter(|t| !is_baseline(s, t)).peekable();
    candidates.peek().is_some() && candidates.all(|t| t.intercepted)
}

/// One target in ranking order.
pub struct Ranked<'a> {
    pub target: &'a TargetInfo,
    pub composite: Option<f64>,
    pub success: f64,
}

impl Ranked<'_> {
    /// Reliable, not intercepted, and with a speed score.
    pub fn eligible(&self) -> bool {
        self.composite.is_some() && !self.target.intercepted && self.reliable()
    }

    /// Answered at least `RELIABLE` of its queries and wasn't dropped for timeouts.
    fn reliable(&self) -> bool {
        self.target.state != "dropped" && self.success >= RELIABLE
    }
}

/// Targets in speed-score order: reliable, unintercepted targets with a result first. CDN edges have a pick of
/// their own and don't move this order.
pub fn ranked(s: &RunState) -> Vec<Ranked<'_>> {
    let mut v: Vec<Ranked> = s.targets.iter().map(|t| Ranked { target: t, composite: composite(t), success: success(t) }).collect();
    let tier = |r: &Ranked| match (r.composite, r.target.intercepted, r.reliable()) {
        (None, _, _) => 3,
        (_, true, _) => 2,
        (_, _, false) => 1,
        _ => 0,
    };
    let key = |r: &Ranked| r.composite.unwrap_or(f64::MAX);
    v.sort_by(|a, b| tier(a).cmp(&tier(b)).then(key(a).total_cmp(&key(b))));
    v
}

/// A forwarder cannot answer the uncached and TLD tests from its cache, so its times on them are its upstream's plus the hop to it.
/// When it still beats every pick there, by more than this run's variation, the resolver it forwards to now is faster than any tested.
pub struct UpstreamAhead<'a> {
    pub forwarder: &'a TargetInfo,
    pub forwarder_ms: f64,
    pub pick: &'a TargetInfo,
    pub pick_ms: f64,
}

/// The forwarder and the best pick on the fresh half, when the forwarder is ahead by at least 0.05 ms and not tied with it.
pub fn upstream_ahead(s: &RunState) -> Option<UpstreamAhead<'_>> {
    let rows = ranked(s);
    let mut seen = BTreeSet::new();
    let pick = rows
        .iter()
        .filter(|r| r.eligible() && !is_baseline(s, r.target) && seen.insert(r.target.resolver_id.as_str()))
        .filter_map(|r| Some((r.target, fresh(r.target)?, r.composite?)))
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))?;
    let forwarder = rows
        .iter()
        .filter(|r| r.eligible() && is_baseline(s, r.target))
        .filter_map(|r| Some((r.target, fresh(r.target)?, r.composite?)))
        .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))?;
    (pick.1 - forwarder.1 >= 0.05 && !tied_on(s, forwarder.0, pick.0, &FRESH_WEIGHTS)).then_some(UpstreamAhead {
        forwarder: forwarder.0,
        forwarder_ms: forwarder.1,
        pick: pick.0,
        pick_ms: pick.1,
    })
}

/// Whether `behind` trails `ahead` by less than this run can tell apart: both speed scores redrawn 2,000 times from the
/// same rounds (targets are interleaved round by round, so one round's answers share the network's conditions), with
/// timeouts, failed answers and other errors drawn as such, and the 95% interval of the difference reaches zero.
/// Mirrors `tiedWith` in the UI step for step, seed included, so the run list and the verdict agree.
pub fn tied(s: &RunState, ahead: &TargetInfo, behind: &TargetInfo) -> bool {
    tied_on(s, ahead, behind, &TEST_WEIGHTS)
}

/// One query's result as a redraw counts it.
#[derive(Clone, Copy)]
enum Cell {
    Ok(f64),
    Timeout,
    Fail,
    Other,
}

/// [`tied`] judged on the speed score over `weights`.
pub(crate) fn tied_on(s: &RunState, ahead: &TargetInfo, behind: &TargetInfo, weights: &[(&str, f64)]) -> bool {
    // Each target's results by round.
    type ByRound = BTreeMap<u32, Vec<Cell>>;
    let collect = |t: &TargetInfo, k: TestKind| -> ByRound {
        let mut m = ByRound::new();
        // A limited test draws nothing and is left out.
        if t.stats.get(k.key()).is_some_and(|s| s.limited) {
            return m;
        }
        for x in s.samples.iter().filter(|x| x.t as usize == t.idx && x.k == k && x.o != Outcome::FromCache && !x.x) {
            let c = match x.o {
                Outcome::Ok => Cell::Ok(x.us as f64 / 1000.0),
                Outcome::Timeout => Cell::Timeout,
                o if o.costs() => Cell::Fail,
                _ => Cell::Other,
            };
            m.entry(x.i).or_default().push(c);
        }
        m
    };
    // Per test, in the fixed order: the rounds either target has (ascending), and each target's results.
    let tests: Vec<(&'static str, Vec<u32>, [ByRound; 2])> = TestKind::ALL
        .iter()
        .map(|&k| {
            let sides = [collect(ahead, k), collect(behind, k)];
            let rounds: BTreeSet<u32> = sides.iter().flat_map(|m| m.keys().copied()).collect();
            (k.key(), rounds.into_iter().collect(), sides)
        })
        .collect();
    let mut rand = Mulberry32(fnv1a(&format!("{}:{}:{}", s.id, ahead.idx, behind.idx)));
    let mut redraw = || {
        let mut st = [BTreeMap::new(), BTreeMap::new()];
        for (k, rounds, sides) in &tests {
            if rounds.is_empty() {
                continue;
            }
            let (mut out, mut sent, mut to, mut fail) = ([Vec::new(), Vec::new()], [0u32; 2], [0u32; 2], [0u32; 2]);
            for _ in 0..rounds.len() {
                let r = rounds[(rand.next() * rounds.len() as f64).floor() as usize];
                for (i, side) in sides.iter().enumerate() {
                    for c in side.get(&r).into_iter().flatten() {
                        sent[i] += 1;
                        match c {
                            Cell::Ok(ms) => out[i].push(*ms),
                            Cell::Timeout => to[i] += 1,
                            Cell::Fail => fail[i] += 1,
                            Cell::Other => {}
                        }
                    }
                }
            }
            for i in 0..2 {
                if sent[i] > 0 {
                    st[i].insert(k.to_string(), stats::summarize(&mut out[i], sent[i], to[i], 0, fail[i]));
                }
            }
        }
        (score(&st[0], weights), score(&st[1], weights))
    };
    let mut diffs = Vec::new();
    for _ in 0..TIE_REDRAWS {
        if let (Some(x), Some(y)) = redraw() {
            diffs.push(y - x);
        }
    }
    if diffs.len() < TIE_REDRAWS / 2 {
        return false;
    }
    diffs.sort_by(|a, b| a.total_cmp(b));
    stats::quantile(&diffs, 0.025) <= 0.0
}

/// How many times [`tied`] redraws the rounds. It needs at least half of them to give a score for both.
const TIE_REDRAWS: usize = 2000;

/// The UI's seeded generator (mulberry32), so the same run always gives the same answer in both.
struct Mulberry32(u32);

impl Mulberry32 {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        (t ^ (t >> 14)) as f64 / 4_294_967_296.0
    }
}

/// FNV-1a over UTF-16 code units, as the UI's `hash`.
fn fnv1a(s: &str) -> u32 {
    s.encode_utf16().fold(2_166_136_261u32, |h, c| (h ^ c as u32).wrapping_mul(16_777_619))
}

/// Small summary stored alongside each run for the history list and the CLI.
pub fn summary(s: &RunState) -> Value {
    if let Some(e) = &s.extended {
        return crate::extended::summary(s, e);
    }
    // The fastest pick, and the next resolver when this run can't tell the two apart.
    let label = |t: &TargetInfo| format!("{} {}", t.provider, t.variant).trim().to_string();
    let picks: Vec<Ranked> = ranked(s).into_iter().filter(|r| r.eligible() && !is_baseline(s, r.target)).collect();
    let best = picks.first().map(|r| {
        // Every runner-up the run can't separate from the best, one per provider in rank order, up to the first that it can.
        // Within 0.05 ms is level before any redrawing, as the verdict has it.
        let level = |n: &Ranked| matches!((n.composite, r.composite), (Some(a), Some(b)) if a - b < 0.05);
        let mut seen = BTreeSet::from([r.target.provider.as_str()]);
        let mut names = Vec::new();
        for n in picks.iter().filter(|n| seen.insert(n.target.provider.as_str())) {
            if !(level(n) || tied(s, r.target, n.target)) {
                break;
            }
            names.push(label(n.target));
        }
        let tied_with = (!names.is_empty()).then(|| names.join(" or "));
        json!({
            "resolver_id": r.target.resolver_id, "label": label(r.target),
            "transport": r.target.transport, "composite_ms": r.composite,
            "cdn_penalty_ms": cdn_penalty(s, r.target), "success": r.success, "tied_with": tied_with,
        })
    });
    json!({
        "best": best,
        "resolvers": s.resolvers.len(),
        "targets": s.targets.len(),
        "queries": s.samples.len(),
        "tests": s.config.tests,
        "transports": s.config.transports,
        "vantage": s.env.pointer("/vantage/network/holder"),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn post_quantum_tls_is_judged_from_the_handshakes() {
        use probes::Status::{Fail, Pass, Unknown};
        let hs = |kx: &str| net::TlsInfo { version: "TLS 1.3".into(), kx: kx.into(), pq: kx.contains("MLKEM") };
        let c = pq_tls_check(&[]);
        assert_eq!((c.status, c.value.as_str()), (Unknown, "Untested"));
        let c = pq_tls_check(&[("DoT", hs("X25519MLKEM768")), ("DoH", hs("X25519MLKEM768"))]);
        assert_eq!((c.status, c.present, c.value.as_str()), (Pass, Some(true), "Yes"));
        assert_eq!(c.evidence, "DoT: TLS 1.3 X25519MLKEM768 · DoH: TLS 1.3 X25519MLKEM768");
        let c = pq_tls_check(&[("DoT", hs("X25519")), ("DoH", hs("X25519MLKEM768"))]);
        assert_eq!((c.status, c.value.as_str()), (Pass, "Partly"));
        let c = pq_tls_check(&[("DoT", hs("secp256r1"))]);
        assert_eq!((c.status, c.present, c.value.as_str()), (Fail, Some(false), "Classical"));
    }

    #[test]
    fn an_encrypted_only_run_never_opens_plain_dns() {
        let r = Resolver::custom("192.0.2.53".parse().unwrap(), None, None, None);
        let t = Duration::from_millis(200);
        assert!(open_for_run(&r, &[], t, false, false).is_none());
        assert_eq!(open_for_run(&r, &[], t, false, true).map(|(_, via)| via), Some("UDP"));
    }

    #[test]
    fn ecs_coverage() {
        let me: std::net::Ipv4Addr = "203.0.113.124".parse().unwrap();
        assert_eq!(ecs_contains("203.0.113.0/24", Some(me)), Some(true));
        assert_eq!(ecs_contains("223.165.96.0/24", Some(me)), Some(false));
        assert_eq!(ecs_contains("203.0.113.0/0", Some(me)), None);
        assert_eq!(ecs_contains("203.0.113.0/24", None), None);
    }

    #[test]
    fn system_aliases_are_not_other_operators() {
        let pihole: std::net::IpAddr = "192.168.1.53".parse().unwrap();
        let mut all = crate::catalog::system_entries(&[pihole]);
        all.push(Resolver::custom(pihole, Some("Pi Hole".into()), None, None));
        all.extend(crate::catalog::builtin().into_iter().filter(|r| r.id == "quad9"));
        let ids: Vec<&str> = other_operators(&all).map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["quad9"]);
        assert_eq!(list(&["A".into(), "B".into(), "C".into()]), "A, B and C");
        assert_eq!(list(&["A".into()]), "A");
    }

    #[test]
    fn cost_is_the_winsorised_mean_and_cached_weighs_most() {
        let r = crate::catalog::by_id("cloudflare");
        let mk = |w: f64| {
            let mut t = TargetInfo::new(&r, Transport::Udp, false, r.primary(false).unwrap());
            for k in ["cached", "uncached", "tld"] {
                t.stats.insert(k.into(), stats::Summary { wmean: w, ..Default::default() });
            }
            t
        };
        assert!((TEST_WEIGHTS.iter().map(|(_, w)| w).sum::<f64>() - 1.0).abs() < 1e-9);
        // 29 answers near 15 ms and one of 1830 ms: the straggler counts as four medians, moving the score by under 2 ms.
        let mut v: Vec<f64> = (0..29).map(|i| 14.0 + i as f64 / 14.0).collect();
        v.push(1830.0);
        let sum = stats::summarize(&mut v, 30, 0, 0, 0);
        let mut t = mk(0.0);
        for k in ["cached", "uncached", "tld"] {
            t.stats.insert(k.into(), sum.clone());
        }
        let capped = v.iter().map(|x| x.min(stats::CAP_MEDIANS * sum.p50)).sum::<f64>() / 30.0;
        assert!((composite(&t).unwrap() - capped).abs() < 1e-9 && (composite(&t).unwrap() - 15.0).abs() < 2.0);
        // Cached answers weigh most, then uncached, then TLD.
        let with = |k: &str, w: f64| {
            let mut t = mk(10.0);
            t.stats.insert(k.into(), stats::Summary { wmean: w, ..Default::default() });
            composite(&t).unwrap()
        };
        let (cached_slow, uncached_slow, tld_slow) = (with("cached", 20.0), with("uncached", 20.0), with("tld", 20.0));
        assert!(cached_slow > uncached_slow && uncached_slow > tld_slow, "{cached_slow} {uncached_slow} {tld_slow}");
        assert!((cached_slow - 15.0).abs() < 1e-9 && (uncached_slow - 14.0).abs() < 1e-9 && (tld_slow - 11.0).abs() < 1e-9);
        // A test with no answers is left out rather than counted as zero.
        let mut none = mk(12.0);
        none.stats.insert("tld".into(), stats::Summary { wmean: f64::NAN, ..Default::default() });
        assert!((composite(&none).unwrap() - 12.0).abs() < 1e-9);
    }

    #[test]
    fn timeouts_cost_a_retry_in_the_composite() {
        let r = crate::catalog::by_id("cloudflare");
        let mut t = TargetInfo::new(&r, Transport::Udp, false, r.primary(false).unwrap());
        for k in ["cached", "uncached", "tld"] {
            t.stats.insert(k.into(), stats::Summary { sent: 100, wmean: 10.0, ..Default::default() });
        }
        assert!((composite(&t).unwrap() - 10.0).abs() < 1e-9);
        // 3 uncached timeouts in 100: 3% of uncached lookups wait a second more, 30 ms on each, and uncached is 40% of
        // the mix: 12 ms on average.
        t.stats.get_mut("uncached").unwrap().timeouts = 3;
        assert!((composite(&t).unwrap() - 22.0).abs() < 1e-9);
        // The same three on the TLD test, 10% of the mix, cost a quarter as much.
        t.stats.get_mut("uncached").unwrap().timeouts = 0;
        t.stats.get_mut("tld").unwrap().timeouts = 3;
        assert!((composite(&t).unwrap() - 13.0).abs() < 1e-9);
        assert_eq!(failure_cost_of(&TargetInfo::new(&r, Transport::Udp, false, r.primary(false).unwrap()).stats, &TEST_WEIGHTS), 0.0);
    }

    #[test]
    fn answers_from_a_cache_are_left_out_of_uncached() {
        let zones: Vec<String> = vec!["a.test".into(), "b.test".into()];
        let smp =
            |t: u16, i: u32, d: Option<u32>| Sample { t, k: TestKind::Uncached, i, us: 9_000, o: Outcome::Ok, at: 0, h: 0, d, x: false };
        let mut v = vec![
            // Target 0: zone a (even rounds) at 300, then one answer at 120; zone b (odd rounds) at 60 throughout.
            smp(0, 0, Some(300)),
            smp(0, 2, Some(299)),
            smp(0, 4, Some(120)),
            smp(0, 1, Some(60)),
            smp(0, 3, Some(60)),
            // Target 1 caps TTLs at 100: always the same, never marked.
            smp(1, 0, Some(100)),
            smp(1, 2, Some(100)),
            // A negative answer has no TTL and is left alone.
            Sample { o: Outcome::Nxdomain, ..smp(1, 4, None) },
        ];
        let (changed, flagged) = mark_cached_answers(&mut v, &zones);
        assert_eq!(changed.len(), 1);
        assert_eq!(flagged, vec![(0, 5, 1)]);
        assert_eq!(v[2].o, Outcome::FromCache);
        assert!(v.iter().enumerate().all(|(n, x)| n == 2 || x.o != Outcome::FromCache));
    }

    /// A finished run with the given resolvers (one UDP target each) and samples `(target, test, round, outcome, at ms)`.
    fn run_with(ids: &[&str], samples: &[(u16, TestKind, u32, Outcome, u32)]) -> RunState {
        let resolvers: Vec<Resolver> = ids.iter().map(|id| crate::catalog::by_id(id)).collect();
        let targets = resolvers
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mut t = TargetInfo::new(r, Transport::Udp, false, r.primary(false).unwrap());
                t.idx = i;
                t
            })
            .collect();
        RunState {
            id: "t".into(),
            started_at: 0,
            finished_at: None,
            status: "done".into(),
            phase: "done".into(),
            done: 0,
            total: 0,
            config: RunConfig::with_resolvers(vec![]),
            env: Value::Null,
            resolvers,
            targets,
            samples: samples.iter().map(|&(t, k, i, o, at)| Sample { t, k, i, us: 15_000, o, at, h: 0, d: None, x: false }).collect(),
            warm: vec![],
            probes: BTreeMap::new(),
            intel: BTreeMap::new(),
            live: BTreeMap::new(),
            notes: vec![],
            zones: vec![],
            cdn: None,
            cdn_lookups: BTreeMap::new(),
            cdn_timing: None,
            cdn_naming: None,
            link: None,
            paths: BTreeMap::new(),
            routes: BTreeMap::new(),
            rates: BTreeMap::new(),
            timings: vec![],
            extended: None,
            forwarders_checked: false,
            seq: 0,
        }
    }

    #[test]
    fn the_snapshot_and_text_events_carry_the_seq_in_order() {
        let (tx, _) = broadcast::channel(16);
        let h = RunHandle { id: "t".into(), cancel: AtomicBool::new(false), state: Mutex::new(run_with(&["google", "quad9"], &[])), tx };
        let (mut rx, snap) = h.subscribe();
        let state = h.state().clone();
        assert_eq!(serde_json::from_str::<Value>(&snap).unwrap(), json!({"type": "snapshot", "run": state, "seq": 0}));
        h.publish_text(|s, seq| {
            s.done = 3;
            format!(r#"{{"type":"x","seq":{seq}}}"#)
        });
        h.publish(|_| json!({"type": "y"}));
        let a: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        let b: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!((a, b), (json!({"type": "x", "seq": 1}), json!({"type": "y", "seq": 2})));
        assert_eq!(h.state().done, 3);
        let (_, snap) = h.subscribe();
        assert_eq!(serde_json::from_str::<Value>(&snap).unwrap()["seq"], 2);
    }

    #[test]
    fn the_peak_rate_is_the_busiest_second_per_resolver() {
        // Google: 50 queries in the first second (two targets of one resolver would add up) and a trickle after.
        let mut v: Vec<_> = (0..50).map(|i| (0u16, TestKind::Cached, i, Outcome::Ok, i * 19)).collect();
        v.extend((0..5).map(|i| (0u16, TestKind::Cached, 50 + i, Outcome::Ok, 3000 + i * 900)));
        v.extend((0..4).map(|i| (1u16, TestKind::Cached, i, Outcome::Ok, i * 1500)));
        let s = run_with(&["google", "quad9"], &v);
        let r = peak_rates(&s);
        assert_eq!((r["google"], r["quad9"]), (50.0, 1.0));
        // A window is one second: samples exactly 1000 ms apart are not in it together.
        let s = run_with(&["google"], &[(0, TestKind::Cached, 0, Outcome::Ok, 0), (0, TestKind::Cached, 1, Outcome::Ok, 1000)]);
        assert_eq!(peak_rates(&s)["google"], 1.0);
    }

    #[test]
    fn answering_then_stopping_is_a_stall() {
        let ok = |n: u32| (0..n).map(|i| (0u16, TestKind::Uncached, i, Outcome::Ok, i * 20)).collect::<Vec<_>>();
        let then = |mut v: Vec<(u16, TestKind, u32, Outcome, u32)>, o: Outcome, n: u32| {
            let from = v.len() as u32;
            v.extend((0..n).map(|i| (0u16, TestKind::Uncached, from + i, o, (from + i) * 20)));
            v
        };
        let stall = |v: Vec<(u16, TestKind, u32, Outcome, u32)>| stalls(&run_with(&["google"], &v));
        let a = stall(then(ok(12), Outcome::Timeout, 6));
        assert_eq!((a.len(), a[0].answered, a[0].stopped, a[0].how), (1, 12, 6, "stopped answering"));
        assert_eq!(stall(then(ok(12), Outcome::Refused, 7))[0].how, "began refusing queries");
        assert_eq!(stall(then(ok(12), Outcome::Servfail, 5))[0].how, "began returning SERVFAIL");
        assert_eq!(stall(then(ok(12), Outcome::Rcode, 5))[0].how, "began returning errors");
        // Not stalls: a short tail, too little before it, or a head that was already lossy.
        assert!(stall(then(ok(12), Outcome::Timeout, 4)).is_empty());
        assert!(stall(then(ok(4), Outcome::Timeout, 8)).is_empty());
        let mut lossy = then(ok(6), Outcome::Timeout, 3);
        lossy.extend((9..12).map(|i| (0u16, TestKind::Uncached, i, Outcome::Ok, i * 20)));
        assert!(stall(then(lossy, Outcome::Timeout, 6)).is_empty());
        // An NXDOMAIN or a slow answer is not a refusal to answer.
        assert!(stall(then(ok(12), Outcome::Nxdomain, 8)).is_empty());
    }

    #[test]
    fn a_tld_stall_is_limited_and_not_scored() {
        // Target 0: 10 answers then 20 refusals in `stalled`; 30 answers in the other two tests.
        let build = |stalled: TestKind| {
            let mut v = Vec::new();
            for k in [TestKind::Cached, TestKind::Uncached, TestKind::Tld] {
                for i in 0..30u32 {
                    let o = if k == stalled && i >= 10 { Outcome::Refused } else { Outcome::Ok };
                    v.push((0u16, k, i, o, i * 20));
                }
            }
            let mut s = run_with(&["google"], &v);
            for k in TestKind::ALL {
                let (ok, errors) = if k == stalled { (10, 20) } else { (30, 0) };
                let mut ms = vec![15.0; ok];
                s.targets[0].stats.insert(k.key().into(), stats::summarize(&mut ms, 30, 0, errors, 0));
            }
            mark_limited(&mut s, TestKind::Tld);
            s
        };
        let s = build(TestKind::Tld);
        assert!(s.targets[0].stats["tld"].limited);
        assert!(!s.targets[0].stats["cached"].limited && !s.targets[0].stats["uncached"].limited);
        let mut without = s.targets[0].stats.clone();
        without.remove("tld");
        assert_eq!(composite(&s.targets[0]), score(&without, &TEST_WEIGHTS));
        assert!(composite(&s.targets[0]).is_some());
        assert_eq!(success(&s.targets[0]), 1.0);
        let sel = s.resolvers.clone();
        assert!(load_notes(&s, &sel).iter().any(|(t, _)| t.contains("left out of its score")));
        // The same samples in Uncached stay a plain failure.
        let s = build(TestKind::Uncached);
        assert!(!s.targets[0].stats["uncached"].limited && !s.targets[0].stats["tld"].limited);
        assert!(success(&s.targets[0]) < RELIABLE);
        let sel = s.resolvers.clone();
        assert!(!load_notes(&s, &sel).iter().any(|(t, _)| t.contains("left out of its score")));
    }

    #[test]
    fn failed_answers_cost_like_timeouts() {
        let build = |bad: Outcome| {
            let v: Vec<_> = (0..30u32).map(|i| (0u16, TestKind::Cached, i, if i < 27 { Outcome::Ok } else { bad }, i * 20)).collect();
            let mut s = run_with(&["google"], &v);
            compute_stats_in(&mut s, TestKind::Cached);
            s
        };
        let s = build(Outcome::Refused);
        let sum = &s.targets[0].stats["cached"];
        assert_eq!((sum.sent, sum.failures, sum.errors), (30, 3, 3));
        assert!((composite(&s.targets[0]).unwrap() - (sum.wmean + 100.0)).abs() < 1.0);
        let s = build(Outcome::Blocked);
        let sum = &s.targets[0].stats["cached"];
        assert_eq!((sum.failures, sum.errors), (0, 3));
        assert!((composite(&s.targets[0]).unwrap() - sum.wmean).abs() < 1.0);
        assert_eq!(success(&s.targets[0]), 0.9);
    }

    #[test]
    fn a_blip_across_resolvers_is_excused() {
        let one = |t: u16, at: u32| {
            let mut v: Vec<_> = (0..29u32).map(|i| (t, TestKind::Cached, i, Outcome::Ok, i * 10)).collect();
            v.push((t, TestKind::Cached, 29, Outcome::Timeout, at));
            v
        };
        let excused = |s: &RunState| s.samples.iter().filter(|x| x.x).count();
        let mut v = one(0, 5000);
        v.extend(one(1, 5300));
        v.extend(one(2, 5900));
        let mut s = run_with(&["google", "quad9", "cloudflare"], &v);
        compute_stats_in(&mut s, TestKind::Cached);
        assert_eq!(excused(&s), 3);
        for t in &s.targets {
            let sum = &t.stats["cached"];
            assert_eq!((sum.sent, sum.timeouts), (29, 0));
            assert_eq!(failure_cost_of(&t.stats, &TEST_WEIGHTS), 0.0);
        }
        let sel = s.resolvers.clone();
        assert!(load_notes(&s, &sel).iter().any(|(t, _)| t.contains("excused")));
        // Two resolvers in the bucket and the third elsewhere: nothing excused.
        let mut v = one(0, 5000);
        v.extend(one(1, 5300));
        v.extend(one(2, 9000));
        let mut s = run_with(&["google", "quad9", "cloudflare"], &v);
        excuse_blips(&mut s);
        assert_eq!(excused(&s), 0);
        // Four transports of one resolver failing together are one resolver's limit, not a blip.
        let v: Vec<_> = (0..4u16).flat_map(|t| one(t, 5000 + t as u32 * 100)).collect();
        let mut s = run_with(&["google"], &v);
        s.targets = (0..4).map(|i| TargetInfo { idx: i, ..s.targets[0].clone() }).collect();
        excuse_blips(&mut s);
        assert_eq!(excused(&s), 0);
    }

    #[test]
    fn the_blip_bar_scales_with_the_resolvers_measuring() {
        // `n` resolvers each answer 5 queries; the first `failing` of them also time out inside one bucket.
        let excused = |n: u16, failing: u16| {
            let v: Vec<_> = (0..n)
                .flat_map(|t| {
                    let mut v: Vec<_> = (0..5u32).map(|i| (t, TestKind::Cached, i, Outcome::Ok, i * 10)).collect();
                    if t < failing {
                        v.push((t, TestKind::Cached, 5, Outcome::Timeout, 5000 + t as u32 * 100));
                    }
                    v
                })
                .collect::<Vec<_>>();
            let mut s = run_with(&["google"], &v);
            s.targets = (0..n as usize).map(|i| TargetInfo { idx: i, resolver_id: format!("r{i}"), ..s.targets[0].clone() }).collect();
            excuse_blips(&mut s);
            s.samples.iter().filter(|x| x.x).count()
        };
        assert_eq!((blip_need(4), blip_need(6), blip_need(7), blip_need(12)), (3, 3, 4, 6));
        assert_eq!(excused(4, 3), 3);
        assert_eq!(excused(6, 3), 3);
        assert_eq!(excused(12, 3), 0);
        assert_eq!(excused(12, 5), 0);
        assert_eq!(excused(12, 6), 6);
    }

    #[test]
    fn a_sample_is_stamped_when_it_was_sent() {
        crate::install_crypto_provider();
        let mut x = PaceStub { id: 0, delay: Duration::from_millis(300), timeout: true, sends: Arc::new(Mutex::new(Vec::new())) };
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let fresh = Fresh::defaults();
        let ctx = PhaseCtx {
            test: TestKind::Cached,
            samples: 1,
            cached: &["example.com".to_string()],
            fresh: &fresh,
            timeout: Duration::from_secs(1),
            t0: Instant::now(),
            cancel: &cancel,
            board: &solo_board(1),
            tx,
        };
        query_once(&mut x, 0, 0, &ctx, &mut 0);
        let s = rx.try_recv().unwrap();
        assert_eq!(s.o, Outcome::Timeout);
        assert!(s.at < 200, "at {}", s.at);
    }

    /// The handle of a run with the given resolvers and no samples.
    pub(crate) fn handle(ids: &[&str]) -> RunHandle {
        let (tx, _) = broadcast::channel(16);
        RunHandle { id: "t".into(), cancel: AtomicBool::new(false), state: Mutex::new(run_with(ids, &[])), tx }
    }

    #[test]
    fn a_run_that_could_not_be_saved_says_so() {
        let h = handle(&["google"]);
        store_run(&h, Box::new(|_| Ok(())));
        assert!(h.state().notes.is_empty());
        store_run(&h, Box::new(|_| Err("disk full".into())));
        let notes = h.state().notes.clone();
        assert_eq!((notes.len(), notes[0].level), (1, "warn"));
        assert_eq!(notes[0].text, "Recursa couldn't save this run (disk full). Export it if you want to keep it.");
        // A panic while saving is a failure to save too.
        store_run(&h, Box::new(|_| panic!("test")));
        assert_eq!(h.state().notes.len(), 2);
    }

    #[test]
    fn warm_up_sends_are_paced() {
        crate::install_crypto_provider();
        let (tx, _) = broadcast::channel(16);
        let h = RunHandle { id: "t".into(), cancel: AtomicBool::new(false), state: Mutex::new(run_with(&["google", "quad9"], &[])), tx };
        let sends = Arc::new(Mutex::new(Vec::new()));
        let mut xs: Vec<Option<Box<dyn Exchanger>>> = (0..2)
            .map(|id| {
                Some(Box::new(PaceStub { id, delay: Duration::from_millis(1), timeout: false, sends: sends.clone() }) as Box<dyn Exchanger>)
            })
            .collect();
        let cached: Vec<String> = (0..3).map(|i| format!("n{i}.example")).collect();
        let fresh = Fresh { zones: vec![], tlds: vec![] };
        let gap = Duration::from_millis(20);
        warm_up(Setup::new(&RunConfig::with_resolvers(vec![])), &h, &mut xs, Duration::from_secs(1), &cached, &fresh, gap);
        let mut at: Vec<Instant> = sends.lock().unwrap().iter().map(|s| s.1).collect();
        assert_eq!(at.len(), 6);
        at.sort();
        // Six sends through one pacer cannot span less than five gaps (less wake-up slack).
        let span = *at.last().unwrap() - at[0];
        assert!(span + Duration::from_millis(5) >= gap * 5, "span {span:?}");
    }

    /// A stream exchanger that answers, and says whether it had to re-send the query.
    struct RetryStub(PaceStub, bool);

    impl Exchanger for RetryStub {
        fn exchange(&mut self, query: &[u8], timeout: Duration) -> Result<net::Reply, XErr> {
            self.0.exchange(query, timeout)
        }
        fn retried(&self) -> bool {
            self.1
        }
    }

    #[test]
    fn a_retried_answer_is_left_out_unless_cached() {
        crate::install_crypto_provider();
        let outcome = |test: TestKind, retried: bool| {
            let stub = PaceStub { id: 0, delay: Duration::ZERO, timeout: false, sends: Arc::new(Mutex::new(Vec::new())) };
            let mut x = RetryStub(stub, retried);
            let (tx, rx) = mpsc::channel();
            let cancel = AtomicBool::new(false);
            let cached = vec!["example.com".to_string()];
            let fresh = Fresh::defaults();
            let ctx = PhaseCtx {
                test,
                samples: 1,
                cached: &cached,
                fresh: &fresh,
                timeout: Duration::from_secs(1),
                t0: Instant::now(),
                cancel: &cancel,
                board: &solo_board(1),
                tx,
            };
            query_once(&mut x, 0, 0, &ctx, &mut 0);
            rx.try_recv().unwrap().o
        };
        assert_eq!(outcome(TestKind::Uncached, true), Outcome::FromCache);
        // Only an answer that would have been timed is left out: this stub's TLD reply reads as a hijack either way.
        assert_eq!(outcome(TestKind::Tld, true), Outcome::Hijack);
        assert!(!Outcome::FromCache.costs());
        assert_eq!(outcome(TestKind::Cached, true), Outcome::Ok);
        assert_eq!(outcome(TestKind::Uncached, false), Outcome::Ok);
    }

    #[test]
    fn a_timeout_streak_is_dropped_only_when_it_is_the_resolvers_own() {
        // Ten answers, then six timeouts; `at` puts each target's streak in its own blip bucket or a shared one.
        let streak = |t: u16, k: TestKind, start: u32| {
            (0..16u32).map(move |i| (t, k, i, if i >= 10 { Outcome::Timeout } else { Outcome::Ok }, start + i * 100)).collect::<Vec<_>>()
        };
        // Three resolvers time out together: a network blip, so nobody is dropped or stopped.
        let v: Vec<_> = (0..3u16).flat_map(|t| streak(t, TestKind::Cached, 0)).collect();
        let mut s = run_with(&["google", "quad9", "cloudflare"], &v);
        assert_eq!(sort_drops(&mut s, TestKind::Cached, &[0, 1, 2]), (vec![], vec![]));
        // One resolver alone: dropped.
        let mut v = streak(0, TestKind::Cached, 0);
        v.extend((1..3u16).flat_map(|t| (0..16u32).map(move |i| (t, TestKind::Cached, i, Outcome::Ok, i * 100))));
        let mut s = run_with(&["google", "quad9", "cloudflare"], &v);
        assert_eq!(sort_drops(&mut s, TestKind::Cached, &[0]), (vec![0], vec![]));
        // The same streak in the TLD test is a stall that scoring leaves out: stopped, not dropped.
        let mut s = run_with(&["google"], &streak(0, TestKind::Tld, 0));
        assert_eq!(sort_drops(&mut s, TestKind::Tld, &[0]), (vec![], vec![0]));
    }

    #[test]
    fn a_neterr_streak_is_a_tld_stall() {
        let mut v = Vec::new();
        for k in [TestKind::Cached, TestKind::Uncached, TestKind::Tld] {
            for i in 0..30u32 {
                let o = if k == TestKind::Tld && i >= 10 { Outcome::Neterr } else { Outcome::Ok };
                v.push((0u16, k, i, o, i * 20));
            }
        }
        let mut s = run_with(&["google"], &v);
        for k in TestKind::ALL {
            let (ok, bad) = if k == TestKind::Tld { (10, 20) } else { (30, 0) };
            let mut ms = vec![15.0; ok];
            s.targets[0].stats.insert(k.key().into(), stats::summarize(&mut ms, 30, 0, bad, bad));
        }
        mark_limited(&mut s, TestKind::Tld);
        assert!(s.targets[0].stats["tld"].limited);
        let mut without = s.targets[0].stats.clone();
        without.remove("tld");
        assert_eq!(composite(&s.targets[0]), score(&without, &TEST_WEIGHTS));
        assert_eq!(failure_cost_of(&s.targets[0].stats, &TEST_WEIGHTS), 0.0);
    }

    #[test]
    fn published_limits_are_set_beside_what_was_sent() {
        let mut v: Vec<_> = (0..12).map(|i| (0u16, TestKind::Uncached, i, Outcome::Ok, i * 20)).collect();
        v.extend((12..18).map(|i| (0u16, TestKind::Uncached, i, Outcome::Timeout, i * 20)));
        // Google publishes 1,000 per second; Recursa sent ~18: the network is the likelier cause, and it says so.
        let mut s = run_with(&["google", "quad9"], &v);
        s.rates = peak_rates(&s);
        let sel = s.resolvers.clone();
        let n = load_notes(&s, &sel);
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(
            n[0].0.contains("1000 queries per second") && n[0].0.contains("at most 18") && n[0].0.contains("network is the likelier"),
            "{}",
            n[0].0
        );
        // Within half of a published rate: a warning about the run itself.
        s.rates.insert("google".into(), 600.0);
        let n = load_notes(&s, &sel);
        assert!(n.iter().any(|(t, id)| t.contains("within reach of the 1000") && id.as_deref() == Some("google")), "{n:?}");
        // A resolver that publishes nothing is not accused of anything, and says so when it stalls.
        let mut s = run_with(&["quad9"], &v);
        s.rates = peak_rates(&s);
        let sel = s.resolvers.clone();
        assert!(load_notes(&s, &sel)[0].0.contains("publishes no limit"));
    }

    /// A finished run holding one target per resolver, each with its cached, uncached and TLD medians.
    fn run_of(rows: Vec<(Resolver, [f64; 3])>) -> RunState {
        let mut v = vec![10.0; 20];
        let base = stats::summarize(&mut v, 20, 0, 0, 0);
        let target = |(i, (r, ms)): (usize, &(Resolver, [f64; 3]))| {
            let mut t = TargetInfo::new(r, Transport::Udp, false, r.primary(false).unwrap());
            t.idx = i;
            t.state = "ready".into();
            for (k, p50) in ["cached", "uncached", "tld"].into_iter().zip(*ms) {
                t.stats.insert(k.into(), stats::Summary { wmean: p50, ..base.clone() });
            }
            t
        };
        RunState {
            id: "t".into(),
            started_at: 0,
            finished_at: None,
            status: "done".into(),
            phase: "done".into(),
            done: 0,
            total: 0,
            config: RunConfig::with_resolvers(vec![]),
            env: Value::Null,
            targets: rows.iter().enumerate().map(target).collect(),
            resolvers: rows.into_iter().map(|(r, _)| r).collect(),
            samples: vec![],
            warm: vec![],
            probes: BTreeMap::new(),
            intel: BTreeMap::new(),
            live: BTreeMap::new(),
            notes: vec![],
            zones: vec![],
            cdn: None,
            cdn_lookups: BTreeMap::new(),
            cdn_timing: None,
            cdn_naming: None,
            link: None,
            paths: BTreeMap::new(),
            routes: BTreeMap::new(),
            rates: BTreeMap::new(),
            timings: vec![],
            extended: None,
            forwarders_checked: false,
            seq: 0,
        }
    }

    fn local_isp_cf(local_ms: [f64; 3], isp_ms: f64, cf_ms: f64) -> RunState {
        let mut local = crate::catalog::system_entries(&["192.168.1.53".parse().unwrap()]).remove(0);
        local.forwarder = Some("Pi-hole (dnsmasq-pi-hole-v2.93)".into());
        let mut isp = crate::catalog::system_entries(&["203.0.113.9".parse().unwrap()]).remove(0);
        isp.id = "system-1".into();
        run_of(vec![(local, local_ms), (isp, [isp_ms; 3]), (crate::catalog::by_id("cloudflare"), [cf_ms; 3])])
    }

    #[test]
    fn a_dropped_target_is_not_eligible_and_ranks_with_the_unreliable() {
        let mut s = local_isp_cf([6.0; 3], 12.0, 15.0);
        s.targets[0].fail("dropped", "Stopped after 6 consecutive timeouts.");
        let rows = ranked(&s);
        assert_eq!(rows[0].target.resolver_id, "system-1");
        assert_eq!(rows[2].target.resolver_id, "system-0");
        assert!(rows[2].success >= RELIABLE && !rows[2].eligible());
    }

    #[test]
    fn a_network_that_answers_for_every_resolver_leaves_none_to_pick() {
        let ok = |t| (t, TestKind::Cached, 0, Outcome::Ok, 0);
        let mut s = run_with(&["google", "quad9", "cloudflare"], &[ok(0), ok(1)]);
        assert!(!all_intercepted(&s));
        s.targets[0].intercepted = true;
        assert!(!all_intercepted(&s), "Quad9 answered for itself");
        s.targets[1].intercepted = true;
        assert!(all_intercepted(&s), "Cloudflare was never asked");
        s.samples.clear();
        assert!(!all_intercepted(&s));
    }

    #[test]
    fn a_local_system_resolver_is_a_baseline_not_a_pick() {
        let s = local_isp_cf([6.0; 3], 12.0, 15.0);
        // The router or Pi-hole is the fastest, and stays in the ranking, but isn't the best pick;
        // an ISP's resolver is an alternative like any other, even at a private address.
        assert_eq!(ranked(&s)[0].target.resolver_id, "system-0");
        assert!(is_baseline(&s, &s.targets[0]) && !is_baseline(&s, &s.targets[1]) && !is_baseline(&s, &s.targets[2]));
        assert_eq!(summary(&s)["best"]["resolver_id"], "system-1");
    }

    #[test]
    fn the_handshake_floor_judges_only_its_own_family() {
        let v4: IpAddr = "1.1.1.1".parse().unwrap();
        let v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();
        assert!(same_family("1.0.0.1", v4) && same_family("2606:4700:4700::1001", v6));
        assert!(!same_family("2606:4700:4700::1111", v4) && !same_family("1.1.1.1", v6) && !same_family("", v4));
    }

    #[test]
    fn a_public_address_one_hop_away_is_local_unless_the_system_resolver_is_not_intercepted() {
        assert!(answered_on_lan(Some(1), false, false) && answered_on_lan(Some(0), false, true));
        assert!(!answered_on_lan(Some(0), true, false) && !answered_on_lan(Some(1), true, false));
        assert!(answered_on_lan(Some(1), true, true));
        assert!(!answered_on_lan(Some(2), false, false) && !answered_on_lan(None, false, false));
    }

    #[test]
    fn answers_that_crossed_no_router_are_flagged_before_the_path_check() {
        let mut s = run_with(
            &["google", "quad9", "cloudflare"],
            &[(0, TestKind::Cached, 0, Outcome::Ok, 0), (1, TestKind::Cached, 0, Outcome::Ok, 0)],
        );
        // Google's answer left a device here with its TTL untouched; Quad9's crossed nine routers; Cloudflare sent none.
        s.samples[0].h = 64;
        s.samples[1].h = 55;
        s.targets[2].intercepted = true;
        assert!(rejudge_hops(&mut s), "Google's flag is new");
        assert!(!rejudge_hops(&mut s), "nothing changed since");
        assert_eq!(s.targets.iter().map(|t| t.intercepted).collect::<Vec<_>>(), [true, false, true]);
        assert_eq!(s.targets.iter().map(|t| t.hops).collect::<Vec<_>>(), [Some(0), Some(9), None]);
    }

    #[test]
    fn a_device_that_answers_only_cached_names_is_flagged() {
        let mut s = run_with(&["google", "quad9"], &[]);
        // Google's cached names came from here and the rest crossed ten routers; one stray answer doesn't flag Quad9.
        let google = vec![[vec![64; 57], vec![54; 3]].concat(), vec![54; 60], vec![54; 60]];
        let quad9 = vec![[vec![64; 1], vec![54; 59]].concat(), vec![54; 60], vec![54; 60]];
        judge_hops(&mut s, vec![google, quad9]);
        assert_eq!(s.targets.iter().map(|t| (t.intercepted, t.hops)).collect::<Vec<_>>(), [(true, Some(0)), (false, Some(10))]);
    }

    #[test]
    fn a_device_flagged_in_the_cached_test_stays_flagged_after_the_others() {
        let cached: Vec<_> = (0..60).map(|i| (0, TestKind::Cached, i, Outcome::Ok, 0)).collect();
        let rest = [TestKind::Uncached, TestKind::Tld].into_iter().flat_map(|k| (0..60).map(move |i| (0, k, i, Outcome::Ok, 0)));
        let mut s = run_with(&["google"], &cached.into_iter().chain(rest).collect::<Vec<_>>());
        // A quarter of the cached names came from here: under one in ten of all the answers.
        for (n, x) in s.samples.iter_mut().enumerate() {
            x.h = if n < 15 { 64 } else { 54 };
        }
        rejudge_hops(&mut s);
        assert_eq!((s.targets[0].intercepted, s.targets[0].hops), (true, Some(0)));
    }

    #[test]
    fn a_second_system_resolver_can_be_the_one_that_matches() {
        let sys = [("10.0.0.1".to_string(), "1.1.1.9".to_string()), ("10.0.0.2".to_string(), "9.9.9.9".to_string())];
        let others = [("Quad9".to_string(), "Quad9".to_string(), Some("9.9.9.9".to_string())), ("X".to_string(), "X".to_string(), None)];
        let m = egress_matches(&sys, &others);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].0.as_str(), m[0].1.as_slice(), m[0].2.len()), ("9.9.9.9", ["10.0.0.2".to_string()].as_slice(), 1));
        // Two system resolvers sharing an egress give one group naming both.
        let sys = [("10.0.0.1".to_string(), "9.9.9.9".to_string()), ("10.0.0.2".to_string(), "9.9.9.9".to_string())];
        let m = egress_matches(&sys, &others);
        assert_eq!((m.len(), m[0].1.len()), (1, 2));
    }

    #[test]
    fn fresh_ignores_the_cached_test_and_composite_keeps_all_three() {
        let s = local_isp_cf([1.0, 6.0, 6.0], 12.0, 15.0);
        assert!((fresh(&s.targets[0]).unwrap() - 6.0).abs() < 1e-9);
        assert!((composite(&s.targets[0]).unwrap() - (0.5 + 0.4 * 6.0 + 0.1 * 6.0)).abs() < 1e-9);
    }

    #[test]
    fn a_forwarder_ahead_on_fresh_lookups_means_its_upstream_is_ahead() {
        let s = local_isp_cf([6.0; 3], 12.0, 15.0);
        let a = upstream_ahead(&s).unwrap();
        assert_eq!((a.forwarder.resolver_id.as_str(), a.pick.resolver_id.as_str()), ("system-0", "system-1"));
        assert!((a.forwarder_ms - 6.0).abs() < 1e-9 && (a.pick_ms - 12.0).abs() < 1e-9);
        // Faster only on cached lookups, which a forwarder answers itself: nothing to say.
        assert!(upstream_ahead(&local_isp_cf([1.0, 13.0, 13.0], 12.0, 15.0)).is_none());
        // No forwarder.
        let mut s = local_isp_cf([6.0; 3], 12.0, 15.0);
        s.resolvers[0].forwarder = None;
        assert!(upstream_ahead(&s).is_none());
    }

    #[test]
    fn cdn_edges_dont_move_the_speed_order() {
        // One resolver answers fastest while another maps CDNs better. Each is a pick of its own.
        let mut v = vec![10.0; 20];
        let base = stats::summarize(&mut v, 20, 0, 0, 0);
        let target = |id: &str, p50: f64, idx: usize| {
            let r = crate::catalog::by_id(id);
            let mut t = TargetInfo::new(&r, Transport::Udp, false, r.primary(false).unwrap());
            t.idx = idx;
            t.state = "ready".into();
            for k in ["cached", "uncached", "tld"] {
                t.stats.insert(k.into(), stats::Summary { wmean: p50, ..base.clone() });
            }
            t
        };
        let mut s = RunState {
            id: "t".into(),
            started_at: 0,
            finished_at: None,
            status: "done".into(),
            phase: "done".into(),
            done: 0,
            total: 0,
            config: RunConfig::with_resolvers(vec![]),
            env: Value::Null,
            resolvers: vec![],
            targets: vec![target("controld", 15.9, 0), target("cloudflare", 21.2, 1)],
            samples: vec![],
            warm: vec![],
            probes: BTreeMap::new(),
            intel: BTreeMap::new(),
            live: BTreeMap::new(),
            notes: vec![],
            zones: vec![],
            cdn: None,
            cdn_lookups: BTreeMap::new(),
            cdn_timing: None,
            cdn_naming: None,
            link: None,
            paths: BTreeMap::new(),
            routes: BTreeMap::new(),
            rates: BTreeMap::new(),
            timings: vec![],
            extended: None,
            forwarders_checked: false,
            seq: 0,
        };
        assert_eq!(ranked(&s)[0].target.resolver_id, "controld");
        let mut cdn = cdn::CdnReport::default();
        for (id, p) in [("controld", 2.95), ("cloudflare", 0.07)] {
            cdn.resolvers.insert(id.into(), cdn::ResolverCdn { penalty_ms: Some(p), ..Default::default() });
        }
        s.cdn = Some(cdn);
        assert_eq!(ranked(&s)[0].target.resolver_id, "controld");
        assert_eq!(summary(&s)["best"]["resolver_id"], "controld");
        assert!((summary(&s)["best"]["cdn_penalty_ms"].as_f64().unwrap() - 2.95).abs() < 1e-9);
    }

    #[test]
    fn close_scores_are_tied_and_clear_gaps_are_not() {
        let cf = crate::catalog::by_id("cloudflare");
        let target = |idx: usize| {
            let mut t = TargetInfo::new(&cf, Transport::Udp, false, cf.primary(false).unwrap());
            t.idx = idx;
            t
        };
        // Round trips that wander by a few ms around a centre, the same pattern for each target, a few rounds apart.
        let wobble = [0.0, 3.1, -2.4, 5.6, -1.2, 0.8, 7.9, -3.3, 2.2, -0.6];
        let samples = |t: u16, centre: f64| -> Vec<Sample> {
            (0..60u32)
                .map(|i| Sample {
                    t,
                    k: TestKind::Cached,
                    i,
                    us: ((centre + wobble[(i as usize + 3 * t as usize) % 10]) * 1000.0) as u32,
                    o: Outcome::Ok,
                    at: i,
                    h: 0,
                    d: None,
                    x: false,
                })
                .collect()
        };
        let mut s = RunState {
            id: "t".into(),
            started_at: 0,
            finished_at: None,
            status: "done".into(),
            phase: "done".into(),
            done: 0,
            total: 0,
            config: RunConfig::with_resolvers(vec![]),
            env: Value::Null,
            resolvers: vec![],
            targets: vec![target(0), target(1)],
            samples: [samples(0, 20.0), samples(1, 20.4)].concat(),
            warm: vec![],
            probes: BTreeMap::new(),
            intel: BTreeMap::new(),
            live: BTreeMap::new(),
            notes: vec![],
            zones: vec![],
            cdn: None,
            cdn_lookups: BTreeMap::new(),
            cdn_timing: None,
            cdn_naming: None,
            link: None,
            paths: BTreeMap::new(),
            routes: BTreeMap::new(),
            rates: BTreeMap::new(),
            timings: vec![],
            extended: None,
            forwarders_checked: false,
            seq: 0,
        };
        assert!(tied(&s, &s.targets[0], &s.targets[1]));
        s.samples = [samples(0, 20.0), samples(1, 30.0)].concat();
        assert!(!tied(&s, &s.targets[0], &s.targets[1]));
        // Nothing to redraw is no tie either.
        s.samples.clear();
        assert!(!tied(&s, &s.targets[0], &s.targets[1]));
    }

    /// A finished run of one target per resolver, medians near 20 ms, with `rounds` cached samples each from `ms(target, round)`.
    fn tie_run(ids: &[&str], rounds: u32, ms: impl Fn(u16, u32) -> f64) -> RunState {
        let mut s = run_of(ids.iter().enumerate().map(|(i, id)| (crate::catalog::by_id(id), [20.0 + i as f64 * 0.1; 3])).collect());
        s.samples = (0..ids.len() as u16)
            .flat_map(|t| {
                let ms = &ms;
                (0..rounds).map(move |i| Sample {
                    t,
                    k: TestKind::Cached,
                    i,
                    us: (ms(t, i) * 1000.0) as u32,
                    o: Outcome::Ok,
                    at: i,
                    h: 0,
                    d: None,
                    x: false,
                })
            })
            .collect();
        s
    }

    const WOBBLE: [f64; 10] = [0.0, 3.1, -2.4, 5.6, -1.2, 0.8, 7.9, -3.3, 2.2, -0.6];

    #[test]
    fn tied_is_judged_on_the_same_rounds() {
        // A shared wobble of 0 or 40 ms swamps B's constant 1 ms lag. Drawn on their own, A and B would look tied;
        // drawn from the same rounds, B is behind in every round, so it is not tied.
        let s = tie_run(&["cloudflare", "google"], 60, |t, i| 20.0 + if i % 2 == 0 { 0.0 } else { 40.0 } + t as f64);
        assert!(!tied(&s, &s.targets[0], &s.targets[1]));
    }

    #[test]
    fn every_close_runner_up_is_named() {
        let ids = ["cloudflare", "google", "quad9"];
        let noise = |centre: [f64; 3]| move |t: u16, i: u32| centre[t as usize] + WOBBLE[(i as usize + 3 * t as usize) % 10];
        let label = |s: &RunState, t: usize| format!("{} {}", s.targets[t].provider, s.targets[t].variant).trim().to_string();
        // Three within noise of each other.
        let s = tie_run(&ids, 60, noise([20.0, 20.4, 20.8]));
        assert!(tied(&s, &s.targets[0], &s.targets[1]) && tied(&s, &s.targets[0], &s.targets[2]));
        let tied_with = summary(&s)["best"]["tied_with"].as_str().unwrap().to_string();
        assert_eq!(tied_with, format!("{} or {}", label(&s, 1), label(&s, 2)));
        // The third clearly slower: only the second is named.
        let s = tie_run(&ids, 60, noise([20.0, 20.4, 30.0]));
        assert_eq!(summary(&s)["best"]["tied_with"].as_str().unwrap(), label(&s, 1));
        // Nothing close: nothing named.
        let s = tie_run(&ids, 60, noise([20.0, 30.0, 40.0]));
        assert!(summary(&s)["best"]["tied_with"].is_null());
    }

    /// The same samples and answers as `tiedWith: engine cross-check` in web/src/lib/verdict.test.ts.
    #[test]
    fn tied_answers_match_the_ui_for_the_same_run() {
        let answers: Vec<bool> = [0.4, 0.8, 1.2, 1.6, 2.0, 3.0]
            .iter()
            .map(|gap| {
                let s = tie_run(&["cloudflare", "google"], 60, |t, i| {
                    20.0 + if t == 1 { *gap } else { 0.0 } + WOBBLE[(i as usize + 3 * t as usize) % 10]
                });
                tied(&s, &s.targets[0], &s.targets[1])
            })
            .collect();
        assert_eq!(answers, [true, true, false, false, false, false]);
    }

    #[test]
    fn classify_outcomes() {
        let reply = |rcode: u8, an: u16| {
            let mut b = vec![0u8; 12];
            b[2] = 0x81;
            b[3] = 0x80 | rcode;
            b[6..8].copy_from_slice(&an.to_be_bytes());
            Ok(net::Reply { bytes: b, rtt_ns: 12_345_000, user_rtt_ns: 12_400_000, kernel_stamp: true, ttl: Some(57) })
        };
        // NXDOMAIN for ub1.com: with the .com SOA it came from the registry; with another SOA, or none, it was made up.
        let nx = |soa_owner: &[u8]| {
            let mut b = vec![0, 1, 0x81, 0x83, 0, 1, 0, 0, 0, 1, 0, 0, 3, b'u', b'b', b'1', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1];
            b.extend_from_slice(soa_owner);
            b.extend_from_slice(&[0, 6, 0, 1, 0, 0, 3, 0x84, 0, 22, 0, 0]);
            b.extend_from_slice(&[0; 20]);
            Ok(net::Reply { bytes: b, rtt_ns: 12_345_000, user_rtt_ns: 12_400_000, kernel_stamp: true, ttl: None })
        };
        assert_eq!(classify(TestKind::Tld, &nx(&[0xC0, 16])), (Outcome::Ok, 12_345, None));
        assert_eq!(classify(TestKind::Tld, &nx(&[0])).0, Outcome::Blocked);
        assert_eq!(classify(TestKind::Tld, &reply(3, 0)).0, Outcome::Blocked);
        assert_eq!(classify(TestKind::Uncached, &reply(3, 0)).0, Outcome::Nxdomain);
        assert_eq!(classify(TestKind::Tld, &reply(0, 1)).0, Outcome::Hijack);
        assert_eq!(classify(TestKind::Uncached, &reply(0, 2)).0, Outcome::Ok);
        assert_eq!(classify(TestKind::Uncached, &reply(2, 0)).0, Outcome::Servfail);
        assert_eq!(classify(TestKind::Cached, &Err(XErr::Timeout)), (Outcome::Timeout, 0, None));
        // A real answer: the first record's TTL is kept, and a filter's block address is no answer.
        let a = |ip: [u8; 4], ttl: u32| {
            let mut b = vec![0, 1, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1, 0xC0, 12, 0, 1, 0, 1];
            b.extend_from_slice(&ttl.to_be_bytes());
            b.extend_from_slice(&[0, 4]);
            b.extend_from_slice(&ip);
            Ok(net::Reply { bytes: b, rtt_ns: 9_000_000, user_rtt_ns: 9_000_000, kernel_stamp: true, ttl: None })
        };
        assert_eq!(classify(TestKind::Uncached, &a([185, 199, 108, 153], 3600)), (Outcome::Ok, 9_000, Some(3600)));
        assert_eq!(classify(TestKind::Uncached, &a([0, 0, 0, 0], 10)).0, Outcome::Blocked);
        assert_eq!(classify(TestKind::Cached, &a([127, 0, 0, 1], 10)).0, Outcome::Blocked);
    }

    #[test]
    fn only_opt_out_nsec3_keeps_a_tld() {
        let rec = |rtype: u16, flags: u8| dns::Record {
            name: "abc.com".into(),
            rtype,
            ttl: 900,
            data: dns::RData::Other(vec![1, flags, 0, 0, 0]),
        };
        let msg = |authority: Vec<dns::Record>| dns::Message {
            flags: 0,
            rcode: dns::RCODE_NXDOMAIN,
            qname: "ubx.com".into(),
            answers: vec![],
            authority,
            opt: None,
        };
        assert_eq!(denial(&msg(vec![rec(dns::TYPE_NSEC3, 1), rec(dns::TYPE_NSEC3, 1)]), "com"), Some(Denial::OptOut));
        assert_eq!(denial(&msg(vec![rec(dns::TYPE_NSEC3, 1), rec(dns::TYPE_NSEC3, 0)]), "com"), Some(Denial::Reusable));
        assert_eq!(denial(&msg(vec![rec(dns::TYPE_NSEC, 0)]), "com"), Some(Denial::Reusable));
        assert_eq!(denial(&msg(vec![rec(dns::TYPE_NSEC, 0)]), "org"), None);
        assert_eq!(denial(&msg(vec![]), "com"), None);
    }

    #[test]
    fn blocked_cached_names_are_named_per_resolver() {
        let b = Outcome::Blocked;
        let s = run_with(
            &["cloudflare", "google"],
            &[(0, TestKind::Cached, 1, b, 0), (0, TestKind::Cached, 9, b, 0), (0, TestKind::Cached, 3, b, 0), (1, TestKind::Tld, 0, b, 0)],
        );
        let cached: Vec<String> = ["a.example", "ads.example", "c.example", "track.example"].iter().map(|n| n.to_string()).collect();
        let notes = blocked_notes(&s, &cached);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].0, "cloudflare");
        assert!(notes[0].1.contains("blocked 2 of the Cached test's names (ads.example and track.example)"), "{}", notes[0].1);
        assert!(notes[0].1.contains("isn't ranked"));
        assert!(notes[1].1.contains("blocked 1 of the random names the TLD test asks"), "{}", notes[1].1);
    }

    /// Answers (or times out) after `delay`, recording each send instant.
    /// A board for `n` targets, each its own resolver.
    fn solo_board(n: usize) -> Board {
        Board::new(&(0..n).map(|i| format!("r{i}")).collect::<Vec<_>>(), &(0..n).collect::<Vec<_>>())
    }

    /// Answers like a [`PaceStub`] except that its queries numbered in `lost` time out. With a barrier, its first
    /// answer waits until every target has reached that point, so the stretch ends for all of them together.
    struct BlipStub(PaceStub, std::ops::Range<u32>, u32, Option<Arc<std::sync::Barrier>>);

    impl Exchanger for BlipStub {
        fn exchange(&mut self, query: &[u8], timeout: Duration) -> Result<net::Reply, XErr> {
            self.2 += 1;
            if self.2 - 1 == self.1.end
                && let Some(b) = &self.3
            {
                b.wait();
            }
            if self.1.contains(&(self.2 - 1)) {
                return Err(XErr::Timeout);
            }
            self.0.exchange(query, timeout)
        }
    }

    /// Runs `measure` or `measure_paced` over targets whose queries in `lost[t]` time out, 20 rounds each; returns
    /// the number of samples each target got and the targets that ended dead.
    fn run_blip(paced: bool, lost: &[std::ops::Range<u32>]) -> (Vec<usize>, Vec<usize>) {
        crate::install_crypto_provider();
        let n = lost.len();
        let sends = Arc::new(Mutex::new(Vec::new()));
        let together = paced && lost.iter().all(|l| l.end == lost[0].end && l.end < 20);
        let barrier = Arc::new(std::sync::Barrier::new(n));
        let mut xs: Vec<(usize, Box<dyn Exchanger>)> = lost
            .iter()
            .enumerate()
            .map(|(id, l)| {
                let stub = PaceStub { id, delay: Duration::ZERO, timeout: false, sends: sends.clone() };
                (id, Box::new(BlipStub(stub, l.clone(), 0, together.then(|| barrier.clone()))) as Box<dyn Exchanger>)
            })
            .collect();
        let (board, fresh, cancel) = (solo_board(n), Fresh::defaults(), AtomicBool::new(false));
        let (pacer, gate) = (Pacer::new(Duration::ZERO), RoundGate::new(n, &(0..n).collect::<Vec<_>>()));
        let (tx, rx) = mpsc::channel();
        let ctx = |tx| PhaseCtx {
            test: TestKind::Cached,
            samples: 20,
            cached: &[],
            fresh: &fresh,
            timeout: Duration::from_secs(1),
            t0: Instant::now(),
            cancel: &cancel,
            board: &board,
            tx,
        };
        let mut dead: Vec<usize> = if paced {
            std::thread::scope(|sc| {
                let workers: Vec<_> = xs
                    .iter_mut()
                    .map(|(ti, x)| {
                        let c = ctx(tx.clone());
                        let (pacer, gate) = (&pacer, &gate);
                        sc.spawn(move || measure_paced(*ti, x.as_mut(), pacer, None, gate, &c))
                    })
                    .collect();
                workers.into_iter().filter_map(|w| w.join().unwrap()).collect()
            })
        } else {
            measure(&mut xs, &vec![None; n], Duration::ZERO, &ctx(tx.clone()))
        };
        drop(tx);
        dead.sort();
        let out: Vec<Sample> = rx.try_iter().collect();
        ((0..n as u16).map(|t| out.iter().filter(|s| s.t == t).count()).collect(), dead)
    }

    #[test]
    fn a_network_wide_timeout_streak_does_not_end_a_targets_test() {
        for paced in [false, true] {
            // Every target times out for eight queries, longer than DROP_AFTER, then answers: nobody stops early.
            let (counts, dead) = run_blip(paced, &[2..10, 2..10, 2..10, 2..10]);
            assert_eq!((counts, dead), (vec![20; 4], vec![]), "paced {paced}");
            // One target alone: it stops at DROP_AFTER, the others are unaffected.
            let (counts, dead) = run_blip(paced, &[0..100, 100..100, 100..100, 100..100]);
            assert_eq!((counts, dead), (vec![DROP_AFTER as usize, 20, 20, 20], vec![0]), "paced {paced}");
            // A link down for good still ends the phase, at three times DROP_AFTER.
            let (counts, dead) = run_blip(paced, &[0..100, 0..100, 0..100, 0..100]);
            assert_eq!((counts, dead), (vec![3 * DROP_AFTER as usize; 4], vec![0, 1, 2, 3]), "paced {paced}");
        }
    }

    struct PaceStub {
        id: usize,
        delay: Duration,
        timeout: bool,
        sends: Arc<Mutex<Vec<(usize, Instant)>>>,
    }

    impl Exchanger for PaceStub {
        fn exchange(&mut self, query: &[u8], _timeout: Duration) -> Result<net::Reply, XErr> {
            self.sends.lock().unwrap().push((self.id, Instant::now()));
            std::thread::sleep(self.delay);
            if self.timeout {
                return Err(XErr::Timeout);
            }
            let mut end = 12;
            while query[end] != 0 {
                end += 1 + query[end] as usize;
            }
            end += 5;
            let mut r = query[..end].to_vec();
            r[2] = 0x81;
            r[3] = 0x80;
            r[6..12].copy_from_slice(&[0, 1, 0, 0, 0, 0]);
            r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 1, 0x2C, 0, 4, 192, 0, 2, 1]);
            Ok(net::Reply { bytes: r, rtt_ns: 1_000_000, user_rtt_ns: 1_000_000, kernel_stamp: false, ttl: None })
        }
    }

    type PacedRun = (Vec<Sample>, Vec<usize>, Vec<(usize, Instant)>, Duration);

    /// Runs `measure_paced` for each stub `(delay, always_timeout)`; returns samples, dropped targets,
    /// send records and wall time.
    fn run_paced(stubs: &[(Duration, bool)], samples: u32, gap: Duration, cancel: &AtomicBool) -> PacedRun {
        // As the app does at startup, so the crypto library's one-time setup isn't timed as part of the first send.
        crate::install_crypto_provider();
        let sends = Arc::new(Mutex::new(Vec::new()));
        let mut xs: Vec<Box<dyn Exchanger>> = stubs
            .iter()
            .enumerate()
            .map(|(id, &(delay, timeout))| Box::new(PaceStub { id, delay, timeout, sends: sends.clone() }) as Box<dyn Exchanger>)
            .collect();
        let pacer = Pacer::new(gap);
        let pacer = &pacer;
        let gate = RoundGate::new(stubs.len(), &(0..stubs.len()).collect::<Vec<_>>());
        let gate = &gate;
        let board = solo_board(stubs.len());
        let board = &board;
        let fresh = Fresh::defaults();
        let fresh = &fresh;
        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        let dropped: Vec<usize> = std::thread::scope(|sc| {
            let workers: Vec<_> = xs
                .iter_mut()
                .enumerate()
                .map(|(ti, x)| {
                    let tx = tx.clone();
                    sc.spawn(move || {
                        let ctx = PhaseCtx {
                            test: TestKind::Cached,
                            samples,
                            cached: &[],
                            fresh,
                            timeout: Duration::from_secs(1),
                            t0,
                            cancel,
                            board,
                            tx,
                        };
                        measure_paced(ti, x.as_mut(), pacer, None, gate, &ctx)
                    })
                })
                .collect();
            drop(tx);
            workers.into_iter().filter_map(|w| w.join().unwrap()).collect()
        });
        let wall = t0.elapsed();
        let out: Vec<Sample> = rx.try_iter().collect();
        let sends = sends.lock().unwrap().clone();
        (out, dropped, sends, wall)
    }

    #[test]
    fn tld_queries_to_one_resolver_are_spaced() {
        // Two targets of one resolver, 5 samples each. Only the TLD test shares a per-resolver pacer.
        crate::install_crypto_provider();
        let span = |test: TestKind| -> Duration {
            let sends = Arc::new(Mutex::new(Vec::new()));
            let mut xs: Vec<PaceStub> =
                (0..2).map(|id| PaceStub { id, delay: Duration::from_millis(1), timeout: false, sends: sends.clone() }).collect();
            let global = Pacer::new(Duration::from_millis(1));
            let per = (test == TestKind::Tld).then(|| Pacer::new(Duration::from_millis(20)));
            let fresh = Fresh::defaults();
            let (tx, _rx) = mpsc::channel();
            let t0 = Instant::now();
            let cancel = AtomicBool::new(false);
            let gate = RoundGate::new(2, &[0, 1]);
            let board = solo_board(2);
            let (global, per, fresh, cancel, gate, board) = (&global, per.as_ref(), &fresh, &cancel, &gate, &board);
            std::thread::scope(|sc| {
                for (ti, x) in xs.iter_mut().enumerate() {
                    let tx = tx.clone();
                    sc.spawn(move || {
                        let ctx = PhaseCtx { test, samples: 5, cached: &[], fresh, timeout: Duration::from_secs(1), t0, cancel, board, tx };
                        measure_paced(ti, x, global, per, gate, &ctx)
                    });
                }
            });
            let mut at: Vec<Instant> = sends.lock().unwrap().iter().map(|s| s.1).collect();
            assert_eq!(at.len(), 10);
            at.sort();
            *at.last().unwrap() - at[0]
        };
        // Stamps are taken after a thread wakes, so single pairs can land a few ms inside the gap; the reserved
        // slots are exact, so the span of 10 sends cannot be shorter than 9 gaps (180 ms) less wake-up slack.
        assert!(span(TestKind::Tld) + Duration::from_millis(5) >= Duration::from_millis(180), "{:?}", span(TestKind::Tld));
        assert!(span(TestKind::Uncached) < Duration::from_millis(120), "{:?}", span(TestKind::Uncached));
    }

    #[test]
    fn paced_every_target_gets_all_its_samples() {
        let stubs = [(Duration::from_millis(1), false); 3];
        let (out, dropped, _, _) = run_paced(&stubs, 6, Duration::from_millis(2), &AtomicBool::new(false));
        assert!(dropped.is_empty());
        assert_eq!(out.len(), 18);
        for t in 0..3u16 {
            let mut is: Vec<u32> = out.iter().filter(|s| s.t == t).map(|s| s.i).collect();
            is.sort();
            assert_eq!(is, (0..6).collect::<Vec<_>>());
            assert!(out.iter().filter(|s| s.t == t).all(|s| s.o == Outcome::Ok));
        }
    }

    #[test]
    fn paced_sends_are_a_gap_apart_globally() {
        let gap = Duration::from_millis(4);
        let stubs = [(Duration::from_millis(1), false); 4];
        let (_, _, sends, _) = run_paced(&stubs, 10, gap, &AtomicBool::new(false));
        let mut at: Vec<Instant> = sends.iter().map(|s| s.1).collect();
        assert_eq!(at.len(), 40);
        at.sort();
        // Stamps are taken after a thread wakes, so wake-up jitter (worse under a parallel test run) can put one
        // pair closer than the gap; the reserved slots are exact, so the whole span cannot be shorter than 39 gaps.
        let span = *at.last().unwrap() - at[0];
        assert!(span + Duration::from_millis(5) >= gap * 39, "span {span:?}");
    }

    #[test]
    fn paced_targets_keep_within_the_round_lead_of_a_slow_one() {
        let slow = Duration::from_millis(150);
        let stubs =
            [(slow, false), (Duration::from_millis(1), false), (Duration::from_millis(1), false), (Duration::from_millis(1), false)];
        let (out, _, _, wall) = run_paced(&stubs, 6, Duration::from_millis(4), &AtomicBool::new(false));
        let at = |t: u16, i: u32| out.iter().find(|s| s.t == t && s.i == i).map(|s| s.at).unwrap();
        // A fast target starts round r only once the slow one has finished round r - ROUND_LEAD - 1, so every
        // resolver is measured over the same stretch of time instead of the fast ones finishing first.
        for t in 1..4u16 {
            for r in ROUND_LEAD + 1..6 {
                assert!(at(t, r) >= at(0, r - ROUND_LEAD - 1), "target {t} round {r} ran ahead of the slow target");
            }
        }
        // Still not serialised behind it: serial would be 24 slow-or-fast turns. CI runners overshoot the stub's
        // sleeps by a few hundred ms, so the bound is loose.
        assert!(wall < slow * 12, "wall {wall:?}");
    }

    #[test]
    fn paced_target_is_dropped_after_consecutive_timeouts() {
        let stubs = [(Duration::from_millis(1), true), (Duration::from_millis(1), false), (Duration::from_millis(1), false)];
        let (out, dropped, _, _) = run_paced(&stubs, 10, Duration::from_millis(2), &AtomicBool::new(false));
        assert_eq!(dropped, vec![0]);
        assert_eq!(out.iter().filter(|s| s.t == 0).count(), DROP_AFTER as usize);
        assert!(out.iter().filter(|s| s.t == 0).all(|s| s.o == Outcome::Timeout));
        assert_eq!(out.iter().filter(|s| s.t == 1).count(), 10);
        assert_eq!(out.iter().filter(|s| s.t == 2).count(), 10);
    }

    #[test]
    fn paced_cancel_stops_promptly() {
        crate::install_crypto_provider();
        let cancel = AtomicBool::new(false);
        let sends = Arc::new(Mutex::new(Vec::new()));
        let mut xs: Vec<PaceStub> =
            (0..3).map(|id| PaceStub { id, delay: Duration::from_millis(1), timeout: false, sends: sends.clone() }).collect();
        let (pacer, fresh) = (Pacer::new(Duration::from_millis(2)), Fresh::defaults());
        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        let (pacer, fresh, cancel) = (&pacer, &fresh, &cancel);
        let board = solo_board(xs.len());
        let board = &board;
        let gate = RoundGate::new(xs.len(), &(0..xs.len()).collect::<Vec<_>>());
        let gate = &gate;
        let count = std::thread::scope(|sc| {
            for (ti, x) in xs.iter_mut().enumerate() {
                let tx = tx.clone();
                sc.spawn(move || {
                    let ctx = PhaseCtx {
                        test: TestKind::Cached,
                        samples: 1000,
                        cached: &[],
                        fresh,
                        timeout: Duration::from_secs(1),
                        t0,
                        cancel,
                        board,
                        tx,
                    };
                    measure_paced(ti, x, pacer, None, gate, &ctx)
                });
            }
            drop(tx);
            rx.recv().unwrap();
            cancel.store(true, Ordering::Relaxed);
            1 + rx.iter().count()
        });
        // Each thread may finish the query it had in flight, and no more.
        assert!(count <= 1 + 3, "{count} samples after the first");
    }

    #[test]
    fn a_run_config_without_live_leaves_the_live_test_off() {
        let cfg: RunConfig = serde_json::from_str(r#"{"resolvers": ["google"]}"#).unwrap();
        assert!(!cfg.live);
        let cfg: RunConfig = serde_json::from_str(r#"{"resolvers": ["google"], "live": true}"#).unwrap();
        assert!(cfg.live);
    }

    #[test]
    fn live_results_are_serialized_only_when_there_are_some() {
        let mut s = run_with(&["google"], &[]);
        assert!(serde_json::to_value(&s).unwrap().get("live").is_none());
        let live = deepdive::LiveBlocking {
            transport: "DoT".into(),
            sample_taken_at: 1,
            categories: BTreeMap::new(),
            notes: vec![],
            duration_ms: 1.0,
        };
        s.live.insert("google".into(), live);
        assert!(serde_json::to_value(&s).unwrap()["live"].get("google").is_some());
    }
}
