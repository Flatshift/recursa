//! Network intelligence from public sources, cached on disk.
//!
//! * Team Cymru DNS ([`crate::cymru`]): origin AS, BGP prefix and AS name for an address.
//! * Operator status pages: Cloudflare, Quad9 and Cisco Umbrella (OpenDNS).
//! * GitHub: the number of the latest Recursa release.
//! * Threat feeds for filtering probes: URLhaus (through the malware-filter mirror) and ThreatView (malware).
//!
//! Nothing here runs while a measured phase is active: callers get the cached copy.

use crate::cymru;
use crate::dns::{self, QuerySpec};
use crate::lock;
use crate::net::UdpX;
use crate::regions::{self, Client, Places};
use crate::resolve::Resolve;
use crate::store::Store;
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Semaphore;

const HOUR: i64 = 3_600_000;
/// Largest response body we accept from any source.
const MAX_BODY: usize = 16 << 20;

/// Whether IPv6 carries traffic from this computer, as `vantage["v6"]` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V6State {
    /// An address and a route, and something answered over IPv6.
    Works,
    /// An address and a route, but nothing answered over IPv6.
    Dead,
    /// No global IPv6 address or route.
    Missing,
}

impl V6State {
    pub fn as_str(self) -> &'static str {
        match self {
            V6State::Works => "works",
            V6State::Dead => "dead",
            V6State::Missing => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "works" => V6State::Works,
            "dead" => V6State::Dead,
            "none" => V6State::Missing,
            _ => return None,
        })
    }

    /// The `ipv6_reachable` flag stored runs and the UI read.
    pub fn reachable(self) -> bool {
        self == V6State::Works
    }
}

/// The system resolvers to use given the IPv6 state. Where IPv6 doesn't work the IPv6 ones are dropped: they can't be
/// reached and each costs its timeouts before an IPv4 one is tried. An all-IPv6 list stays as it is, since nothing else
/// would be left to ask.
fn usable_system(state: V6State, system: &[IpAddr]) -> Vec<IpAddr> {
    let v4: Vec<IpAddr> = system.iter().copied().filter(IpAddr::is_ipv4).collect();
    if state == V6State::Works || v4.is_empty() { system.to_vec() } else { v4 }
}

pub struct Intel {
    http: reqwest::Client,
    /// HTTP/1.1 only, for the Check My DNS websocket ([`crate::rov`]).
    pub ws: reqwest::Client,
    store: Arc<Store>,
    measuring: Arc<AtomicBool>,
    /// The system resolvers, which carry the Team Cymru questions.
    system: Arc<RwLock<Vec<IpAddr>>>,
    /// Bounds concurrent outbound requests so a run's intel phase stays polite.
    permits: Semaphore,
    /// Held for reading by each download while it runs and stores its result, and for writing by Settings › Data's
    /// clears: nothing downloaded lands after a clear or starts during one.
    pub(crate) fetches: Arc<tokio::sync::RwLock<()>>,
}

/// One threat feed's usable hosts, and when it was downloaded (Unix ms; none if it never was).
#[derive(Default)]
pub struct Feed {
    pub hosts: Vec<String>,
    pub fetched_at: Option<i64>,
}

/// Shared-hosting suffixes: a malicious page on one of these doesn't make the whole
/// platform blockable, so such names are useless for testing DNS filters.
const SHARED_HOSTING: &[&str] = &[
    "amazonaws.com",
    "cloudfront.net",
    "github.io",
    "githubusercontent.com",
    "googleapis.com",
    "firebaseapp.com",
    "web.app",
    "pages.dev",
    "workers.dev",
    "vercel.app",
    "netlify.app",
    "blogspot.com",
    "weebly.com",
    "wixsite.com",
    "webflow.io",
    "r2.dev",
    "azurewebsites.net",
    "windows.net",
    "ipfs.io",
    "dweb.link",
    "glitch.me",
    "square.site",
    "google.com",
    "microsoft.com",
    "sharepoint.com",
    "office.com",
    "live.com",
    "dropbox.com",
    "canva.site",
    "framer.app",
    "godaddysites.com",
    "mystrikingly.com",
    "replit.app",
    "onrender.com",
    "herokuapp.com",
    "surge.sh",
];

fn valid_host(h: &str) -> bool {
    h.len() <= 253
        && h.contains('.')
        && h.parse::<IpAddr>().is_err()
        && h.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
        && h.split('.').all(|l| !l.is_empty() && l.len() <= 63)
        && !SHARED_HOSTING.iter().any(|s| h.strip_suffix(s).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')))
}

/// The usable hosts in a feed of URLs or bare hostnames, one per line; `#` lines are comments.
fn feed_hosts(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.parse::<http::Uri>().ok())
        .filter_map(|u| u.host().map(|h| h.trim_end_matches('.').to_ascii_lowercase()))
        .filter(|h| valid_host(h))
}

impl Intel {
    pub fn new(store: Arc<Store>, measuring: Arc<AtomicBool>, system: Arc<RwLock<Vec<IpAddr>>>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(crate::USER_AGENT)
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(3))
            .build()
            .expect("http client");
        let fetches = Arc::new(tokio::sync::RwLock::new(()));
        Intel { http, ws: crate::rov::client(), store, measuring, system, permits: Semaphore::new(8), fetches }
    }

    async fn get_bytes(&self, url: &str) -> Option<bytes::Bytes> {
        let _permit = self.permits.acquire().await.ok()?;
        let mut r = self.http.get(url).send().await.ok()?;
        if !r.status().is_success() || r.content_length().is_some_and(|n| n as usize > MAX_BODY) {
            return None;
        }
        // Read in pieces: a chunked reply has no length to check up front, and must not fill memory first.
        let mut body = bytes::BytesMut::new();
        while let Some(chunk) = r.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_BODY {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        Some(body.freeze())
    }

    async fn get_json(&self, url: &str) -> Option<Value> {
        serde_json::from_slice(&self.get_bytes(url).await?).ok()
    }

    async fn get_text(&self, url: &str) -> Option<String> {
        String::from_utf8(self.get_bytes(url).await?.to_vec()).ok()
    }

    /// Fresh cache hit, else fetch (unless measuring), else stale cache.
    async fn cached<F>(&self, key: &str, max_age: i64, fetch: F) -> Option<(Value, i64)>
    where
        F: std::future::Future<Output = Option<Value>>,
    {
        if let Some(hit) = self.store.cache_get(key, max_age) {
            return Some(hit);
        }
        if !self.measuring.load(Ordering::SeqCst)
            && !lock::busy()
            && let Ok(_fetching) = self.fetches.try_read()
            && let Some(v) = fetch.await
        {
            self.store.cache_put(key, &v);
            return Some((v, crate::bench::now_ms()));
        }
        self.store.cache_get_any(key)
    }

    /// Ask GitHub for the latest published release if today's answer isn't in yet. Its `latest` leaves out drafts and
    /// pre-releases.
    pub async fn check_release(&self) {
        if !release_due(&self.store) {
            return;
        }
        self.cached(RELEASE, 24 * HOUR, async {
            let r = self.get_json("https://api.github.com/repos/Flatshift/recursa/releases/latest").await;
            let tag = r.as_ref().and_then(|r| r["tag_name"].as_str());
            if tag.is_none() {
                self.store.cache_put(RELEASE_FAILED, &Value::Null);
            }
            tag.map(|t| json!(t.strip_prefix('v').unwrap_or(t)))
        })
        .await;
    }

    /// The latest release as last heard from GitHub.
    pub fn latest_release(&self) -> Option<String> {
        self.store.cache_get_any(RELEASE)?.0.as_str().map(str::to_string)
    }

    pub async fn threat_feed(&self) -> Feed {
        let malware = self
            // Kept for a week: the hosts are test names, and the live check drops the ones that are gone.
            .cached("feed:malware", 7 * 24 * HOUR, async {
                // URLhaus's online hosts through the malware-filter mirror (its second host if the first is down), plus
                // ThreatView's high-confidence URLs.
                let urlhaus = async {
                    match self.get_text("https://malware-filter.gitlab.io/malware-filter/urlhaus-filter-domains-online.txt").await {
                        Some(text) => Some(text),
                        None => self.get_text("https://malware-filter.pages.dev/urlhaus-filter-domains-online.txt").await,
                    }
                };
                let (urlhaus, threatview) =
                    tokio::join!(urlhaus, self.get_text("https://threatview.io/Downloads/URL-High-Confidence-Feed.txt"));
                let mut hosts: Vec<String> = urlhaus.iter().chain(&threatview).flat_map(|t| feed_hosts(t)).collect();
                hosts.sort();
                hosts.dedup();
                (!hosts.is_empty()).then(|| json!(hosts))
            })
            .await;
        match malware {
            Some((v, at)) => Feed { hosts: serde_json::from_value(v).unwrap_or_default(), fetched_at: Some(at) },
            None => Feed::default(),
        }
    }

    /// Origin AS and covering prefix from Team Cymru. `None` when the lookup failed; an address no
    /// one announces is `Some((None, None))`.
    async fn origin(&self, ip: IpAddr) -> Option<(Option<u64>, Option<String>)> {
        let res = Resolve::new(self.system.read().unwrap().clone());
        let found = tokio::task::spawn_blocking(move || cymru::origin_of(&res, ip)).await.ok()?.ok()?;
        Some((found.as_ref().map(|o| u64::from(o.asn)), found.map(|o| o.prefix)))
    }

    /// `asn_of`, or the address alone when the lookup failed.
    async fn ip_info(&self, ip: IpAddr) -> Value {
        match self.asn_of(ip).await {
            Value::Null => json!({ "ip": ip.to_string() }),
            v => v,
        }
    }

    /// Origin AS, holder and prefix for one address. Null when the lookup failed and nothing is cached, including a holder name that could not be looked up.
    pub async fn asn_of(&self, ip: IpAddr) -> Value {
        let key = format!("asn:{ip}");
        self.cached(&key, 24 * HOUR, async {
            let (asn, prefix) = self.origin(ip).await?;
            let holder = match asn {
                Some(a) => self.holder(a).await,
                None => Value::Null,
            };
            // `holder` caches a real "no name" as null and nothing on a failure: a null with no entry is a failure, so
            // it is not cached under the address for a day.
            if let Some(a) = asn
                && holder.is_null()
                && self.store.cache_get_any(&format!("holder:{a}")).is_none()
            {
                return None;
            }
            Some(json!({ "ip": ip.to_string(), "asn": asn, "prefix": prefix, "holder": holder }))
        })
        .await
        .map(|(v, _)| with_brand(&self.store, v))
        .unwrap_or(Value::Null)
    }

    async fn holder(&self, asn: u64) -> Value {
        let key = format!("holder:{asn}");
        self.cached(&key, 7 * 24 * HOUR, async {
            let res = Resolve::new(self.system.read().unwrap().clone());
            let name = tokio::task::spawn_blocking(move || cymru::name_of(&res, u32::try_from(asn).ok()?).ok()).await.ok()??;
            Some(name.map_or(Value::Null, |n| json!(cymru::holder_name(&n))))
        })
        .await
        .map(|(v, _)| v)
        .unwrap_or(Value::Null)
    }

    pub async fn resolver_intel(&self, service: Option<IpAddr>, egress: Option<String>) -> Value {
        let service = match service {
            Some(ip) if !crate::catalog::is_private(&ip) => self.ip_info(ip).await,
            Some(ip) => json!({ "ip": ip.to_string(), "private": true }),
            None => Value::Null,
        };
        let egress = match egress.and_then(|e| e.parse::<IpAddr>().ok()) {
            Some(ip) => self.ip_info(ip).await,
            None => Value::Null,
        };
        json!({ "service": service, "egress": egress })
    }

    /// The client's public address and country code from Cloudflare's HTTPS trace endpoint,
    /// which no DNS interception on the path can alter.
    async fn trace_ip(&self, base: &str) -> Option<(IpAddr, Option<String>)> {
        parse_trace(&self.get_text(&format!("{base}/cdn-cgi/trace")).await?)
    }

    /// The client's public addresses plus their networks. HTTPS first; OpenDNS's
    /// myip over plain DNS as a fallback.
    pub async fn vantage(&self) -> Value {
        let (v4, state) = tokio::join!(self.trace_ip("https://1.1.1.1"), self.v6_state());
        // The IPv6 address is only worth a fetch where IPv6 carries traffic; a failed fetch leaves the state as it is.
        let v6 = if state == V6State::Works { self.trace_ip("https://[2606:4700:4700::1111]").await } else { None };
        // The system list is trimmed before the Team Cymru lookups below, which go through it.
        {
            let mut system = self.system.write().unwrap();
            *system = usable_system(state, &system);
        }
        let (v4, v6, country) = match (v4, v6) {
            (None, None) => {
                let (v4, v6) = self.vantage_dns().await;
                (v4, v6, None)
            }
            (v4, v6) => {
                let country = [&v4, &v6].into_iter().find_map(|t| t.as_ref().and_then(|(_, c)| c.clone()));
                (v4.map(|t| t.0), v6.map(|t| t.0), country)
            }
        };
        let mut out = json!({ "ipv4": v4.map(|i| i.to_string()), "ipv6": v6.map(|i| i.to_string()), "ipv6_reachable": state.reachable(), "v6": state.as_str() });
        if let Some(ip) = v4.or(v6) {
            out["network"] = self.ip_info(ip).await;
        }
        if let Some(code) = country {
            out["geo"] = json!({ "country": code });
        }
        out
    }

    /// The network part of [`Intel::vantage`] for an address already known, for asking again when it came back without an AS.
    pub async fn network_of(&self, ip: IpAddr) -> Value {
        self.ip_info(ip).await
    }

    /// Whether IPv6 works from here. With an address and a route, four attempts run at once, each capped at 1.5 s: a DNS
    /// query to each of two public resolvers and a TCP connect to each one's port 443 (some networks block outbound UDP 53).
    /// Any success is `Works`; a link that has the address but passes nothing is `Dead`.
    pub async fn v6_state(&self) -> V6State {
        if !tokio::task::spawn_blocking(crate::net::ipv6_route).await.unwrap_or(false) {
            return V6State::Missing;
        }
        const WAIT: Duration = Duration::from_millis(1500);
        let udp = |server: &'static str| {
            tokio::task::spawn_blocking(move || -> Option<()> {
                let addr: SocketAddr = server.parse().ok()?;
                let mut x = UdpX::connect(addr).ok()?;
                dns::ask_msg(&mut x, &QuerySpec::new("example.com", dns::TYPE_A), WAIT).ok().map(drop)
            })
        };
        let tcp = |server: &'static str| {
            tokio::task::spawn_blocking(move || -> Option<()> {
                let addr: SocketAddr = server.parse().ok()?;
                std::net::TcpStream::connect_timeout(&addr, WAIT).ok().map(drop)
            })
        };
        let (a, b, c, d) = tokio::join!(
            udp("[2606:4700:4700::1111]:53"),
            udp("[2001:4860:4860::8888]:53"),
            tcp("[2606:4700:4700::1111]:443"),
            tcp("[2001:4860:4860::8888]:443")
        );
        if [a, b, c, d].into_iter().any(|r| r.ok().flatten().is_some()) { V6State::Works } else { V6State::Dead }
    }

    async fn vantage_dns(&self) -> (Option<IpAddr>, Option<IpAddr>) {
        let ask = |server: &'static str, qtype: u16| {
            tokio::task::spawn_blocking(move || -> Option<IpAddr> {
                let addr: SocketAddr = server.parse().ok()?;
                let mut x = UdpX::connect(addr).ok()?;
                let m = dns::ask_msg(&mut x, &QuerySpec::new("myip.opendns.com", qtype), Duration::from_millis(1500)).ok()?;
                if qtype == dns::TYPE_A {
                    m.ipv4_answers().first().map(|a| IpAddr::V4(*a))
                } else {
                    m.ipv6_answers().first().map(|a| IpAddr::V6(*a))
                }
            })
        };
        let (v4, v6) = tokio::join!(ask("208.67.222.222:53", dns::TYPE_A), ask("[2620:119:35::35]:53", dns::TYPE_AAAA));
        (v4.ok().flatten(), v6.ok().flatten())
    }

    pub async fn status(&self, force: bool) -> Value {
        if force
            && !self.measuring.load(Ordering::SeqCst)
            && !lock::busy()
            && let Ok(_fetching) = self.fetches.try_read()
            && let Some(v) = self.fetch_status().await
        {
            self.store.cache_put("status:all", &v);
        }
        match self.cached("status:all", 10 * 60_000, self.fetch_status()).await {
            Some((v, at)) => json!({ "feeds": v, "fetched_at": at }),
            None => json!({ "feeds": [], "fetched_at": null }),
        }
    }

    async fn fetch_status(&self) -> Option<Value> {
        let (cf_sum, cf_inc, q9, um_sum, um_inc) = tokio::join!(
            self.get_json("https://www.cloudflarestatus.com/api/v2/summary.json"),
            self.get_json("https://www.cloudflarestatus.com/api/v2/incidents.json"),
            self.get_json("https://uptime.quad9.net/index.json"),
            self.get_json("https://status.umbrella.cisco.com/api/v2/summary.json"),
            self.get_json("https://status.umbrella.cisco.com/api/v2/incidents.json"),
        );
        if [&cf_sum, &cf_inc, &q9, &um_sum, &um_inc].iter().all(|v| v.is_none()) {
            return None;
        }
        let feeds = vec![
            statuspage(
                "cloudflare",
                "Cloudflare",
                "https://www.cloudflarestatus.com",
                cf_sum,
                cf_inc,
                |c, _| c == "Recursive DNS",
                |name| {
                    let n = name.to_ascii_lowercase();
                    n.contains("1.1.1.1") || n.contains("resolver") || n.contains("recursive")
                },
            ),
            better_stack("quad9", "Quad9", "https://uptime.quad9.net", q9),
            statuspage(
                "umbrella",
                "Cisco Umbrella / OpenDNS",
                "https://status.umbrella.cisco.com",
                um_sum,
                um_inc,
                // OpenDNS is Umbrella's own resolver; Secure Connect's DNS is another product.
                |c, group| c == "DNS" && group.starts_with("Umbrella"),
                |name| name.contains("DNS") || name.to_ascii_lowercase().contains("resolution"),
            ),
        ];
        Some(Value::Array(feeds))
    }
}

/// `v` (an `asn_of` value) with the name PeeringDB gives its network as `brand`, once the user has allowed PeeringDB.
/// Added on the way out and never cached with the lookup, so turning PeeringDB off takes effect at once.
fn with_brand(store: &Store, mut v: Value) -> Value {
    if let Some(asn) = v["asn"].as_u64().and_then(|a| u32::try_from(a).ok())
        && store.get::<bool>(crate::netmap::pdb::ACCEPTED) == Some(true)
        && let Some(brand) = crate::netmap::pdb::net_name(store, asn)
    {
        v["brand"] = json!(brand);
    }
    v
}

fn worst(states: impl Iterator<Item = String>) -> String {
    let rank = |s: &str| match s {
        "major_outage" => 5,
        "partial_outage" => 4,
        "degraded_performance" | "degraded" => 3,
        "under_maintenance" | "maintenance" => 2,
        "operational" => 1,
        _ => 0,
    };
    states.max_by_key(|s| rank(s)).unwrap_or_else(|| "unknown".into())
}

/// Incident states that are over.
fn is_closed(status: Option<&str>) -> bool {
    matches!(status, Some("resolved" | "postmortem" | "completed"))
}

/// `{ state, label, regions, countries }`: how bad it is, and where (nothing named: everywhere).
fn scope(state: &str, places: &Places) -> Value {
    let mut v = places.to_json();
    v["state"] = json!(state);
    v
}

fn push_scope(scopes: &mut Vec<Value>, v: Value) {
    if !scopes.contains(&v) {
        scopes.push(v);
    }
}

#[allow(clippy::too_many_arguments)]
fn statuspage(
    feed: &str,
    name: &str,
    page: &str,
    summary: Option<Value>,
    incidents: Option<Value>,
    // (component name, name of its group)
    component: impl Fn(&str, &str) -> bool,
    incident_filter: impl Fn(&str) -> bool,
) -> Value {
    let Some(sum) = summary else {
        return json!({ "feed": feed, "name": name, "page": page, "ok": false, "state": "unknown", "incidents": [] });
    };
    let comps = sum["components"].as_array().cloned().unwrap_or_default();
    let groups: std::collections::HashMap<String, String> = comps
        .iter()
        .filter(|c| c["group"].as_bool() == Some(true))
        .filter_map(|c| Some((c["id"].as_str()?.to_string(), c["name"].as_str()?.to_string())))
        .collect();
    let group_of = |c: &Value| c["group_id"].as_str().and_then(|g| groups.get(g)).cloned();
    let is_ours = |c: &Value| c["name"].as_str().is_some_and(|n| component(n, group_of(c).as_deref().unwrap_or("")));
    let matched: Vec<&Value> = comps.iter().filter(|c| is_ours(c)).collect();
    let state = worst(matched.iter().filter_map(|c| c["status"].as_str().map(str::to_string)));
    let affected: Vec<String> = matched
        .iter()
        .filter(|c| c["status"].as_str() != Some("operational"))
        .map(|c| group_of(c).unwrap_or_else(|| c["name"].as_str().unwrap_or("").to_string()))
        .collect();
    let relevant: Vec<Value> = incidents
        .and_then(|v| v["incidents"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|i| {
            let n = i["name"].as_str().unwrap_or("");
            incident_filter(n) || i["components"].as_array().is_some_and(|cs| cs.iter().any(&is_ours))
        })
        .collect();
    // Where the trouble is: a regional group says so ("Umbrella Asia"); a service-wide
    // component takes it from the open incidents' own words, else it is everywhere.
    let mut said = Places::default();
    let mut everywhere = false;
    for i in relevant.iter().filter(|i| !is_closed(i["status"].as_str())) {
        let update = i["incident_updates"].as_array().and_then(|u| u.first()).and_then(|u| u["body"].as_str()).unwrap_or("");
        let places = regions::detect(&format!("{}. {update}", i["name"].as_str().unwrap_or("")));
        // Maintenance that hasn't started and names no place doesn't widen an incident that does.
        everywhere |= places.is_empty() && i["status"].as_str() != Some("scheduled");
        said.merge(places);
    }
    // One open incident that names no place keeps the trouble everywhere.
    if everywhere {
        said = Places::default();
    }
    let mut scopes: Vec<Value> = Vec::new();
    for c in matched.iter().filter(|c| c["status"].as_str().is_some_and(|s| s != "operational")) {
        let by_group = regions::detect(&group_of(c).unwrap_or_default());
        let places = if by_group.is_empty() { &said } else { &by_group };
        push_scope(&mut scopes, scope(c["status"].as_str().unwrap_or("unknown"), places));
    }
    let incidents: Vec<Value> = relevant
        .into_iter()
        .take(12)
        .map(|i| {
            json!({
                "title": i["name"],
                "status": i["status"],
                "started": i["started_at"].as_str().or(i["created_at"].as_str()),
                "resolved": i["resolved_at"],
                // Rendered as a link: only an https URL, else the status page itself.
                "url": i["shortlink"].as_str().filter(|u| u.starts_with("https://")).unwrap_or(page),
                "update": i["incident_updates"].as_array().and_then(|u| u.first()).map(|u| u["body"].clone()),
            })
        })
        .collect();
    json!({
        "feed": feed, "name": name, "page": page, "ok": true,
        "state": if matched.is_empty() { "unknown".to_string() } else { state },
        "component": matched.first().and_then(|c| c["name"].as_str()),
        "affected": affected,
        "scopes": scopes,
        "incidents": incidents,
    })
}

fn better_stack(feed: &str, name: &str, page: &str, v: Option<Value>) -> Value {
    let Some(v) = v else {
        return json!({ "feed": feed, "name": name, "page": page, "ok": false, "state": "unknown", "incidents": [] });
    };
    let state = match v["data"]["attributes"]["aggregate_state"].as_str().unwrap_or("unknown") {
        "operational" => "operational",
        "degraded" => "degraded_performance",
        "downtime" => "major_outage",
        "maintenance" => "under_maintenance",
        _ => "unknown",
    };
    let included = v["included"].as_array().cloned().unwrap_or_default();
    let update = included
        .iter()
        .filter(|i| i["type"] == "status_update")
        .filter_map(|i| i["attributes"]["message"].as_str())
        .next()
        .map(str::to_string);
    // Open reports carry the place in their title ("Service degradation in Asia") or update.
    let mut said = Places::default();
    let mut everywhere = false;
    for r in included.iter().filter(|i| i["type"] == "status_report" && i["attributes"]["ends_at"].is_null()) {
        let places = regions::detect(&format!("{}. {}", r["attributes"]["title"].as_str().unwrap_or(""), update.as_deref().unwrap_or("")));
        everywhere |= places.is_empty();
        said.merge(places);
    }
    if everywhere {
        said = Places::default();
    }
    let scopes = if matches!(state, "operational" | "unknown") { vec![] } else { vec![scope(state, &said)] };
    let incidents: Vec<Value> = included
        .iter()
        .filter(|i| i["type"] == "status_report")
        .map(|i| {
            let a = &i["attributes"];
            json!({
                "title": a["title"],
                "status": if a["ends_at"].is_null() { "investigating" } else { "resolved" },
                "started": a["starts_at"],
                "resolved": a["ends_at"],
                "url": page,
                "update": update,
            })
        })
        .collect();
    json!({ "feed": feed, "name": name, "page": page, "ok": true, "state": state, "component": "All services", "affected": [], "scopes": scopes, "incidents": incidents })
}

/// Settles each feed's state for this client. Operators flag a whole service when one
/// region has trouble, so a report that names only places away from the client leaves the
/// resolver operational here; `elsewhere` says what and where, so nothing is hidden. A
/// report naming no place reaches everyone, and with no known location nothing is cleared.
/// `global_state` keeps the operator's own overall word.
pub fn localize(feeds: &mut Value, client: Option<&Client>) {
    for f in feeds.as_array_mut().into_iter().flatten() {
        f["global_state"] = f["state"].clone();
        if let Some(c) = client {
            f["client"] = json!({ "code": c.code, "country": c.name });
        }
        let scopes = f["scopes"].as_array().cloned().unwrap_or_default();
        if scopes.is_empty() {
            continue;
        }
        let (mut here, mut away, mut where_) = (Vec::new(), Vec::new(), Vec::new());
        let mut everywhere = false;
        for s in &scopes {
            let places = Places::from_json(s);
            let state = s["state"].as_str().unwrap_or("unknown").to_string();
            match client {
                _ if places.is_empty() => {
                    everywhere = true;
                    here.push(state);
                }
                Some(c) if !places.covers(c) => away.push(places.label()),
                _ => {
                    where_.push(places.label());
                    here.push(state);
                }
            }
        }
        away.dedup();
        where_.dedup();
        let located = client.is_some() || everywhere;
        f["locality"] = json!(match (here.is_empty(), everywhere, client) {
            (true, ..) => "elsewhere",
            (false, true, _) => "global",
            (false, false, Some(_)) => "local",
            (false, false, None) => "unknown",
        });
        if !located {
            // Reports with places, and nowhere to compare them with: say so, change nothing.
            f["where"] = json!(where_.join("; "));
            continue;
        }
        f["state"] = json!(if here.is_empty() { "operational".to_string() } else { worst(here.into_iter()) });
        f["where"] = json!(where_.join("; "));
        f["elsewhere"] = json!(away);
    }
}

/// The address and two-letter country code from a Cloudflare trace body. `XX` (unknown),
/// `T1` (Tor) and anything else that is not two ASCII letters count as no country.
fn parse_trace(body: &str) -> Option<(IpAddr, Option<String>)> {
    let field = |k: &str| body.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    let ip = field("ip=")?.parse().ok()?;
    let country = field("loc=")
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()) && !c.eq_ignore_ascii_case("XX"))
        .map(str::to_ascii_uppercase);
    Some((ip, country))
}

pub fn curated_incidents() -> Value {
    static PARSED: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(include_str!("../../../data/incidents.json")).unwrap_or(Value::Array(vec![]))).clone()
}

/// Where the cache keeps the latest release's number, and when a check for it last failed.
const RELEASE: &str = "release:latest";
const RELEASE_FAILED: &str = "release:failed";

/// Whether to ask GitHub again: once a day, and an hour after a failed check (the network may not have been up yet).
fn release_due(store: &Store) -> bool {
    store.cache_get(RELEASE, 24 * HOUR).is_none() && store.cache_get(RELEASE_FAILED, HOUR).is_none()
}

/// Whether release `latest` is newer than `current`. False unless both are plain `major.minor.patch` numbers.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let version = |s: &str| -> Option<Vec<u32>> {
        let parts = s.split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u32>>>()?;
        (parts.len() == 3).then_some(parts)
    };
    matches!((version(latest), version(current)), (Some(l), Some(c)) if l > c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_newer_by_number() {
        for (latest, current, newer) in [
            ("0.7.5", "0.7.4", true),
            ("0.7.10", "0.7.9", true),
            ("1.0.0", "0.9.9", true),
            ("0.7.4", "0.7.4", false),
            ("0.7.3", "0.7.4", false),
            ("0.8", "0.7.4", false),
            ("0.8.0-rc1", "0.7.4", false),
            ("", "0.7.4", false),
        ] {
            assert_eq!(is_newer(latest, current), newer, "{latest} after {current}");
        }
    }

    #[test]
    fn a_failed_release_check_waits_an_hour_and_an_answer_a_day() {
        let path = std::env::temp_dir().join(format!("recursa-release-{:x}.db", fastrand::u64(..)));
        let store = Store::open(path.clone()).unwrap();
        let set = |key: &str, minutes_ago: i64| {
            store.cache_put(key, &Value::Null);
            let at = crate::bench::now_ms() - minutes_ago * 60_000;
            store.with_conn(|c| c.execute("UPDATE cache SET fetched_at = ?1 WHERE key = ?2", rusqlite::params![at, key]).unwrap());
        };
        assert!(release_due(&store));
        set(RELEASE_FAILED, 50);
        assert!(!release_due(&store));
        set(RELEASE_FAILED, 70);
        assert!(release_due(&store));
        set(RELEASE, 23 * 60);
        assert!(!release_due(&store));
        set(RELEASE, 25 * 60);
        assert!(release_due(&store));
        drop(store);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn a_network_gets_its_brand_only_once_peeringdb_is_allowed() {
        let path = std::env::temp_dir().join(format!("recursa-intel-{:x}.db", fastrand::u64(..)));
        let store = Store::open(path.clone()).unwrap();
        store.with_conn(|c| c.execute("INSERT INTO pdb_net(id, asn, name) VALUES(1, 64510, 'Example Fiber')", []).unwrap());
        let v = json!({ "ip": "192.0.2.1", "asn": 64510, "holder": "AS-EXAMPLE - Example Networks LLC" });
        assert_eq!(with_brand(&store, v.clone()), v);
        store.put(crate::netmap::pdb::ACCEPTED, &true);
        assert_eq!(with_brand(&store, v.clone())["brand"], "Example Fiber");
        assert_eq!(with_brand(&store, v.clone())["holder"], v["holder"]);
        assert_eq!(with_brand(&store, json!({ "asn": 64500 })), json!({ "asn": 64500 }));
        assert_eq!(with_brand(&store, Value::Null), Value::Null);
        drop(store);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn the_v6_state_sets_the_reachable_flag() {
        assert!(V6State::Works.reachable());
        assert!(!V6State::Dead.reachable());
        assert!(!V6State::Missing.reachable());
        for s in [V6State::Works, V6State::Dead, V6State::Missing] {
            assert_eq!(V6State::parse(s.as_str()), Some(s));
        }
        assert_eq!(V6State::parse("maybe"), None);
    }

    #[test]
    fn a_link_without_ipv6_drops_ipv6_resolvers_unless_none_is_left() {
        let ips: Vec<IpAddr> = ["fe80::1", "192.168.1.1", "2001:db8::53"].iter().map(|s| s.parse().unwrap()).collect();
        assert_eq!(usable_system(V6State::Dead, &ips), [ips[1]]);
        assert_eq!(usable_system(V6State::Missing, &ips), [ips[1]]);
        assert_eq!(usable_system(V6State::Dead, &[ips[0], ips[2]]), [ips[0], ips[2]]);
        assert_eq!(usable_system(V6State::Works, &ips), ips);
    }

    #[test]
    fn feed_lines_give_usable_hosts() {
        let text = "# Updated\n\nBad.Example.com\n203.0.113.9\nftp://anonymous:anonymous@208.87.241.147/bins1.sh\n\
                    http://evil.example.net./x.exe\nhttp://malware.example.org:8080/a.sh\nhttps://phish.github.io/login\n";
        assert_eq!(feed_hosts(text).collect::<Vec<_>>(), ["bad.example.com", "evil.example.net", "malware.example.org"]);
    }

    #[test]
    fn trace_gives_address_and_country() {
        let (ip, loc) = parse_trace("fl=1\nip=203.0.113.9\nts=1\nloc=de\n").unwrap();
        assert_eq!(ip.to_string(), "203.0.113.9");
        assert_eq!(loc.as_deref(), Some("DE"));
        for body in ["ip=2001:db8::1\nloc=XX\n", "ip=2001:db8::1\nloc=T1\n", "ip=2001:db8::1\n"] {
            assert_eq!(parse_trace(body).unwrap().1, None);
        }
        assert!(parse_trace("loc=US\n").is_none());
    }

    #[test]
    fn shared_hosting_is_excluded_by_whole_labels() {
        assert!(!valid_host("github.io"));
        assert!(!valid_host("phish.github.io"));
        assert!(valid_host("notgithub.io"));
        assert!(valid_host("evil-login.example"));
        assert!(!valid_host("192.0.2.1"));
    }

    fn quad9_notice(title: &str, text: &str) -> Value {
        better_stack(
            "quad9",
            "Quad9",
            "https://uptime.quad9.net",
            Some(json!({
                "data": { "attributes": { "aggregate_state": "degraded" } },
                "included": [
                    { "type": "status_report", "attributes": { "title": title, "starts_at": "2026-09-23T11:04:00.000Z", "ends_at": null, "aggregate_state": "degraded" } },
                    { "type": "status_update", "attributes": { "message": text } },
                ],
            })),
        )
    }

    fn settled(feed: Value, country: Option<&str>) -> Value {
        let mut feeds = json!([feed]);
        localize(&mut feeds, country.and_then(Client::from_code).as_ref());
        feeds[0].clone()
    }

    #[test]
    fn a_report_for_another_region_leaves_the_resolver_operational_here() {
        let feed = quad9_notice(
            "Service degradation in Asia",
            "Reduced network capacity in Asia from subsea cable outages, mostly traffic through Singapore, Hong Kong and Taiwan.",
        );
        assert_eq!(feed["state"], "degraded_performance");
        let here = settled(feed.clone(), Some("US"));
        assert_eq!((here["state"].as_str(), here["locality"].as_str()), (Some("operational"), Some("elsewhere")));
        assert_eq!(here["global_state"], "degraded_performance");
        assert!(here["elsewhere"][0].as_str().unwrap().contains("Asia"));
        assert_eq!(here["client"]["country"], "United States");
        // Where it applies, it still reads as degraded, and says where.
        let there = settled(feed.clone(), Some("JP"));
        assert_eq!((there["state"].as_str(), there["locality"].as_str()), (Some("degraded_performance"), Some("local")));
        assert!(there["where"].as_str().unwrap().contains("Asia"));
        // Without a location nothing is cleared.
        let lost = settled(feed, None);
        assert_eq!((lost["state"].as_str(), lost["locality"].as_str()), (Some("degraded_performance"), Some("unknown")));
    }

    #[test]
    fn a_report_that_names_no_place_reaches_everyone() {
        let feed = quad9_notice("Investigating resolver errors", "Some queries are failing.");
        let f = settled(feed, Some("US"));
        assert_eq!((f["state"].as_str(), f["locality"].as_str()), (Some("degraded_performance"), Some("global")));
        // And an operational feed has nothing to settle.
        let ok = settled(json!({ "feed": "x", "ok": true, "state": "operational", "scopes": [] }), Some("US"));
        assert_eq!(ok["state"], "operational");
        assert!(ok["locality"].is_null());
    }

    #[test]
    fn regional_groups_say_where_a_component_is_degraded() {
        let comp = |id: &str, name: &str, group: Option<&str>, status: &str| json!({ "id": id, "name": name, "group": group.is_none(), "group_id": group, "status": status });
        let summary = json!({ "components": [
            comp("g1", "Umbrella Asia", None, "operational"),
            comp("g2", "Umbrella North America", None, "operational"),
            comp("g3", "Secure Connect North America", None, "operational"),
            comp("c1", "DNS", Some("g1"), "degraded_performance"),
            comp("c2", "DNS", Some("g2"), "operational"),
            // A different product: it must not count against OpenDNS.
            comp("c3", "DNS", Some("g3"), "major_outage"),
        ]});
        let feed = statuspage(
            "umbrella",
            "Umbrella",
            "https://status.umbrella.cisco.com",
            Some(summary),
            None,
            |c, group| c == "DNS" && group.starts_with("Umbrella"),
            |n| n.contains("DNS"),
        );
        assert_eq!(feed["state"], "degraded_performance");
        let us = settled(feed.clone(), Some("US"));
        assert_eq!((us["state"].as_str(), us["locality"].as_str()), (Some("operational"), Some("elsewhere")));
        let sg = settled(feed, Some("SG"));
        assert_eq!(sg["state"], "degraded_performance");
    }

    #[test]
    fn an_open_incident_with_no_place_widens_the_scope_unless_it_is_only_scheduled() {
        let summary = json!({ "components": [{ "id": "c", "name": "Recursive DNS", "status": "partial_outage" }] });
        let scopes = |other: &str| {
            let incidents = json!({ "incidents": [
                { "name": "Degraded resolution in Singapore", "status": "investigating", "components": [], "incident_updates": [] },
                { "name": "Resolver maintenance", "status": other, "components": [], "incident_updates": [] },
            ]});
            let feed = statuspage(
                "cloudflare",
                "Cloudflare",
                "https://www.cloudflarestatus.com",
                Some(summary.clone()),
                Some(incidents),
                |c, _| c == "Recursive DNS",
                |n| n.contains("Resolver") || n.contains("resolution"),
            );
            feed["scopes"][0].clone()
        };
        let empty = |v: &Value, key: &str| v[key].as_array().is_none_or(|a| a.is_empty());
        let everywhere = scopes("in_progress");
        assert!(empty(&everywhere, "regions") && empty(&everywhere, "countries"), "{everywhere}");
        let regional = scopes("scheduled");
        assert!(!empty(&regional, "regions") || !empty(&regional, "countries"), "{regional}");
    }

    #[test]
    fn a_service_wide_component_takes_its_place_from_the_open_incident() {
        let summary = json!({ "components": [{ "id": "c", "name": "Recursive DNS", "status": "partial_outage" }] });
        let incidents = json!({ "incidents": [
            { "name": "1.1.1.1 resolver errors in Europe", "status": "investigating", "components": [],
              "incident_updates": [{ "body": "Resolvers in Frankfurt and Amsterdam are failing." }] },
            { "name": "1.1.1.1 resolver errors in North America", "status": "resolved", "components": [],
              "incident_updates": [{ "body": "Resolved." }] },
        ]});
        let feed = statuspage(
            "cloudflare",
            "Cloudflare",
            "https://www.cloudflarestatus.com",
            Some(summary),
            Some(incidents),
            |c, _| c == "Recursive DNS",
            |n| n.contains("resolver"),
        );
        // The resolved North America incident doesn't count; the open one names Europe.
        assert_eq!(settled(feed.clone(), Some("US"))["state"], "operational");
        assert_eq!(settled(feed, Some("DE"))["state"], "partial_outage");
    }
}
