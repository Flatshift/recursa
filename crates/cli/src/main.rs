//! Recursa command line: terminal benchmarks, plus the browser UI over a local server.

mod server;

use clap::{Parser, Subcommand, ValueEnum};
use recursa_engine::app::AppState;
use recursa_engine::{bench, calibrate, intercept, net};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast::error::RecvError;

/// `--version` (long form): the copyright and license notice the GPL asks a program to show.
const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "\nCopyright (C) 2026 Brian Morisette",
    "\nLicense GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.",
    "\nThis is free software: you are free to change and redistribute it.",
    "\nThere is NO WARRANTY, to the extent permitted by law."
);

#[derive(Parser)]
#[command(name = "recursa", version, long_version = LONG_VERSION, about = "Find the fastest, best-placed DNS resolver for your network.")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Port for the local UI (falls back to a free port if taken).
    #[arg(long, global = true, default_value_t = 7353)]
    port: u16,
    /// Don't open a browser window.
    #[arg(long, global = true)]
    no_open: bool,
    /// Database path (defaults to the OS application-data directory).
    #[arg(long, global = true)]
    db: Option<std::path::PathBuf>,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Table,
    Json,
    Csv,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the local UI (default).
    Serve,
    /// Run a benchmark in the terminal.
    Run {
        /// Comma-separated resolver ids (see `recursa list`). Defaults to the standard set.
        #[arg(long, value_delimiter = ',')]
        resolvers: Vec<String>,
        /// Comma-separated transports: udp,tcp,dot,doh
        #[arg(long, value_delimiter = ',', default_value = "udp")]
        transports: Vec<String>,
        /// The address family to measure over: v4, v6 or both. With --extended, v4 or v6.
        #[arg(long, value_parser = ["v4", "v6", "both"], default_value = "v4")]
        family: String,
        /// Comma-separated latency tests: cached,uncached,tld
        #[arg(long, value_delimiter = ',', conflicts_with = "extended", value_parser = ["cached", "uncached", "tld"],
            default_value = "cached,uncached,tld")]
        tests: Vec<String>,
        /// Queries per test per target, 3 to 500 (60), or lookups per resolver with --extended (500 to 10000, in steps of 50).
        #[arg(long)]
        samples: Option<u32>,
        /// Compare two to four resolvers on the same names, 5000 lookups each (or --samples), at the --pace given.
        #[arg(long)]
        extended: bool,
        /// With --extended: fast (a lookup every 75 ms), standard (300 ms) or thorough (600 ms).
        #[arg(long, requires = "extended", value_parser = ["fast", "standard", "thorough"], default_value = "standard")]
        pace: String,
        /// Ask one resolver twice, as A and B, to see how far two runs of the same resolver differ.
        #[arg(long, hide = true, requires = "extended")]
        aa: bool,
        /// Up to 8 queries in flight to different resolvers.
        #[arg(long, conflicts_with = "extended")]
        quick: bool,
        /// Skip capability probes and CDN mapping.
        #[arg(long)]
        latency_only: bool,
        /// Output: table (default), json (the full result, with a schema_version) or csv (one row per query).
        #[arg(long, value_enum, default_value = "table")]
        format: Format,
        /// The same as --format json.
        #[arg(long, conflicts_with = "format")]
        json: bool,
        /// Comma-separated names for the Cached test instead of the default sites.
        #[arg(long, value_delimiter = ',', conflicts_with = "extended")]
        cached_names: Vec<String>,
        /// A file of names for the Cached test (one per line, or comma-separated; # starts a comment).
        #[arg(long, conflicts_with = "extended")]
        cached_names_file: Option<std::path::PathBuf>,
    },
    /// Measure how accurate and how fast public NTP servers are from here.
    Ntp {
        /// Comma-separated server ids or addresses (see data/ntp.json): `host`, `host:port` or `[v6]:port`. Defaults to a
        /// short list. A host that isn't in the catalog is yours to test: it is asked every 2 seconds, not 8, and never votes.
        #[arg(long, value_delimiter = ',')]
        servers: Vec<String>,
        /// Measure every server in the catalog.
        #[arg(long)]
        all: bool,
        /// Queries per address (at most 8), eight seconds apart.
        #[arg(long, default_value_t = 4)]
        samples: u32,
        /// Skip the NTS key-exchange check.
        #[arg(long)]
        no_nts: bool,
        /// Output: table (default), json (with a schema_version) or csv (one row per server).
        #[arg(long, value_enum, default_value = "table")]
        format: Format,
        /// Act as a monitoring check: print one line with performance data and exit 0 OK, 1 WARNING, 2 CRITICAL or
        /// 3 UNKNOWN. Judges how far the clock is off beyond its own measurement error, not the raw offset.
        #[arg(long)]
        plugin: bool,
        /// With --plugin: WARNING when a server is off by more than this many ms beyond its error bound.
        #[arg(long, short = 'w', default_value_t = 50.0)]
        warning: f64,
        /// With --plugin: CRITICAL beyond this many ms.
        #[arg(long, short = 'c', default_value_t = 200.0)]
        critical: f64,
    },
    /// Measure the tool's own timing floor.
    Calibrate,
    /// Check whether plain DNS (port 53) reaches resolvers or is answered locally.
    Check,
    /// Check where this computer's DNS lookups leave the network.
    Leak,
    /// List known resolvers.
    List,
    /// Trace the route to a resolver with ICMP probes (about 2 s).
    Trace {
        /// A resolver id (see `recursa list`) or an IP address.
        target: String,
    },
}

fn open_state(cli: &Cli, calibrate: bool) -> Arc<AppState> {
    AppState::open(cli.db.clone(), calibrate, recursa_engine::caps::Caps::BROWSER).unwrap_or_else(|e| {
        eprintln!("Couldn't open the database {e}");
        std::process::exit(1);
    })
}

/// Leave with `code` once the database is folded away: `process::exit` runs no destructors, so without this a one-shot
/// command leaves the journal for the next open to recover.
fn exit(app: &AppState, code: i32) -> ! {
    app.close();
    std::process::exit(code)
}

async fn trace(cli: &Cli, target: &str) {
    use recursa_engine::trace::{self, TraceCap};
    let fail = |msg: &str| -> ! {
        eprintln!("{msg}");
        std::process::exit(1);
    };
    match trace::available() {
        TraceCap::Ok => {}
        TraceCap::NeedsAdmin => fail("Trace route needs CAP_NET_RAW or root on Linux."),
        TraceCap::Unsupported => fail("Trace route is not available on this platform."),
    }
    let ip: std::net::IpAddr = match target.parse() {
        Ok(ip) => ip,
        Err(_) => {
            let app = open_state(cli, false);
            let ip = match app.find_resolver(target) {
                Err(_) => {
                    eprintln!("No resolver or address called {target}.");
                    exit(&app, 2)
                }
                Ok(r) => r.primary(false).unwrap_or_else(|| {
                    eprintln!("This resolver has no IPv4 address.");
                    exit(&app, 1)
                }),
            };
            app.close();
            ip
        }
    };
    let t = tokio::task::spawn_blocking(move || {
        trace::run_enriched(
            ip,
            &recursa_engine::resolve::Resolve::new(recursa_engine::sysdns::discover()),
            &std::sync::atomic::AtomicBool::new(false),
        )
    })
    .await
    .unwrap()
    .unwrap_or_else(|e| fail(&e));
    let ms = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("{v:.1}"));
    println!(
        "trace to {} · {} · {} rounds · {} in {:.1} s",
        t.target,
        t.protocol,
        t.rounds,
        if t.reached { "reached" } else { "not reached, stopped" },
        t.elapsed_ms / 1000.0
    );
    println!("{:>2}  {:<39}  {:>7} {:>7} {:>7}  {:>9}  network", "#", "address", "best ms", "avg ms", "last ms", "recv/sent");
    for h in &t.hops {
        let addr = h.addrs.first().map_or("*".to_string(), |a| a.to_string());
        let who = match (h.private, h.asn, h.holder.as_deref()) {
            (true, ..) => "your network".to_string(),
            (_, Some(asn), Some(name)) => format!("AS{asn} {}", holder(name)),
            (_, Some(asn), None) => format!("AS{asn}"),
            _ => String::new(),
        };
        let got = format!("{}/{}", h.recv, h.sent);
        println!("{:>2}  {:<39}  {:>7} {:>7} {:>7}  {:>9}  {}", h.ttl, addr, ms(h.best_ms), ms(h.avg_ms), ms(h.last_ms), got, who);
    }
}

/// A holder without its registry handle: "CLOUDFLARENET - Cloudflare, Inc." reads "Cloudflare, Inc.".
fn holder(h: &str) -> &str {
    h.split_once(" - ").map_or(h, |(_, name)| name)
}

/// `AS13335 Cloudflare`, or the bare address when the AS couldn't be looked up.
fn network(asn: &Value, name: &Value, ip: &str) -> String {
    match (asn.as_u64(), name.as_str()) {
        (Some(a), Some(h)) => format!("AS{a} {}", holder(h)),
        (Some(a), None) => format!("AS{a}"),
        _ => ip.to_string(),
    }
}

async fn leak(cli: &Cli) {
    let app = open_state(cli, false);
    let v = match app.leak_test().await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e.error);
            exit(&app, 1)
        }
    };
    app.close();
    let text = |x: &Value| x.as_str().unwrap_or("").to_string();
    let servers: Vec<String> = v["servers"].as_array().into_iter().flatten().map(text).collect();
    println!("system resolvers   {}", if servers.is_empty() { "none found".to_string() } else { servers.join(", ") });
    let system = v["system"].as_array().cloned().unwrap_or_default();
    let configured = v["configured"].as_array().cloned().unwrap_or_default();
    for s in &system {
        let who = network(&s["asn"], &s["holder"], &text(&s["ip"]));
        println!("lookups leave via  {who:<24} {} ({})", text(&s["ip"]), text(&s["name"]));
    }
    for c in &configured {
        let who = network(&c["asn"], &c["holder"], &text(&c["ip"]));
        println!("configured path    {who:<24} via {} ({})", text(&c["server"]), text(&c["name"]));
    }
    for n in v["unanswered"].as_array().into_iter().flatten() {
        println!("no answer          {} (blocked or filtered here)", text(n));
    }
    let verdict = match v["verdict"].as_str() {
        Some("match") => "match: lookups leave the way the system resolvers send them".to_string(),
        Some("mismatch") => {
            let mut who: Vec<String> = Vec::new();
            for s in system.iter().filter(|s| s["expected"] == false) {
                let w = match (s["asn"].as_u64(), s["holder"].as_str()) {
                    (Some(a), Some(h)) => format!("{} (AS{a})", holder(h)),
                    (Some(a), None) => format!("AS{a}"),
                    _ => text(&s["ip"]),
                };
                if !who.contains(&w) {
                    who.push(w);
                }
            }
            format!("possible leak: lookups also leave through {}, which the system resolvers didn't show", who.join(", "))
        }
        _ if system.is_empty() => "unknown: the test names didn't answer through this computer's resolver".to_string(),
        _ if configured.is_empty() => "unknown: the system resolvers didn't answer the test names directly".to_string(),
        _ => "unknown: the network of an address couldn't be looked up".to_string(),
    };
    println!("verdict            {verdict}");
    println!("Browsers with their own secure DNS are not covered.");
}

#[tokio::main]
async fn main() {
    recursa_engine::install_crypto_provider();
    let cli = Cli::parse();
    match cli.cmd {
        None | Some(Cmd::Serve) => serve(cli).await,
        Some(Cmd::Calibrate) => {
            let c = tokio::task::spawn_blocking(|| calibrate::run(calibrate::CLI_SAMPLES)).await.unwrap().expect("calibration");
            println!("clock            {}", c.clock);
            let stamps = match (c.kernel_rx, c.stamped) {
                (false, _) if cfg!(windows) => {
                    "no (userspace fallback: needs Windows 10 2004 or later and the adapter's Software Timestamp property set to RxAll)"
                        .to_string()
                }
                (false, _) => "no (userspace fallback)".to_string(),
                (true, 0) => "enabled, none on loopback (the stack stamps at the adapter)".to_string(),
                (true, n) if n == c.samples => "yes".to_string(),
                (true, n) => format!("yes, on {n} of {} answers", c.samples),
            };
            println!("kernel rx stamps {stamps}");
            println!("loopback floor   p50 {:.1} µs   p99 {:.1} µs   ({} samples)", c.floor_p50_us, c.floor_p99_us, c.samples);
            if c.stamped > 0 {
                println!("wake-up removed  p50 {:.1} µs   p99 {:.1} µs", c.wake_p50_us, c.wake_p99_us);
            }
        }
        Some(Cmd::Check) => {
            let v = tokio::task::spawn_blocking(intercept::check).await.unwrap();
            if let Some(l) = v["link"].as_object() {
                let kind = if l["wifi"] == true { "Wi-Fi" } else { "wired/other" };
                println!("link     {} ({kind})", l["interface"].as_str().unwrap_or("?"));
            }
            for r in v["results"].as_array().into_iter().flatten() {
                let f = |k: &str| r[k].as_f64().map(|x| format!("{x:.1} ms")).unwrap_or_else(|| "—".into());
                let hops = r["hops"].as_u64().map(|h| h.to_string()).unwrap_or_else(|| "?".into());
                let flag = if r["intercepted"] == true { "  ⚠ answered locally" } else { "" };
                println!(
                    "{:<10} path {:>9}  udp {:>9}  hops {:>2}{flag}",
                    r["name"].as_str().unwrap_or(""),
                    f("path_ms"),
                    f("udp_ms"),
                    hops
                );
            }
            println!("verdict  {}", v["verdict"].as_str().unwrap_or("unknown"));
            if let Some(s) = v["fingerprint"]["summary"].as_str() {
                println!("who      {s}");
            }
        }
        Some(Cmd::Leak) => leak(&cli).await,
        Some(Cmd::Ntp { ref servers, all, samples, no_nts, format, plugin, warning, critical }) => {
            let cat = recursa_engine::ntp::catalog();
            let entries: Vec<recursa_engine::ntp::Entry> = if all {
                cat
            } else if servers.is_empty() {
                cat.into_iter().filter(|e| e.default).collect()
            } else {
                let mut out: Vec<recursa_engine::ntp::Entry> = Vec::new();
                for s in servers {
                    recursa_engine::ntp::add_pick(&mut out, s, true).unwrap_or_else(|m| {
                        eprintln!("{m}");
                        std::process::exit(if plugin { 3 } else { 2 });
                    });
                }
                out
            };
            // A run of only your own servers has nothing to be judged against, unless it is a monitor check.
            let (entries, added) = if plugin { (entries, Vec::new()) } else { recursa_engine::ntp::with_references(entries) };
            if !added.is_empty() {
                eprintln!("Added {} to judge it against.", added.join(", "));
            }
            let plan = recursa_engine::ntp::Plan { samples: samples.clamp(1, recursa_engine::ntp::MAX_SAMPLES), ..Default::default() };
            // The same rules as the app: servers asked in the last ten minutes, or that said stop, are left alone.
            let app = open_state(&cli, false);
            let (entries, skipped) = app.ntp_guard(&entries);
            if !plugin {
                for s in &skipped {
                    let (mins, plural) = recursa_engine::ntp::minutes_until(s.until);
                    let why = if s.why == "kiss" {
                        format!("it told us to stop ({})", s.kiss.clone().unwrap_or_default())
                    } else {
                        "asked a few minutes ago".to_string()
                    };
                    eprintln!("Leaving {} alone: {why} (about {mins} more minute{plural}).", s.host);
                }
            }
            if entries.is_empty() {
                if plugin {
                    let c = recursa_engine::ntp_report::check(&[], &skipped, warning, critical);
                    println!("{}", c.line);
                    exit(&app, c.state.into());
                }
                eprintln!("Nothing to ask: to be gentle, every server picked is being left alone for now.");
                exit(&app, 1);
            }
            if !plugin {
                let custom = recursa_engine::ntp::CUSTOM_SPACING.as_secs();
                let spacing = recursa_engine::ntp::run_spacing(&entries).as_secs();
                let yours = if entries.iter().any(|e| e.kind == "custom") && spacing != custom {
                    format!(" (yours: {custom})")
                } else {
                    String::new()
                };
                eprintln!(
                    "Asking {} servers, {} queries each, {} seconds apart{}, at most {} packets in all…",
                    entries.len(),
                    plan.samples,
                    spacing,
                    yours,
                    recursa_engine::ntp::most_packets(entries.len(), plan.samples)
                );
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let (results, consensus) =
                tokio::task::spawn_blocking(move || recursa_engine::ntp::run(&entries, &plan, !no_nts, &cancel, &|_| {})).await.unwrap();
            app.ntp_finished(&results);
            if plugin {
                let c = recursa_engine::ntp_report::check(&results, &skipped, warning, critical);
                println!("{}", c.line);
                exit(&app, c.state.into());
            }
            match format {
                Format::Json => println!("{}", recursa_engine::ntp_report::to_json(&results, consensus.as_ref())),
                Format::Csv => print!("{}", recursa_engine::ntp_report::to_csv(&results)),
                Format::Table => print_ntp(&results, consensus.as_ref()),
            }
            app.close();
        }
        Some(Cmd::Trace { ref target }) => trace(&cli, target).await,
        Some(Cmd::List) => {
            let app = open_state(&cli, false);
            for r in app.resolvers() {
                println!("{:<24} {:<18} {:<26} {}", r.id, r.provider, r.variant, r.ipv4.first().cloned().unwrap_or_default());
            }
            app.close();
        }
        Some(Cmd::Run {
            ref resolvers,
            ref transports,
            ref family,
            ref tests,
            samples,
            extended,
            ref pace,
            aa,
            quick,
            latency_only,
            format,
            json,
            ref cached_names,
            ref cached_names_file,
        }) => {
            let format = if json { Format::Json } else { format };
            // Bad arguments fail before anything touches the database or the network.
            let mut parsed: Vec<net::Transport> = Vec::new();
            for t in transports.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
                match serde_json::from_value(serde_json::Value::String(t.clone())) {
                    Ok(x) => parsed.push(x),
                    Err(_) => {
                        eprintln!("Unknown transport \"{t}\". Use udp, tcp, dot or doh.");
                        std::process::exit(2);
                    }
                }
            }
            if extended && parsed.len() > 1 {
                eprintln!("--extended measures one transport. Give one.");
                std::process::exit(2);
            }
            if extended && family == "both" {
                eprintln!("--extended measures one address family. Give v4 or v6.");
                std::process::exit(2);
            }
            if extended && samples.is_some_and(|n| !(500..=10000).contains(&n) || n % 50 != 0) {
                eprintln!("With --extended, --samples is 500 to 10000 in steps of 50.");
                std::process::exit(2);
            }
            if !extended && samples.is_some_and(|n| !(3..=500).contains(&n)) {
                eprintln!("--samples is 3 to 500.");
                std::process::exit(2);
            }
            let mut names: Vec<String> = cached_names.clone();
            if let Some(path) = cached_names_file {
                match std::fs::read_to_string(path) {
                    Ok(text) => names.extend(recursa_engine::names::parse_list(&text).0),
                    Err(e) => {
                        eprintln!("Couldn't read {}: {e}", path.display());
                        std::process::exit(2);
                    }
                }
            }
            if !names.is_empty() {
                match recursa_engine::names::validate(names) {
                    Ok(v) => names = v,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                }
            }
            let app = open_state(&cli, true);
            tokio::join!(recursa_engine::app::detect_vantage(app.clone()), recursa_engine::app::detect_interception(app.clone()));
            let ids = if resolvers.is_empty() {
                app.resolvers().iter().filter(|r| r.default).map(|r| r.id.clone()).collect()
            } else {
                resolvers.clone()
            };
            let mut cfg = bench::RunConfig::with_resolvers(ids);
            if !parsed.is_empty() {
                cfg.transports = parsed;
            }
            // clap has checked both against the same lowercase names.
            cfg.family = serde_json::from_value(family.as_str().into()).unwrap_or_default();
            if let Ok(tests) = tests.iter().map(|t| serde_json::from_value(t.as_str().into())).collect() {
                cfg.tests = tests;
            }
            cfg.samples = samples.unwrap_or(if extended { 5000 } else { 60 });
            cfg.mode = if extended {
                bench::Mode::Extended
            } else if quick {
                bench::Mode::Quick
            } else {
                bench::Mode::Accurate
            };
            cfg.aa = aa;
            cfg.pace = serde_json::from_value(serde_json::Value::String(pace.clone())).unwrap_or_default();
            cfg.probes = !latency_only;
            cfg.cdn = !latency_only;
            if !names.is_empty() {
                cfg.cached_names = names;
            }
            let h = match app.launch(cfg).await {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("{}", e.error);
                    // 400 is a bad argument; anything else (another measurement is running) is not the caller's mistake.
                    exit(&app, if e.status == 400 { 2 } else { 1 });
                }
            };
            let (mut rx, _) = h.subscribe();
            // A run that ended before we subscribed sends nothing more.
            let mut live = h.state().status == "running";
            while live {
                match rx.recv().await {
                    Ok(ev) => {
                        let v: serde_json::Value = serde_json::from_str(&ev).unwrap_or_default();
                        match v["type"].as_str() {
                            Some("phase") if format == Format::Table => eprintln!("· {}", v["phase"].as_str().unwrap_or("")),
                            Some("done") => live = false,
                            _ => {}
                        }
                    }
                    // Missing a few progress events is fine; only the end matters.
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => live = false,
                }
            }
            let s = h.state().clone();
            match (format, &s.extended) {
                (Format::Json, _) => {
                    let run = recursa_engine::app::run_export(serde_json::to_value(&s).unwrap());
                    println!("{}", serde_json::to_string_pretty(&run).unwrap());
                }
                (Format::Csv, _) => print!("{}", app.export(&s.id, true).map(|x| x.body).unwrap_or_default()),
                (Format::Table, Some(e)) => print_extended(&s, e),
                (Format::Table, None) => print_table(&s),
            }
            if s.status != "done" {
                eprintln!("The run didn't finish ({}). These are the results so far.", s.status);
                exit(&app, 1);
            }
            app.close();
        }
    }
}

/// The host, with its port when it isn't 123.
fn shown(r: &recursa_engine::ntp::ServerResult) -> String {
    match r.port {
        Some(p) if r.host.contains(':') => format!("[{}]:{p}", r.host),
        Some(p) => format!("{}:{p}", r.host),
        None => r.host.clone(),
    }
}

/// What the NTS check found, in a few words: verified, or the named reason it wasn't.
fn nts_summary(k: &recursa_engine::ntp::NtsKe) -> String {
    let kind = k.timed.as_ref().and_then(|t| t.error_kind.clone()).or_else(|| k.error_kind.clone()).unwrap_or_default();
    match (k.ok, k.authenticated) {
        (true, Some(true)) => "works, authenticated time reply verified".to_string(),
        (true, Some(false)) => format!("key exchange works, but the authenticated reply failed [{kind}]"),
        (true, None) => "key exchange works".to_string(),
        (false, _) => format!("{} [{kind}]", k.error.clone().unwrap_or_default()),
    }
}

/// " (3 independent)" when some voters share an operator or an upstream clock.
fn independent(c: &recursa_engine::ntp::Consensus) -> String {
    if c.independent < c.voters { format!(" ({} independent)", c.independent) } else { String::new() }
}

fn print_ntp(results: &[recursa_engine::ntp::ServerResult], consensus: Option<&recursa_engine::ntp::Consensus>) {
    let f = |v: Option<f64>, d: usize| v.map(|x| format!("{x:.d$}")).unwrap_or_else(|| "—".into());
    println!(
        "\n{:<26} {:>3} {:<8} {:>9} {:>8} {:>8} {:>8} {:>7} {:>6} {:<5} {:<12}",
        "server", "st", "ref", "offset ms", "± ms", "err ≤ ms", "delay ms", "jitter", "ok", "NTS", "IPv6"
    );
    let mut sorted: Vec<&recursa_engine::ntp::ServerResult> = results.iter().collect();
    sorted.sort_by(|a, b| a.deviation_ms.map(f64::abs).unwrap_or(f64::MAX).total_cmp(&b.deviation_ms.map(f64::abs).unwrap_or(f64::MAX)));
    for r in sorted {
        // "auth" is a verified NTS time reply, "yes" only a key exchange that worked, "no" a refusal or a failure.
        let nts = match &r.nts {
            Some(k) if k.authenticated == Some(true) => "auth".to_string(),
            Some(k) if k.ok => "yes".to_string(),
            Some(_) => "no".to_string(),
            None => "—".to_string(),
        };
        if r.nts_only {
            println!("{:<26} {:>3} {:<8} NTS key exchange only: {}", shown(r), "", "", r.nts.as_ref().map(nts_summary).unwrap_or_default());
            continue;
        }
        if r.ok == 0 {
            println!(
                "{:<26} {:>3} {:<8} {}",
                shown(r),
                "",
                "",
                r.kiss
                    .as_ref()
                    .map(|k| format!("told us to stop ({k})"))
                    .or_else(|| r.error.as_ref().map(|e| format!("{e} [{}]", r.error_kind.clone().unwrap_or_default())))
                    .unwrap_or_default()
            );
            continue;
        }
        println!(
            "{:<26} {:>3} {:<8} {:>9} {:>8} {:>8} {:>8} {:>7} {:>3}/{:<2} {:<5} {:<12}{}",
            shown(r),
            r.stratum.map(|s| s.to_string()).unwrap_or_default(),
            r.refid.clone().unwrap_or_default().chars().take(8).collect::<String>(),
            f(r.offset_ms, 2),
            f(r.bound_ms, 1),
            f(r.distance_ms, 1),
            f(r.delay_min_ms, 1),
            f(r.jitter_ms, 2),
            r.ok,
            r.sent,
            nts,
            r.ipv6.clone().unwrap_or_default(),
            match (r.selection, r.addrs_disagree) {
                (Some(recursa_engine::ntp::Selection::Falseticker), _) => "  ✗ falseticker",
                (_, true) => "  ⚠ its addresses disagree",
                _ if r.custom => "  · yours, doesn't vote",
                _ => "",
            }
        );
    }
    match consensus {
        Some(c) if c.median_ms.abs() <= c.bound_ms => println!(
            "\nConsensus of {} servers{}: your clock is within the noise of them (± {:.1} ms, the surest server's error ceiling; half of them agree within {:.2} ms).",
            c.voters,
            independent(c),
            c.bound_ms,
            c.spread_ms
        ),
        Some(c) => println!(
            "\nConsensus of {} servers{}: your clock is {:.1} ms {} them (± {:.1} ms; half of them agree within {:.2} ms).",
            c.voters,
            independent(c),
            c.median_ms.abs(),
            if c.median_ms >= 0.0 { "behind" } else { "ahead of" },
            c.bound_ms,
            c.spread_ms
        ),
        None => {
            println!(
                "\nFewer than {} independent servers (different operators and upstream clocks) were close enough to judge, so no verdict on your clock.",
                recursa_engine::ntp::MIN_VOTERS
            )
        }
    }
    if let Some(c) = consensus {
        fn host_of<'a>(results: &'a [recursa_engine::ntp::ServerResult], id: &'a str) -> &'a str {
            results.iter().find(|r| r.id == id).map_or(id, |r| r.host.as_str())
        }
        if c.advice.set.is_empty() {
            println!("No server qualified to recommend: none was a synchronized, agreeing server with its own operator and upstream.");
        } else {
            let set: Vec<&str> = c.advice.set.iter().map(|id| host_of(results, id)).collect();
            println!("To configure together: {}.", set.join(", "));
        }
        for a in &c.advice.avoid {
            println!("Leave out {}: {}.", host_of(results, &a.id), a.why);
        }
    }
}

fn print_extended(s: &bench::RunState, e: &recursa_engine::extended::ExtendedState) {
    let name = |t: usize| format!("{} {}", s.targets[t].provider, s.targets[t].variant).trim().to_string();
    println!("\n{}", e.verdict(&s.targets));
    println!("\n{:<30} {:>8} {:>8} {:>8} {:>14} {:>7}  {:<22} call", "resolver", "median", "p90", "p95", "lost", "loss", "vs lead");
    let ms = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("{v:.1}"));
    for r in &e.result.rows {
        let vs = r.vs.as_ref().map_or(String::new(), |v| format!("{:+.1} ({:+.1} to {:+.1})", v.diff, v.lo, v.hi));
        println!(
            "{:<30} {:>8} {:>8} {:>8} {:>14} {:>6.2}%  {:<22} {}",
            name(r.t),
            ms(r.p50),
            ms(r.p90),
            ms(r.p95),
            format!("{} of {}", r.lost, r.sent),
            r.loss_pct,
            vs,
            r.call.unwrap_or("")
        );
    }
    if !e.result.cold.is_empty() {
        println!("\nCold lookups (names asked once)");
        println!("{:<30} {:>8} {:<26} call", "resolver", "median", "behind the cold lead");
        for r in &e.result.cold {
            let vs = r.vs.as_ref().map_or(String::new(), |v| format!("{:+.1} ({:+.1} to {:+.1})", v.diff, v.lo, v.hi));
            println!("{:<30} {:>8} {:<26} {}", name(r.t), ms(r.p50), vs, r.call.unwrap_or(""));
        }
    }
    if !e.result.rows.is_empty() {
        println!("\nThe first ask of each common name fills the caches and is not ranked.");
    }
    for n in &s.notes {
        println!("\n{}", n.text);
    }
}

/// The table's `via` column: the transport, with IPv6 marked as the app marks it.
fn via(t: net::Transport, family: &str) -> String {
    if family == "v6" { format!("{}·v6", t.label()) } else { t.label().into() }
}

fn print_table(s: &bench::RunState) {
    println!(
        "\n{:<34} {:>6} {:>9} {:>9} {:>9} {:>9} {:>8} {:>8}",
        "resolver", "via", "score", "cached", "uncached", "tld", "cdn", "answered"
    );
    let f = |t: &bench::TargetInfo, k: &str| {
        t.stats.get(k).filter(|s| s.p50.is_finite()).map(|s| format!("{:.1} ms", s.p50)).unwrap_or_else(|| "—".into())
    };
    let rows = bench::ranked(s);
    let picks = || rows.iter().filter(|r| r.eligible() && !bench::is_baseline(s, r.target)).map(|r| r.target);
    let fastest = picks().next();
    // The system resolver as runner-up, too close to the fastest to tell apart (as the verdict's `kept`).
    let tied_system = fastest
        .and_then(|f| Some((f, picks().find(|t| t.provider != f.provider)?)))
        .filter(|(f, u)| !bench::is_system(s, f) && bench::is_system(s, u) && bench::tied(s, f, u))
        .map(|(_, u)| u.idx);
    for r in &rows {
        let t = r.target;
        let name = format!("{} {}", t.provider, t.variant);
        if t.state != "ready" {
            println!("{:<34} {:>6}  {}", name, via(t.transport, t.family), t.reason.clone().unwrap_or_else(|| t.state.clone()));
            continue;
        }
        let cdn = match bench::cdn_penalty(s, t) {
            Some(p) if p < 0.05 => "best".to_string(),
            Some(p) => format!("+{p:.1}"),
            None => "—".into(),
        };
        let flag = if t.intercepted {
            "  ⚠ answered locally"
        } else if bench::is_baseline(s, t) {
            if bench::is_system(s, t) {
                "  · your own resolver: a baseline, never the pick"
            } else {
                "  · a forwarder on your network: a baseline, never the pick"
            }
        } else if bench::is_system(s, t) {
            if fastest.is_some_and(|f| f.idx == t.idx) {
                "  · your system resolver: already the fastest, nothing to change"
            } else if tied_system == Some(t.idx) {
                "  · your system resolver: tied with the fastest, nothing to gain by changing"
            } else {
                "  · your system resolver"
            }
        } else {
            ""
        };
        println!(
            "{:<34} {:>6} {:>9} {:>9} {:>9} {:>9} {:>8} {:>7.1}%{flag}",
            name,
            via(t.transport, t.family),
            r.composite.map(|c| format!("{c:.1} ms")).unwrap_or_else(|| "—".into()),
            f(t, "cached"),
            f(t, "uncached"),
            f(t, "tld"),
            cdn,
            r.success * 100.0
        );
    }
    println!(
        "\nRanked by score: cached, uncached and TLD lookups weighted 50/40/10, each a mean with every answer capped at four times its median, plus a cost for timeouts and failed answers. The cached, uncached and tld columns are medians."
    );
    if s.cdn.is_some() {
        println!(
            "cdn: ms per round trip to the CDN edges the resolver chose, vs the nearest any resolver found. It doesn't move the order."
        );
    }
    if let (Some(a), Some(best)) = (bench::upstream_ahead(s), fastest) {
        let name = |t: &bench::TargetInfo| format!("{} {}", t.provider, t.variant).trim().to_string();
        println!(
            "\nUncached and TLD lookups, which {} cannot answer from its cache, scored {:.1} ms through it and {:.1} ms straight from {}. The resolver it forwards to now answers them faster than any tested here, so pointing it at one of these would slow them down. {} is the fastest of the alternatives.",
            name(a.forwarder),
            a.forwarder_ms,
            a.pick_ms,
            name(a.pick),
            name(best)
        );
    }
    for n in &s.notes {
        println!("\n[{}] {}", n.level, n.text);
    }
}

async fn serve(cli: Cli) {
    let preferred = SocketAddr::from(([127, 0, 0, 1], cli.port));
    let listener = match tokio::net::TcpListener::bind(preferred).await {
        Ok(l) => l,
        Err(_) => tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.expect("bind loopback"),
    };
    let port = listener.local_addr().unwrap().port();
    let app = open_state(&cli, true);
    app.start_background();
    // Two launch links: one to open now (unless told not to), one to print for another browser. Each opens once.
    // Launching the opener can succeed with no browser to show the page (no display, over SSH), so the printed link's
    // label never claims a browser opened. The opened link goes through a private page, so its code is on no command
    // line; the page goes when its code expires.
    let mut sessions = server::Sessions::default();
    let page = if cli.no_open { None } else { server::opener_page(&sessions.opener_link(port)).ok() };
    let opened = page.as_ref().is_some_and(|p| open::that_detached(p).is_ok());
    if let Some(p) = page.clone() {
        tokio::spawn(async move {
            tokio::time::sleep(server::OPENER_WINDOW).await;
            let _ = std::fs::remove_file(p);
        });
    }
    let printed = sessions.link(port);
    eprintln!("Recursa is running on 127.0.0.1, port {port}.");
    eprintln!(
        "{} {printed}",
        if opened { "If no browser opened, or for another one (the link works once):" } else { "Open (the link works once):" }
    );
    eprintln!("Data: {}", app.store.path.display());
    if let Some(c) = app.calibration.read().unwrap().as_ref() {
        eprintln!(
            "Timing: {} · kernel rx stamps {} · loopback floor {:.1} µs",
            c.clock,
            if c.kernel_rx { "on" } else { "off" },
            c.floor_p50_us
        );
    }
    let srv = Arc::new(server::Server { app: app.clone(), sessions: Mutex::new(sessions), port });
    // Live event streams never end on their own, so Ctrl-C exits directly rather than
    // waiting for them to drain; the store is closed so no journal is left beside the database.
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
    #[cfg(unix)]
    let terminated = term.recv();
    #[cfg(not(unix))]
    let terminated = std::future::pending::<Option<()>>();
    tokio::select! {
        r = axum::serve(listener, server::router(srv)) => r.expect("server"),
        _ = tokio::signal::ctrl_c() => eprintln!("\nStopped."),
        _ = terminated => eprintln!("Stopped."),
    }
    app.close();
    if let Some(p) = page {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_tells_a_resolvers_ipv4_and_ipv6_rows_apart() {
        assert_eq!(via(net::Transport::Udp, "v4"), "UDP");
        assert_eq!(via(net::Transport::Udp, "v6"), "UDP·v6");
    }
}
