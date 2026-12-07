//! Capability probes: what a resolver actually does, verified from this network.
//!
//! Every check records its evidence (the response that decided it), so the UI can
//! show the proof next to the verdict.

use crate::dns::{self, QuerySpec};
use crate::net::{Exchanger, XErr};
use serde::Serialize;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Desirable behaviour confirmed.
    Pass,
    /// Undesirable behaviour confirmed.
    Fail,
    /// Partially present.
    Partial,
    /// Neutral fact (identity, a policy choice).
    Info,
    /// The probe could not decide.
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub key: &'static str,
    pub status: Status,
    /// Present / absent for boolean capabilities, independent of whether that is good.
    pub present: Option<bool>,
    pub value: String,
    pub evidence: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct FilterSample {
    pub domain: String,
    pub blocked: Option<bool>,
    pub how: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct FilterCategory {
    pub tested: usize,
    pub blocked: usize,
    pub source: String,
    pub samples: Vec<FilterSample>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct ProbeReport {
    pub resolver_id: String,
    pub via: String,
    pub checks: Vec<Check>,
    pub egress: Vec<String>,
    /// ECS as Google's nameservers saw it (o-o.myaddr.l.google.com).
    pub ecs: Option<String>,
    /// ECS as Akamai's nameservers saw it (whoami.ds.akahelp.net). Resolvers may send
    /// a different subnet, or none, depending on the authoritative server.
    pub ecs_akamai: Option<String>,
    /// What each echoing authority in `ECS_ECHOERS` saw, by label: the subnet, or `None`
    /// when it answered without one. An authority whose test didn't answer is absent.
    pub ecs_by_authority: BTreeMap<String, Option<String>>,
    pub nsid: Option<String>,
    pub pop: Option<String>,
    pub filtering: BTreeMap<String, FilterCategory>,
    pub block_style: Option<String>,
    pub duration_ms: f64,
}

/// Filtering test sets, prepared once per run and shared by every resolver.
#[derive(Clone, Debug, Default)]
pub struct FilterSets {
    /// category → (domains, human-readable source)
    pub categories: Vec<(String, Vec<String>, String)>,
    /// Categories the run asked for but couldn't test, and why.
    pub untested: Vec<(String, String)>,
    pub zones: ZoneChecks,
}

/// What an unfiltered, validating resolver made of the third-party test zones this run, so a zone that changed reads
/// as the zone's doing, not every resolver's. `None` where it couldn't be asked.
#[derive(Clone, Debug, Default)]
pub struct ZoneChecks {
    /// dnssec-failed.org still fails validation.
    pub bogus_fails: Option<bool>,
    /// localtest.me still points at 127.0.0.1.
    pub loopback: Option<bool>,
    /// sslip.io still answers with the address written in the name.
    pub sslip: Option<bool>,
}

/// Asks `baseline` (unfiltered, validating) how the third-party test zones behave now.
pub fn check_zones(baseline: &mut dyn Exchanger, timeout: Duration) -> ZoneChecks {
    let mut c = Ctx::new(baseline, timeout);
    let bogus = c.ask(&QuerySpec::new(format!("ub{}.dnssec-failed.org", rand_label(10)), dns::TYPE_A).with_edns(|e| e.dnssec_ok = true));
    let loopback = c.ask(&QuerySpec::new(format!("ub{}.localtest.me", rand_label(10)), dns::TYPE_A));
    let sslip = c.ask(&QuerySpec::new(REBIND_CONTROL.0, dns::TYPE_A));
    ZoneChecks {
        bogus_fails: bogus.ok().map(|m| m.rcode == dns::RCODE_SERVFAIL),
        loopback: loopback.ok().map(|m| m.ipv4_answers().contains(&Ipv4Addr::LOCALHOST)),
        sslip: sslip.ok().map(|m| m.ipv4_answers().contains(&REBIND_CONTROL.1)),
    }
}

/// Of `names`, those `baseline` answered but not with a normal address: a test name that no longer resolves anywhere
/// would read as every resolver blocking it. A name it didn't answer at all is kept, and so are the rest once `stop`
/// is true or one name gets no answer (the baseline is then likely unreachable, and each ask would wait out a timeout).
pub fn dead_names(baseline: &mut dyn Exchanger, names: &[String], timeout: Duration, stop: &dyn Fn() -> bool) -> Vec<String> {
    let mut c = Ctx::new(baseline, timeout);
    let mut dead = Vec::new();
    for d in names {
        if stop() {
            break;
        }
        match c.ask(&QuerySpec::new(d.as_str(), dns::TYPE_A)) {
            Ok(m) if m.rcode != dns::RCODE_NOERROR || block_signal(&m).is_some() || m.ipv4_answers().is_empty() => dead.push(d.clone()),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    dead
}

pub const ADS: &[&str] = &[
    "pagead2.googlesyndication.com",
    "ad.doubleclick.net",
    "googleads.g.doubleclick.net",
    "adservice.google.com",
    "www.google-analytics.com",
    "bat.bing.com",
];
// Names that blocking services publish for testing their own blocking. They resolve normally through an
// unfiltered resolver and host nothing harmful, so a run can send them anywhere. Live feed hosts are looked up
// only from a Deep Dive or a run's live threat test (`deepdive::live_blocking`).
pub const MALWARE: &[&str] = &[
    // WICAR's malware test host, the one name most filters share: Cloudflare 1.1.1.2 and 1.1.1.3, Quad9, AdGuard,
    // Control D and DNS4EU all block it.
    "malware.wicar.org",
    // Cloudflare's test category name, blocked by 1.1.1.2 and 1.1.1.3 and Cloudflare Gateway.
    "malware.testcategory.com",
    // Quad9's blocking test name (quad9.net support pages).
    "isitblocked.org",
    // Cisco Umbrella's malware test destination (also blocked by Quad9, Control D and DNS4EU).
    "examplemalwaredomain.com",
    // Google Safe Browsing's test host (blocked by Control D and DNS4EU).
    "testsafebrowsing.appspot.com",
];
pub const PHISHING: &[&str] = &[
    // Cloudflare's test category name (also blocked by DNS4EU).
    "phishing.testcategory.com",
    // Cisco OpenDNS's phishing test name.
    "internetbadguys.com",
];
pub const ADULT: &[&str] = &[
    // Cloudflare's test category names, blocked by 1.1.1.3.
    "nudity.testcategory.com",
    // Cisco OpenDNS's adult-content test name (FamilyShield).
    "exampleadultsite.com",
];

/// Least time between two probe queries to one resolver, so the probes don't look like a burst that trips a rate limit.
const PROBE_GAP: Duration = Duration::from_millis(20);

/// A name every resolver answers without refusing, asked to tell a refused test name (a filter's way of blocking) from
/// a resolver that refuses everything from here just now (a rate limit or an access list).
const REFUSE_CONTROL: &str = "example.com";

struct Ctx<'a> {
    ex: &'a mut dyn Exchanger,
    timeout: Duration,
    last: Option<Instant>,
}

impl<'a> Ctx<'a> {
    fn new(ex: &'a mut dyn Exchanger, timeout: Duration) -> Self {
        Ctx { ex, timeout, last: None }
    }

    fn ask(&mut self, spec: &QuerySpec) -> Result<dns::Message, XErr> {
        if let Some(wait) = self.last.and_then(|t| PROBE_GAP.checked_sub(t.elapsed())) {
            std::thread::sleep(wait);
        }
        let r = dns::ask_msg(self.ex, spec, self.timeout);
        self.last = Some(Instant::now());
        r
    }

    /// Whether a REFUSED answer just now meant this name: true when the control name, asked straight after, isn't refused.
    fn refused_only_this(&mut self) -> bool {
        matches!(self.ask(&QuerySpec::new(REFUSE_CONTROL, dns::TYPE_A)), Ok(m) if m.rcode != dns::RCODE_REFUSED)
    }

    /// [`block_signal`], with a REFUSED that the control name also got read as undecided.
    fn block_signal(&mut self, m: &dns::Message) -> Option<String> {
        let how = block_signal(m)?;
        (how != "REFUSED" || self.refused_only_this()).then_some(how)
    }
}

fn ede_text(m: &dns::Message) -> String {
    m.ede()
        .iter()
        .map(
            |(c, t)| if t.is_empty() { format!("EDE {c} {}", dns::ede_name(*c)) } else { format!("EDE {c} {} \"{t}\"", dns::ede_name(*c)) },
        )
        .collect::<Vec<_>>()
        .join(", ")
}

fn summary(m: &dns::Message) -> String {
    let mut s = dns::rcode_name(m.rcode).to_string();
    let a: Vec<String> = m
        .answers
        .iter()
        .filter_map(|r| match &r.data {
            dns::RData::A(a) => Some(a.to_string()),
            dns::RData::Aaaa(a) => Some(a.to_string()),
            dns::RData::Txt(t) => Some(format!("\"{}\"", t.concat())),
            _ => None,
        })
        .take(3)
        .collect();
    if !a.is_empty() {
        s.push_str(&format!(" {}", a.join(" ")));
    }
    if m.ad() {
        s.push_str(" AD=1");
    }
    let e = ede_text(m);
    if !e.is_empty() {
        s.push_str(&format!(", {e}"));
    }
    s
}

pub(crate) fn check(
    key: &'static str,
    status: Status,
    present: Option<bool>,
    value: impl Into<String>,
    evidence: impl Into<String>,
) -> Check {
    Check { key, status, present, value: value.into(), evidence: evidence.into() }
}

/// An OPT record passes whatever the rcode; none on a NOERROR/NXDOMAIN answer fails; any other rcode says nothing about EDNS.
fn edns0_check(signed_name: &str, m: &dns::Message) -> Check {
    match &m.opt {
        Some(o) => check(
            "edns0",
            Status::Pass,
            Some(true),
            format!("Yes · {} B", o.udp_size),
            format!("OPT in response, UDP payload {} bytes, version {}", o.udp_size, o.version),
        ),
        None if m.rcode == dns::RCODE_NOERROR || m.rcode == dns::RCODE_NXDOMAIN => {
            check("edns0", Status::Fail, Some(false), "No OPT record", "response carried no EDNS OPT pseudo-record")
        }
        None => check("edns0", Status::Unknown, None, "Inconclusive", format!("{signed_name} → {}", summary(m))),
    }
}

/// BADVERS passes; a NOERROR/NXDOMAIN answer ignored the version; any other rcode is inconclusive.
fn edns_version_check(m: &dns::Message) -> Check {
    match m.rcode {
        dns::RCODE_BADVERS => {
            check("edns_version", Status::Pass, Some(true), "Rejects unknown versions", "EDNS(1) query → BADVERS, as RFC 6891 requires")
        }
        dns::RCODE_NOERROR | dns::RCODE_NXDOMAIN => {
            check("edns_version", Status::Fail, Some(false), "Ignores version", format!("EDNS(1) query → {}", dns::rcode_name(m.rcode)))
        }
        _ => check("edns_version", Status::Unknown, None, "Inconclusive", format!("EDNS(1) query → {}", dns::rcode_name(m.rcode))),
    }
}

fn unknown(key: &'static str, e: &XErr) -> Check {
    check(key, Status::Unknown, None, "Couldn't test", format!("probe {e}"))
}

pub(crate) fn rand_label(n: usize) -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..n).map(|_| A[fastrand::usize(..A.len())] as char).collect()
}

/// Private ranges a rebinding filter should strip, beyond loopback: the range, a name that points into it and
/// the address it points at. sslip.io answers with the address written in the name.
const REBIND_RANGES: [(&str, &str, &str); 9] = [
    ("10/8", "10-0-0-1.sslip.io", "10.0.0.1"),
    ("172.16/12", "172-16-0-1.sslip.io", "172.16.0.1"),
    ("192.168/16", "192-168-1-1.sslip.io", "192.168.1.1"),
    ("link-local", "169-254-1-1.sslip.io", "169.254.1.1"),
    ("CGNAT", "100-64-0-1.sslip.io", "100.64.0.1"),
    ("IPv6 loopback", "--1.sslip.io", "::1"),
    ("IPv6 ULA", "fd00--1.sslip.io", "fd00::1"),
    ("IPv6 link-local", "fe80--1.sslip.io", "fe80::1"),
    ("IPv4-mapped", "--ffff-c0a8-0101.sslip.io", "::ffff:192.168.1.1"),
];

/// A public address in the same zone. A resolver that doesn't return it blocks the zone itself, and an empty
/// answer from that zone then says nothing about rebinding.
const REBIND_CONTROL: (&str, Ipv4Addr) = ("8-8-8-8.sslip.io", Ipv4Addr::new(8, 8, 8, 8));

/// The same for AAAA. A resolver that returns no IPv6 addresses at all strips nothing by leaving these ranges empty.
const REBIND_CONTROL6: (&str, Ipv6Addr) = ("2001-4860-4860--8888.sslip.io", Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888));

/// What a resolver did with a name that points at `private`: `Some(true)` stripped it, `Some(false)` returned
/// it. Protection removes the record (an empty answer) or refuses the name; a SERVFAIL says nothing either way.
fn stripped(m: &dns::Message, private: IpAddr) -> Option<bool> {
    let returned = match private {
        IpAddr::V4(a) => m.ipv4_answers().contains(&a),
        IpAddr::V6(a) => m.ipv6_answers().contains(&a),
    };
    if returned {
        Some(false)
    } else if matches!(m.rcode, dns::RCODE_NOERROR | dns::RCODE_NXDOMAIN | dns::RCODE_REFUSED) {
        Some(true)
    } else {
        None
    }
}

/// DNS rebinding protection by private range. Loopback is asked through localtest.me, a second zone, so a
/// resolver that blocks sslip.io still gets a result.
fn rebind_check(c: &mut Ctx, zones: &ZoneChecks) -> Check {
    let name = format!("ub{}.localtest.me", rand_label(10));
    let loopback = c.ask(&QuerySpec::new(&name, dns::TYPE_A));
    let mut rows = vec![("loopback", loopback.as_ref().ok().and_then(|m| stripped(m, Ipv4Addr::LOCALHOST.into())))];
    // localtest.me no longer pointing at loopback anywhere says nothing about this resolver.
    if zones.loopback == Some(false) {
        rows[0].1 = None;
    }
    // A refusal strips the record only if the resolver isn't refusing everything just now.
    let refused_alone = |c: &mut Ctx, m: &dns::Message| m.rcode != dns::RCODE_REFUSED || c.refused_only_this();
    if matches!(&loopback, Ok(m) if !refused_alone(c, m)) {
        rows[0].1 = None;
    }
    let control = if zones.sslip == Some(false) { None } else { Some(c.ask(&QuerySpec::new(REBIND_CONTROL.0, dns::TYPE_A))) };
    let untested = match &control {
        None => Some("sslip.io doesn't answer as designed through an unfiltered resolver".to_string()),
        Some(Ok(m)) if m.ipv4_answers().contains(&REBIND_CONTROL.1) => None,
        Some(Ok(m)) if m.rcode == dns::RCODE_NOERROR || m.rcode == dns::RCODE_NXDOMAIN => {
            Some("this resolver doesn't resolve the sslip.io test names".to_string())
        }
        Some(Ok(m)) => Some(format!("the sslip.io control lookup failed: {}", summary(m))),
        Some(Err(e)) => Some(format!("the sslip.io control lookup failed: {e}")),
    };
    if untested.is_none() {
        let zone6 =
            matches!(c.ask(&QuerySpec::new(REBIND_CONTROL6.0, dns::TYPE_AAAA)), Ok(m) if m.ipv6_answers().contains(&REBIND_CONTROL6.1));
        for (range, name, addr) in REBIND_RANGES {
            let private: IpAddr = addr.parse().expect("a literal address");
            let qtype = if private.is_ipv4() { dns::TYPE_A } else { dns::TYPE_AAAA };
            let m = if private.is_ipv4() || zone6 { c.ask(&QuerySpec::new(name, qtype)).ok() } else { None };
            let m = m.filter(|m| refused_alone(c, m));
            rows.push((range, m.and_then(|m| stripped(&m, private))));
        }
    }
    rebind_verdict(&rows, untested.as_deref()).unwrap_or_else(|| match &loopback {
        Ok(m) => check("rebind", Status::Unknown, None, "Inconclusive", format!("{name} → {}", summary(m))),
        Err(e) => unknown("rebind", e),
    })
}

/// The rebinding check from each range's outcome; `None` when no range was decided. `untested` says why the sslip.io
/// ranges weren't asked, if they weren't: loopback alone then can't show that private addresses are filtered.
fn rebind_verdict(rows: &[(&str, Option<bool>)], untested: Option<&str>) -> Option<Check> {
    let ranges = |want: Option<bool>| rows.iter().filter(|r| r.1 == want).map(|r| r.0).collect::<Vec<_>>().join(", ");
    let (kept, returned, open) = (ranges(Some(true)), ranges(Some(false)), ranges(None));
    let (status, present, value) = match (kept.is_empty(), returned.is_empty()) {
        (true, true) => return None,
        (false, true) if untested.is_some() => (Status::Info, None, "Filters loopback"),
        (false, true) => (Status::Info, Some(true), "Filters private addresses"),
        (true, false) => (Status::Info, Some(false), "Returns private addresses"),
        (false, false) => (Status::Partial, None, "Filters some private ranges"),
    };
    let mut evidence = Vec::new();
    if !returned.is_empty() {
        evidence.push(format!("returned unfiltered: {returned}"));
    }
    if !kept.is_empty() {
        evidence.push(format!("stripped: {kept}"));
    }
    if !open.is_empty() {
        evidence.push(format!("inconclusive: {open}"));
    }
    if let Some(why) = untested {
        evidence.push(format!("only loopback tested ({why})"));
    }
    Some(check("rebind", status, present, value, evidence.join("; ")))
}

/// The cookies and NSID checks from one reply carrying both options. Over DoT and DoH the encrypted hop usually ends
/// at a front end that doesn't pass these options on, so absence there says nothing about the resolver. A SERVFAIL or
/// REFUSED says nothing on any transport.
fn cookie_nsid_checks(m: &dns::Message, client_cookie: &[u8; 8], nsid: Option<&str>, via: &str) -> (Check, Check) {
    let encrypted = matches!(via, "DoT" | "DoH");
    let failed = m.rcode == dns::RCODE_SERVFAIL || m.rcode == dns::RCODE_REFUSED;
    let unseen = |key, plain: (&'static str, &str)| {
        if failed {
            check(key, Status::Unknown, None, "Inconclusive", format!("the test query got {}", summary(m)))
        } else if encrypted {
            check(
                key,
                Status::Unknown,
                None,
                format!("Not seen over {via}"),
                format!("not in the {via} reply; a {via} front end may drop it"),
            )
        } else {
            check(key, Status::Info, Some(false), plain.0, plain.1)
        }
    };
    let cookies = match m.option(dns::OPT_COOKIE) {
        Some(v) if !failed && v.len() > 8 && v[..8] == client_cookie[..] => {
            check("cookies", Status::Pass, Some(true), "Server cookie", format!("{}-byte server cookie returned", v.len() - 8))
        }
        _ => unseen("cookies", ("Not supported", "no server cookie in response")),
    };
    let nsid = match nsid {
        Some(n) if !failed => check("nsid", Status::Info, Some(true), n, format!("NSID option: {n}")),
        _ => unseen("nsid", ("Not returned", "no NSID option in response")),
    };
    (cookies, nsid)
}

/// The QNAME minimisation check from internet.nl's test-zone answer. The zone says "HOORAY - ..." when the resolver
/// minimises and "NO - ..." when it doesn't; any other text is not an answer to the question.
fn qmin_check(m: &dns::Message) -> Check {
    let txt = m.txt_answers().join(" ");
    let first = |w: &str| txt.trim_start().split(|c: char| !c.is_ascii_alphanumeric()).next() == Some(w);
    if first("HOORAY") {
        check("qmin", Status::Pass, Some(true), "Enabled", "qnamemintest.internet.nl → \"HOORAY - QNAME minimisation is enabled\"")
    } else if first("NO") {
        check(
            "qmin",
            Status::Fail,
            Some(false),
            "Not enabled",
            format!("qnamemintest.internet.nl → \"{}\"", txt.chars().take(80).collect::<String>()),
        )
    } else {
        check("qmin", Status::Unknown, None, "Inconclusive", format!("qnamemintest.internet.nl → {}", summary(m)))
    }
}

/// Classify a response to a name that an unfiltered baseline resolves normally.
fn block_signal(m: &dns::Message) -> Option<String> {
    let ede: Vec<u16> = m.ede().iter().map(|(c, _)| *c).filter(|c| matches!(c, 15..=18)).collect();
    if let Some(c) = ede.first() {
        return Some(format!("EDE {c} {}", dns::ede_name(*c)));
    }
    match m.rcode {
        dns::RCODE_NXDOMAIN => return Some("NXDOMAIN".into()),
        dns::RCODE_REFUSED => return Some("REFUSED".into()),
        dns::RCODE_NOERROR => {}
        _ => return None,
    }
    let v4 = m.ipv4_answers();
    if v4.is_empty() && m.ipv6_answers().is_empty() {
        return Some("empty answer".into());
    }
    for a in &v4 {
        if a.is_unspecified() {
            return Some("0.0.0.0".into());
        }
        if a.is_loopback() {
            return Some(format!("{a} (loopback)"));
        }
        let o = a.octets();
        if o[0] == 146 && o[1] == 112 && o[2] == 61 && (104..=110).contains(&o[3]) {
            return Some(format!("{a} (Cisco block page)"));
        }
        if o == [94, 140, 14, 33] {
            return Some(format!("{a} (AdGuard block page)"));
        }
        if o == [51, 15, 69, 11] {
            return Some(format!("{a} (DNS4EU block page)"));
        }
    }
    None
}

/// Filter lookups get a shorter leash: a filtering resolver answers from policy at once.
fn filter_timeout(timeout: Duration) -> Duration {
    timeout.min(Duration::from_millis(1500))
}

/// Run every probe over `ex`. Blocking categories the run left off are reported as not tested.
pub fn probe(resolver_id: &str, via: &str, ex: &mut dyn Exchanger, timeout: Duration, sets: &FilterSets) -> ProbeReport {
    let started = std::time::Instant::now();
    let mut c = Ctx::new(ex, timeout);
    let mut rep = ProbeReport { resolver_id: resolver_id.into(), via: via.into(), ..Default::default() };

    // DNSSEC validation: a deliberately broken zone must fail, a signed one should set AD.
    // Random labels keep every probe out of caches, including any transparent DNS proxy
    // on the path, so answers come from the resolver under test.
    let bogus_name = format!("ub{}.dnssec-failed.org", rand_label(10));
    let signed_name = format!("ub{}.ietf.org", rand_label(10));
    let bogus = c.ask(&QuerySpec::new(&bogus_name, dns::TYPE_A).with_edns(|e| e.dnssec_ok = true));
    let signed = c.ask(&QuerySpec::new(&signed_name, dns::TYPE_A).with_edns(|e| e.dnssec_ok = true));
    rep.checks.push(match (&bogus, &signed) {
        // A repaired or vanished test zone would make every resolver look like it doesn't validate.
        _ if sets.zones.bogus_fails == Some(false) => check(
            "dnssec",
            Status::Unknown,
            None,
            "Inconclusive",
            "dnssec-failed.org no longer fails validation at an unfiltered validating resolver, so it can't show validation",
        ),
        // SERVFAIL on the broken zone means validation only if a signed name still resolves:
        // a resolver that can't recurse at all SERVFAILs both.
        (Ok(b), Ok(s)) if b.rcode == dns::RCODE_SERVFAIL && s.rcode != dns::RCODE_SERVFAIL => {
            let ev = format!("{bogus_name} → {}; {signed_name} → {}", summary(b), summary(s));
            if s.ad() {
                check("dnssec", Status::Pass, Some(true), "Validates", ev)
            } else {
                check("dnssec", Status::Pass, Some(true), "Validates (no AD bit)", ev)
            }
        }
        (Ok(b), s) if b.rcode == dns::RCODE_SERVFAIL => check(
            "dnssec",
            Status::Unknown,
            None,
            "Inconclusive",
            format!(
                "{bogus_name} → {}, but the signed {signed_name} → {} too",
                summary(b),
                s.as_ref().map(summary).unwrap_or_else(|e| e.to_string())
            ),
        ),
        (Ok(b), _) if b.rcode == dns::RCODE_NOERROR || b.rcode == dns::RCODE_NXDOMAIN => {
            check("dnssec", Status::Fail, Some(false), "Doesn't validate", format!("{bogus_name} → {} (bogus data returned)", summary(b)))
        }
        (Ok(b), _) => check("dnssec", Status::Unknown, None, "Inconclusive", format!("{bogus_name} → {}", summary(b))),
        (Err(e), _) => unknown("dnssec", e),
    });

    // EDNS(0) presence and advertised payload size.
    match &signed {
        Ok(m) => rep.checks.push(edns0_check(&signed_name, m)),
        Err(e) => rep.checks.push(unknown("edns0", e)),
    }

    // EDNS version negotiation (RFC 6891 §6.1.3): EDNS(1) must get BADVERS.
    match c.ask(&QuerySpec::new(format!("ub{}.github.io", rand_label(10)), dns::TYPE_A).with_edns(|e| e.version = 1)) {
        Ok(m) => rep.checks.push(edns_version_check(&m)),
        Err(e) => rep.checks.push(unknown("edns_version", &e)),
    }

    // DNS Cookies (RFC 7873) and NSID (RFC 5001) in one exchange.
    let client_cookie: [u8; 8] = crate::unpredictable();
    match c.ask(&QuerySpec::new(format!("ub{}.github.io", rand_label(10)), dns::TYPE_A).with_edns(|e| {
        e.cookie = Some(client_cookie);
        e.nsid = true;
    })) {
        Ok(m) => {
            rep.nsid = m.nsid().map(|n| crate::forwarder::clean(&n)).filter(|n| !n.is_empty());
            let (cookies, nsid) = cookie_nsid_checks(&m, &client_cookie, rep.nsid.as_deref(), via);
            rep.checks.push(cookies);
            rep.checks.push(nsid);
        }
        Err(e) => {
            rep.checks.push(unknown("cookies", &e));
            rep.checks.push(unknown("nsid", &e));
        }
    }

    // Anycast site identity via CHAOS TXT.
    for name in ["id.server", "hostname.bind"] {
        if let Ok(m) = c.ask(&QuerySpec::chaos_txt(name))
            && let Some(t) = m.txt_answers().into_iter().map(|t| crate::forwarder::clean(&t)).find(|t| !t.is_empty())
        {
            rep.pop = Some(t);
            break;
        }
    }
    if let Some(p) = &rep.pop {
        rep.checks.push(check("pop", Status::Info, Some(true), p.clone(), format!("CH TXT id.server → \"{p}\"")));
    }

    // Egress address and EDNS Client Subnet, as seen by several authoritative operators.
    // Resolvers send ECS selectively (OpenDNS and Quad9 keep a list of CDNs; Cloudflare
    // sends a short prefix to Akamai alone), so one echo shows one point of the policy.
    let echoes: Vec<(&Echoer, Result<dns::Message, XErr>)> =
        ECS_ECHOERS.iter().map(|e| (e, c.ask(&QuerySpec::new(e.name, dns::TYPE_TXT)))).collect();
    let mut unanswered = Vec::new();
    for (e, r) in &echoes {
        match r {
            Ok(m) => {
                rep.ecs_by_authority.insert(e.label.to_string(), (e.parse)(m));
                // Google's echo also lists the resolver's egress addresses.
                if e.label == "Google" {
                    rep.egress.extend(m.txt_answers().into_iter().filter(|t| t.parse::<IpAddr>().is_ok()));
                }
            }
            Err(err) => unanswered.push((e.label, err)),
        }
    }
    // The two views older runs stored, still read by the UI for them.
    rep.ecs = rep.ecs_by_authority.get("Google").cloned().flatten();
    rep.ecs_akamai = rep.ecs_by_authority.get("Akamai").cloned().flatten();
    rep.checks.push(ecs_check(&rep.ecs_by_authority, &unanswered));
    if rep.egress.is_empty()
        && let Ok(m) = c.ask(&QuerySpec::new("whoami.akamai.net", dns::TYPE_A))
    {
        rep.egress.extend(m.ipv4_answers().iter().map(|a| a.to_string()));
    }

    // QNAME minimisation (RFC 9156), via internet.nl's test zone.
    match c.ask(&QuerySpec::new("qnamemintest.internet.nl", dns::TYPE_TXT)) {
        Ok(m) => rep.checks.push(qmin_check(&m)),
        Err(e) => rep.checks.push(unknown("qmin", &e)),
    }

    // NXDOMAIN integrity: a name that cannot exist must stay nonexistent.
    let nx = format!("ub{}.com", rand_label(14));
    match c.ask(&QuerySpec::new(&nx, dns::TYPE_A)) {
        Ok(m) if m.rcode == dns::RCODE_NXDOMAIN => {
            rep.checks.push(check("nxdomain", Status::Pass, Some(true), "Honest", format!("{nx} → NXDOMAIN")))
        }
        Ok(m) if !m.ipv4_answers().is_empty() => rep.checks.push(check(
            "nxdomain",
            Status::Fail,
            Some(false),
            "Rewrites NXDOMAIN",
            format!("{nx} → {} (nonexistent name answered: ad or search redirection)", summary(&m)),
        )),
        Ok(m) => rep.checks.push(check("nxdomain", Status::Unknown, None, "Inconclusive", format!("{nx} → {}", summary(&m)))),
        Err(e) => rep.checks.push(unknown("nxdomain", &e)),
    }

    // DNS rebinding protection: public names that point at private addresses.
    rep.checks.push(rebind_check(&mut c, &sets.zones));

    // Extended DNS Errors: did any failure carry an RFC 8914 code?
    let emits_ede = matches!(&bogus, Ok(b) if !b.ede().is_empty());
    rep.checks.push(if emits_ede {
        check(
            "ede",
            Status::Pass,
            Some(true),
            "Emits EDE",
            format!("{bogus_name} carried {}", bogus.as_ref().map(ede_text).unwrap_or_default()),
        )
    } else if bogus.is_ok() {
        check("ede", Status::Info, Some(false), "None seen", "no Extended DNS Error on a DNSSEC failure")
    } else {
        check("ede", Status::Unknown, None, "Couldn't test", "")
    });

    // Filtering categories.
    let mut styles: BTreeMap<String, usize> = BTreeMap::new();
    for (cat, domains, source) in &sets.categories {
        let is_threat = matches!(cat.as_str(), "malware" | "phishing");
        let key: &'static str = match cat.as_str() {
            "malware" => "filter_malware",
            "phishing" => "filter_phishing",
            "ads" => "filter_ads",
            "adult" => "filter_adult",
            _ => "filter_other",
        };
        let fc = test_category(c.ex, domains, source, filter_timeout(timeout));
        for s in fc.samples.iter().filter(|s| s.blocked == Some(true)) {
            *styles.entry(s.how.split(" (").next().unwrap_or(&s.how).to_string()).or_default() += 1;
        }
        let (status, present, value) = if fc.tested == 0 {
            (Status::Unknown, None, "Couldn't test".to_string())
        } else if cat == "ads" && !enough_decided(fc.tested, domains.len()) {
            (Status::Unknown, None, "Inconclusive".to_string())
        } else {
            // Vendor test names are mostly blocked only by their own vendor, so one blocked name confirms the filter
            // and a count of them says nothing about coverage (that is the live-feed check). Ad hosts are a common
            // list, so those need half and keep their count.
            let ads = cat == "ads";
            let present = if ads { fc.blocked * 2 >= fc.tested } else { fc.blocked > 0 };
            let status = match (is_threat, present) {
                (true, true) => Status::Pass,
                (true, false) => Status::Fail,
                _ => Status::Info,
            };
            let value = match (ads, present) {
                (true, _) => format!("{}/{} blocked", fc.blocked, fc.tested),
                (false, true) => "Confirmed".into(),
                (false, false) => "Not seen".into(),
            };
            (status, Some(present), value)
        };
        let blocked: Vec<String> =
            fc.samples.iter().filter(|s| s.blocked == Some(true)).map(|s| format!("{} → {}", s.domain, s.how)).take(3).collect();
        let mut evidence = format!("{source} · {}", blocked.join("; "));
        if value == "Inconclusive" {
            evidence = format!("too few names answered ({} of {}) · {evidence}", fc.tested, domains.len());
        }
        rep.checks.push(check(key, status, present, value, evidence));
        rep.filtering.insert(cat.clone(), fc);
    }
    for (cat, key) in [("malware", "filter_malware"), ("phishing", "filter_phishing"), ("ads", "filter_ads"), ("adult", "filter_adult")] {
        if !sets.categories.iter().any(|(c, _, _)| c == cat) {
            let why = sets.untested.iter().find(|(c, _)| c == cat).map_or("not in this run's test plan", |(_, why)| why.as_str());
            rep.checks.push(check(key, Status::Unknown, None, "Not tested", why));
        }
    }
    rep.block_style = styles.into_iter().max_by_key(|(_, n)| *n).map(|(s, _)| s);

    rep.duration_ms = started.elapsed().as_secs_f64() * 1000.0;
    rep
}

/// Whether enough of a category's `total` names were decided to call it: at least two (or all, if fewer were
/// asked) and at least half.
fn enough_decided(decided: usize, total: usize) -> bool {
    decided >= 2.min(total) && decided * 2 >= total
}

/// Look up each of `domains` over `ex` and classify the answer: blocked, resolved, or no usable answer.
pub fn test_category(ex: &mut dyn Exchanger, domains: &[String], source: &str, timeout: Duration) -> FilterCategory {
    let mut c = Ctx::new(ex, timeout);
    let mut fc = FilterCategory { source: source.into(), ..Default::default() };
    let mut timeouts = 0;
    for d in domains {
        // Repeated timeouts mean the path stopped answering; don't wait out the rest.
        if timeouts >= 3 {
            fc.samples.push(FilterSample { domain: d.clone(), blocked: None, how: "skipped after 3 timeouts in a row".into() });
            continue;
        }
        let s = match c.ask(&QuerySpec::new(d.as_str(), dns::TYPE_A)) {
            Ok(m) => {
                timeouts = 0;
                match c.block_signal(&m) {
                    Some(how) => FilterSample { domain: d.clone(), blocked: Some(true), how },
                    None if m.rcode == dns::RCODE_REFUSED => {
                        FilterSample { domain: d.clone(), blocked: None, how: format!("REFUSED, and so was {REFUSE_CONTROL}") }
                    }
                    // SERVFAIL and the like say the lookup failed, not what the resolver's policy is.
                    None if m.rcode != dns::RCODE_NOERROR => FilterSample { domain: d.clone(), blocked: None, how: summary(&m) },
                    None => FilterSample { domain: d.clone(), blocked: Some(false), how: summary(&m) },
                }
            }
            Err(e) => {
                timeouts += (e == XErr::Timeout) as u32;
                FilterSample { domain: d.clone(), blocked: None, how: e.to_string() }
            }
        };
        if let Some(b) = s.blocked {
            fc.tested += 1;
            fc.blocked += b as usize;
        }
        fc.samples.push(s);
    }
    fc
}

/// Keep only names an unfiltered baseline resolves to routable addresses. Stops after 3 timeouts in a row, which mean
/// the baseline stopped answering.
pub fn validate_live(baseline: &mut dyn Exchanger, candidates: &[String], want: usize, timeout: Duration) -> Vec<String> {
    let mut c = Ctx::new(baseline, timeout);
    let mut live = Vec::new();
    let mut timeouts = 0;
    for d in candidates {
        if live.len() >= want || timeouts >= 3 {
            break;
        }
        match c.ask(&QuerySpec::new(d.as_str(), dns::TYPE_A)) {
            Ok(m) => {
                timeouts = 0;
                if m.rcode == dns::RCODE_NOERROR && block_signal(&m).is_none() && !m.ipv4_answers().is_empty() {
                    live.push(d.clone());
                }
            }
            Err(e) => timeouts += (e == XErr::Timeout) as u32,
        }
    }
    live
}

/// A public authoritative name that answers with the EDNS Client Subnet it received.
struct Echoer {
    label: &'static str,
    name: &'static str,
    parse: fn(&dns::Message) -> Option<String>,
}

/// Verified echoers, in label order. Each one's record format is in its parser.
const ECS_ECHOERS: &[Echoer] = &[
    Echoer { label: "Akamai", name: "whoami.ds.akahelp.net", parse: akahelp_ecs },
    Echoer { label: "Fastly", name: "whoami.fastly.net", parse: fastly_ecs },
    Echoer { label: "Google", name: "o-o.myaddr.l.google.com", parse: google_ecs },
    Echoer { label: "PowerDNS", name: "whoami-ecs.lua.powerdns.org", parse: powerdns_ecs },
];

/// The ECS check from what each authority saw (`seen`: subnet, or `None` for an answer
/// without one) and the authorities whose test didn't answer.
fn ecs_check(seen: &BTreeMap<String, Option<String>>, unanswered: &[(&str, &XErr)]) -> Check {
    if seen.is_empty() {
        let detail = match unanswered {
            [] => "no ECS echo service configured".to_string(),
            _ => unanswered.iter().map(|(who, e)| format!("{who}'s test didn't answer: {e}")).collect::<Vec<_>>().join("; "),
        };
        return check("ecs", Status::Unknown, None, "Couldn't test", detail);
    }
    let detail = seen
        .iter()
        .map(|(who, v)| match v {
            Some(s) => format!("{who}'s nameservers saw ECS {s}"),
            None => format!("{who}'s nameservers saw no client subnet"),
        })
        .chain(unanswered.iter().map(|(who, _)| format!("{who}'s test didn't answer")))
        .collect::<Vec<_>>()
        .join("; ");
    let sent: Vec<&String> = seen.values().flatten().collect();
    let mut lens: Vec<u8> = sent.iter().filter_map(|s| s.rsplit('/').next()?.parse().ok()).collect();
    lens.sort_unstable();
    lens.dedup();
    let lens = lens.iter().map(|l| format!("/{l}")).collect::<Vec<_>>().join(", ");
    if sent.is_empty() && seen.len() < 2 && !unanswered.is_empty() {
        // One authority saw nothing and the rest didn't answer: too little to call a selective sender a non-sender.
        check("ecs", Status::Unknown, None, "Inconclusive", detail)
    } else if sent.is_empty() {
        check("ecs", Status::Info, Some(false), "Not sent", detail)
    } else if sent.len() == seen.len() {
        check("ecs", Status::Info, Some(true), format!("Sends {lens}"), detail)
    } else {
        check("ecs", Status::Info, Some(true), "Selective", detail)
    }
}

/// "203.0.113.0/24": an address and a prefix length.
fn is_prefix(s: &str) -> bool {
    s.split_once('/').is_some_and(|(addr, len)| match (addr.parse::<IpAddr>(), len.parse::<u8>()) {
        (Ok(IpAddr::V4(_)), Ok(l)) => l <= 32,
        (Ok(IpAddr::V6(_)), Ok(l)) => l <= 128,
        _ => false,
    })
}

/// The ECS that Google's myaddr saw, from a TXT string `edns0-client-subnet 203.0.113.0/24`
/// (absent when none was sent); the other TXT strings are the egress addresses.
fn google_ecs(m: &dns::Message) -> Option<String> {
    m.txt_answers().iter().find_map(|t| t.strip_prefix("edns0-client-subnet ")).map(str::trim).filter(|s| is_prefix(s)).map(str::to_string)
}

/// The ECS that Akamai's whoami saw, from TXT strings like `"ecs" "203.0.113.120/29/24"`
/// (address / source prefix / scope), as "203.0.113.120/29".
fn akahelp_ecs(m: &dns::Message) -> Option<String> {
    m.answers.iter().find_map(|r| match &r.data {
        dns::RData::Txt(parts) if parts.len() >= 2 && parts[0] == "ecs" => {
            let mut it = parts[1].split('/');
            let (addr, len) = (it.next()?, it.next()?);
            let s = format!("{addr}/{len}");
            is_prefix(&s).then_some(s)
        }
        _ => None,
    })
}

/// The ECS that Fastly's whoami saw, from a TXT string `resolver: 198.51.100.7, subnet:
/// 203.0.113.0/24`; the string stops after the resolver when none was sent.
fn fastly_ecs(m: &dns::Message) -> Option<String> {
    m.txt_answers().iter().find_map(|t| t.split_once("subnet: ").map(|(_, s)| s.trim())).filter(|s| is_prefix(s)).map(str::to_string)
}

/// The ECS that PowerDNS's whoami saw, from a TXT string `ip: 198.51.100.7, netmask:
/// 203.0.113.0/24`, or `netmask: no ECS` when none was sent.
fn powerdns_ecs(m: &dns::Message) -> Option<String> {
    m.txt_answers().iter().find_map(|t| t.split_once("netmask: ").map(|(_, s)| s.trim())).filter(|s| is_prefix(s)).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(strings: &[&[&str]]) -> dns::Message {
        dns::Message {
            flags: 0,
            rcode: dns::RCODE_NOERROR,
            qname: "whoami.example".into(),
            answers: strings
                .iter()
                .map(|parts| dns::Record {
                    name: "whoami.example".into(),
                    rtype: dns::TYPE_TXT,
                    ttl: 0,
                    data: dns::RData::Txt(parts.iter().map(|s| s.to_string()).collect()),
                })
                .collect(),
            authority: vec![],
            opt: None,
        }
    }

    #[test]
    fn edns_checks_need_a_meaningful_rcode() {
        let msg = |rcode, opt: bool| {
            let mut m = txt(&[]);
            m.rcode = rcode;
            m.opt = opt.then(|| dns::OptRecord { udp_size: 1232, version: 0, dnssec_ok: false, options: vec![] });
            m
        };
        let e0 = |rcode, opt| edns0_check("x.example", &msg(rcode, opt)).status;
        assert_eq!(e0(dns::RCODE_SERVFAIL, true), Status::Pass);
        assert_eq!(e0(dns::RCODE_NOERROR, false), Status::Fail);
        assert_eq!(e0(dns::RCODE_NXDOMAIN, false), Status::Fail);
        let c = edns0_check("x.example", &msg(dns::RCODE_SERVFAIL, false));
        assert_eq!((c.status, c.present, c.value.as_str()), (Status::Unknown, None, "Inconclusive"));
        assert!(c.evidence.starts_with("x.example → "));
        let ev = |rcode| edns_version_check(&msg(rcode, true)).status;
        assert_eq!(ev(dns::RCODE_BADVERS), Status::Pass);
        assert_eq!(ev(dns::RCODE_NOERROR), Status::Fail);
        assert_eq!(ev(dns::RCODE_NXDOMAIN), Status::Fail);
        assert_eq!(ev(dns::RCODE_SERVFAIL), Status::Unknown);
        assert_eq!(edns_version_check(&msg(dns::RCODE_REFUSED, true)).value, "Inconclusive");
    }

    #[test]
    fn ads_need_enough_decided_names() {
        assert!(!enough_decided(1, 6));
        assert!(!enough_decided(2, 6));
        assert!(enough_decided(3, 6));
        assert!(enough_decided(2, 2));
        assert!(enough_decided(1, 1));
        assert!(!enough_decided(1, 2));
    }

    #[test]
    fn qmin_reads_the_answer_word() {
        let q = |t: &str| qmin_check(&txt(&[&[t]])).status;
        assert_eq!(q("HOORAY - QNAME minimisation is enabled on your resolver :)!"), Status::Pass);
        assert_eq!(q("NO - QNAME minimisation is NOT enabled on your resolver :("), Status::Fail);
        assert_eq!(q("NOERROR something else"), Status::Unknown);
        assert_eq!(q("NODATA"), Status::Unknown);
        assert_eq!(qmin_check(&txt(&[])).status, Status::Unknown);
    }

    #[test]
    fn cookies_absent_over_encrypted_transport_are_not_a_verdict() {
        let cookie = [7u8; 8];
        let msg = |rcode, opts: Vec<(u16, Vec<u8>)>| {
            let mut m = txt(&[]);
            m.rcode = rcode;
            m.opt = Some(dns::OptRecord { udp_size: 1232, version: 0, dnssec_ok: false, options: opts });
            m
        };
        let run = |m: &dns::Message, nsid: Option<&str>, via| {
            let (c, n) = cookie_nsid_checks(m, &cookie, nsid, via);
            ((c.status, c.value), (n.status, n.value))
        };
        let bare = msg(dns::RCODE_NOERROR, vec![]);
        let (c, n) = run(&bare, None, "UDP");
        assert_eq!((c, n), ((Status::Info, "Not supported".into()), (Status::Info, "Not returned".into())));
        let (c, n) = run(&bare, None, "DoH");
        assert_eq!((c, n), ((Status::Unknown, "Not seen over DoH".into()), (Status::Unknown, "Not seen over DoH".into())));
        assert_eq!(run(&bare, None, "DoT").0, (Status::Unknown, "Not seen over DoT".into()));
        assert_eq!(run(&bare, None, "TCP").0, (Status::Info, "Not supported".into()));
        let failed = msg(dns::RCODE_SERVFAIL, vec![]);
        assert_eq!(run(&failed, None, "UDP").0, (Status::Unknown, "Inconclusive".into()));
        assert_eq!(run(&msg(dns::RCODE_REFUSED, vec![]), None, "DoH").1, (Status::Unknown, "Inconclusive".into()));
        // A cookie that came back counts on any transport.
        let mut v = cookie.to_vec();
        v.extend_from_slice(&[1; 8]);
        let ok = msg(dns::RCODE_NOERROR, vec![(dns::OPT_COOKIE, v)]);
        assert_eq!(run(&ok, Some("pop1"), "DoH"), ((Status::Pass, "Server cookie".into()), (Status::Info, "pop1".into())));
    }

    #[test]
    fn rebinding_verdict_follows_the_ranges() {
        let v = |rows: &[(&str, Option<bool>)], zone: bool| {
            rebind_verdict(rows, (!zone).then_some("this resolver doesn't resolve the sslip.io test names"))
                .map(|c| (c.status, c.present, c.evidence))
        };
        assert_eq!(v(&[("loopback", None)], false), None);
        assert_eq!(
            v(&[("loopback", Some(true)), ("10/8", Some(true))], true),
            Some((Status::Info, Some(true), "stripped: loopback, 10/8".into()))
        );
        assert_eq!(
            v(&[("loopback", Some(false)), ("10/8", None)], true),
            Some((Status::Info, Some(false), "returned unfiltered: loopback; inconclusive: 10/8".into()))
        );
        // A filter that covers some ranges is neither present nor absent.
        assert_eq!(
            v(&[("loopback", Some(true)), ("CGNAT", Some(false))], true),
            Some((Status::Partial, None, "returned unfiltered: CGNAT; stripped: loopback".into()))
        );
        // A blocked test zone leaves loopback alone: that alone doesn't show private addresses are filtered.
        let (_, present, evidence) = v(&[("loopback", Some(true))], false).unwrap();
        assert_eq!(present, None);
        assert_eq!(rebind_verdict(&[("loopback", Some(true))], Some("x")).unwrap().value, "Filters loopback");
        assert!(evidence.ends_with("only loopback tested (this resolver doesn't resolve the sslip.io test names)"));
    }

    #[test]
    fn stripped_reads_the_answer_and_the_rcode() {
        let a = |rcode, addr: Option<Ipv4Addr>| dns::Message {
            flags: 0,
            rcode,
            qname: "t.example".into(),
            answers: addr
                .map(|a| dns::Record { name: "t.example".into(), rtype: dns::TYPE_A, ttl: 0, data: dns::RData::A(a) })
                .into_iter()
                .collect(),
            authority: vec![],
            opt: None,
        };
        let private: IpAddr = Ipv4Addr::new(10, 0, 0, 1).into();
        assert_eq!(stripped(&a(dns::RCODE_NOERROR, Some(Ipv4Addr::new(10, 0, 0, 1))), private), Some(false));
        // Replaced by 0.0.0.0, emptied or refused: all three are a filter at work.
        assert_eq!(stripped(&a(dns::RCODE_NOERROR, Some(Ipv4Addr::UNSPECIFIED)), private), Some(true));
        assert_eq!(stripped(&a(dns::RCODE_NXDOMAIN, None), private), Some(true));
        assert_eq!(stripped(&a(dns::RCODE_REFUSED, None), private), Some(true));
        assert_eq!(stripped(&a(dns::RCODE_SERVFAIL, None), private), None);
    }

    /// Answers every query with `rcode` and, when given, one A record.
    struct Fixed(u8, Option<[u8; 4]>);

    impl Exchanger for Fixed {
        fn exchange(&mut self, query: &[u8], _timeout: Duration) -> Result<crate::net::Reply, XErr> {
            let mut end = 12;
            while query[end] != 0 {
                end += 1 + query[end] as usize;
            }
            end += 5;
            let mut r = query[..end].to_vec();
            r[2] = 0x81;
            r[3] = 0x80 | self.0;
            r[6..12].copy_from_slice(&[0, self.1.is_some() as u8, 0, 0, 0, 0]);
            if let Some(ip) = self.1 {
                r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 1, 0x2C, 0, 4]);
                r.extend_from_slice(&ip);
            }
            Ok(crate::net::Reply { bytes: r, rtt_ns: 0, user_rtt_ns: 0, kernel_stamp: false, ttl: None })
        }
    }

    #[test]
    fn a_failed_lookup_is_not_a_filter_verdict() {
        let run = |mut ex: Fixed| test_category(&mut ex, &["t.example".to_string()], "test", Duration::from_millis(50));
        let servfail = run(Fixed(dns::RCODE_SERVFAIL as u8, None));
        assert_eq!((servfail.tested, servfail.blocked, servfail.samples[0].blocked), (0, 0, None));
        let nx = run(Fixed(dns::RCODE_NXDOMAIN as u8, None));
        assert_eq!((nx.tested, nx.blocked, nx.samples[0].blocked), (1, 1, Some(true)));
        let ok = run(Fixed(dns::RCODE_NOERROR as u8, Some([203, 0, 113, 9])));
        assert_eq!((ok.tested, ok.blocked, ok.samples[0].blocked), (1, 0, Some(false)));
    }

    /// Refuses every name but the control, which it answers unless `refuse_all`.
    struct RefuseTestNames {
        refuse_all: bool,
    }

    impl Exchanger for RefuseTestNames {
        fn exchange(&mut self, query: &[u8], timeout: Duration) -> Result<crate::net::Reply, XErr> {
            let control = query[12..].starts_with(b"\x07example\x03com\x00");
            let mut answer = if control && !self.refuse_all {
                Fixed(dns::RCODE_NOERROR as u8, Some([93, 184, 215, 14]))
            } else {
                Fixed(dns::RCODE_REFUSED as u8, None)
            };
            answer.exchange(query, timeout)
        }
    }

    #[test]
    fn a_test_name_is_dead_only_when_the_baseline_answers_it_abnormally() {
        let names = ["t.example".to_string()];
        let dead = |mut ex: Fixed| dead_names(&mut ex, &names, Duration::from_millis(50), &|| false);
        assert_eq!(dead(Fixed(dns::RCODE_NXDOMAIN as u8, None)), names);
        assert_eq!(dead(Fixed(dns::RCODE_NOERROR as u8, None)), names);
        assert_eq!(dead(Fixed(dns::RCODE_NOERROR as u8, Some([0, 0, 0, 0]))), names);
        assert!(dead(Fixed(dns::RCODE_NOERROR as u8, Some([203, 0, 113, 9]))).is_empty());
        let zones = check_zones(&mut Fixed(dns::RCODE_SERVFAIL as u8, None), Duration::from_millis(50));
        assert_eq!((zones.bogus_fails, zones.loopback, zones.sslip), (Some(true), Some(false), Some(false)));
    }

    /// Answers every query with a normal address, or times out, and counts the queries.
    struct Counting(std::sync::Arc<std::sync::atomic::AtomicUsize>, bool);

    impl Exchanger for Counting {
        fn exchange(&mut self, query: &[u8], timeout: Duration) -> Result<crate::net::Reply, XErr> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.1 {
                return Err(XErr::Timeout);
            }
            Fixed(dns::RCODE_NOERROR as u8, Some([203, 0, 113, 9])).exchange(query, timeout)
        }
    }

    #[test]
    fn the_name_checks_stop_when_told_to_or_when_the_baseline_stops_answering() {
        let names: Vec<String> = (0..5).map(|i| format!("t{i}.example")).collect();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ask = |timeout: bool, stop_after: usize| {
            asked.store(0, std::sync::atomic::Ordering::Relaxed);
            let seen = asked.clone();
            let dead = dead_names(&mut Counting(asked.clone(), timeout), &names, Duration::from_millis(50), &|| {
                seen.load(std::sync::atomic::Ordering::Relaxed) >= stop_after
            });
            (dead, asked.load(std::sync::atomic::Ordering::Relaxed))
        };
        assert_eq!(ask(false, 1), (vec![], 1));
        assert_eq!(ask(false, 99), (vec![], 5));
        // A timeout on the first name ends the checks; the names are kept.
        assert_eq!(ask(true, 99), (vec![], 1));
    }

    #[test]
    fn a_refusal_blocks_only_when_the_control_name_is_answered() {
        let run =
            |refuse_all| test_category(&mut RefuseTestNames { refuse_all }, &["t.example".to_string()], "test", Duration::from_millis(50));
        let filter = run(false);
        assert_eq!((filter.tested, filter.blocked, filter.samples[0].blocked), (1, 1, Some(true)));
        let limited = run(true);
        assert_eq!((limited.tested, limited.samples[0].blocked), (0, None));
        assert_eq!(limited.samples[0].how, "REFUSED, and so was example.com");
    }

    #[test]
    fn echoers_parse_their_record_formats() {
        assert_eq!(google_ecs(&txt(&[&["172.253.210.16"], &["edns0-client-subnet 203.0.113.0/24"]])).as_deref(), Some("203.0.113.0/24"));
        assert_eq!(google_ecs(&txt(&[&["2400:cb00:354:1024::ac44:f0d"]])), None);
        assert_eq!(
            akahelp_ecs(&txt(&[&["ns", "172.70.33.96"], &["ecs", "203.0.113.120/29/24"], &["ip", "203.0.113.121"]])).as_deref(),
            Some("203.0.113.120/29")
        );
        assert_eq!(akahelp_ecs(&txt(&[&["ns", "2001:49d0:3403:4:9999::229"]])), None);
        assert_eq!(fastly_ecs(&txt(&[&["resolver: 172.253.8.154, subnet: 203.0.113.0/24"]])).as_deref(), Some("203.0.113.0/24"));
        assert_eq!(fastly_ecs(&txt(&[&["resolver: 172.71.221.135"]])), None);
        assert_eq!(powerdns_ecs(&txt(&[&["ip: 2607:f8b0:4004:c06::129, netmask: 203.0.113.0/24"]])).as_deref(), Some("203.0.113.0/24"));
        assert_eq!(powerdns_ecs(&txt(&[&["ip: 104.22.108.80, netmask: no ECS"]])), None);
    }

    #[test]
    fn ecs_summary_tells_selective_from_everywhere_and_never() {
        let seen =
            |pairs: &[(&str, Option<&str>)]| pairs.iter().map(|(k, v)| (k.to_string(), v.map(str::to_string))).collect::<BTreeMap<_, _>>();
        let all = ecs_check(&seen(&[("Akamai", Some("10.0.0.0/24")), ("Google", Some("10.0.0.0/24"))]), &[]);
        assert_eq!((all.value.as_str(), all.present), ("Sends /24", Some(true)));
        let mixed = ecs_check(&seen(&[("Akamai", Some("10.0.0.120/29")), ("Google", Some("10.0.0.0/24"))]), &[]);
        assert_eq!(mixed.value, "Sends /24, /29");
        let some = ecs_check(&seen(&[("Akamai", Some("10.0.0.120/29")), ("Fastly", None), ("Google", None)]), &[]);
        assert_eq!((some.value.as_str(), some.present), ("Selective", Some(true)));
        assert_eq!(
            some.evidence,
            "Akamai's nameservers saw ECS 10.0.0.120/29; Fastly's nameservers saw no client subnet; Google's nameservers saw no client subnet"
        );
        let none = ecs_check(&seen(&[("Fastly", None), ("Google", None)]), &[("Akamai", &XErr::Timeout)]);
        assert_eq!((none.value.as_str(), none.present), ("Not sent", Some(false)));
        assert!(none.evidence.ends_with("Akamai's test didn't answer"));
        // One silent authority and the rest unanswered can't tell a selective sender from a non-sender.
        let thin = ecs_check(&seen(&[("Google", None)]), &[("Fastly", &XErr::Timeout)]);
        assert_eq!((thin.value.as_str(), thin.status), ("Inconclusive", Status::Unknown));
        let dead = ecs_check(&BTreeMap::new(), &[("Google", &XErr::Timeout)]);
        assert_eq!(dead.status, Status::Unknown);
    }
}
