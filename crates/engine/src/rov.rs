//! Route-origin filtering on a resolver's path, tested live with DNS-OARC's Check My DNS.
//!
//! The server hands us a one-time name that is served only from an RPKI-invalid route. We ask the resolver
//! under test for it and report whether it answered; the server says which queries reached it. A failed lookup
//! alone proves nothing (the server calls a name it never saw "enabled"), so the verdict also needs the resolver's
//! query for that name to have reached DNS-OARC, and the resolver to send over the address family tested.
//! What this measures is filtering anywhere between the resolver and the DNS-OARC site, not what the resolver's
//! operator runs. The protocol is Check My DNS's own websocket (the one `cmdns-cli` speaks), carried over a
//! minimal RFC 6455 client on a `reqwest` HTTP/1.1 upgrade.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

const URL: &str = "https://cmdns.dns-oarc.net/ws/";
const CHECKS: [&str; 2] = ["trans_rpkiv4", "trans_rpkiv6"];
/// How long the resolver gets for the test name. One that filters retries the unreachable servers before it gives
/// up: 1.1.1.1 has taken over 8 s to answer SERVFAIL.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(20);
/// The whole session, from connecting to the last `complete`: both lookups run at once.
const SESSION_CAP: Duration = Duration::from_secs(40);
/// Largest frame we send or accept.
const MAX_FRAME: usize = 64 << 10;
/// Concurrent sessions to DNS-OARC, so a run over many resolvers doesn't open them all at once.
static SESSIONS: Semaphore = Semaphore::const_new(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Filtered,
    Unfiltered,
    NotTested,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Filtered => "filtered",
            Status::Unfiltered => "unfiltered",
            Status::NotTested => "not_tested",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RovCheck {
    pub status: Status,
    pub detail: String,
    /// The lookup name minus its first label, without the trailing dot.
    pub beacon: Option<String>,
}

impl RovCheck {
    pub fn to_json(&self) -> Value {
        json!({ "status": self.status.as_str(), "detail": self.detail, "beacon": self.beacon })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RovResult {
    pub v4: RovCheck,
    pub v6: RovCheck,
}

impl RovResult {
    pub fn to_json(&self) -> Value {
        json!({ "v4": self.v4.to_json(), "v6": self.v6.to_json() })
    }
}

/// What the resolver under test did with the beacon name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// A DNS response came back, with any rcode.
    Answered { ok: bool, err: String },
    /// The query was sent and nothing came back.
    Timeout,
    /// The exchanger could not be opened, or sending failed.
    Local(String),
}

/// One check's verdict from what the resolver did, what the server concluded (`succ`, `msg`), and whether the server
/// saw the resolver ask (`seen`) and the resolver sends queries over this check's address family (`family`).
fn verdict(
    lookup: Option<&Lookup>,
    complete: Option<&(bool, String)>,
    seen: bool,
    family: bool,
    unreachable: Option<&str>,
) -> (Status, String) {
    let not = |why: String| (Status::NotTested, why);
    match (lookup, complete) {
        (Some(Lookup::Local(e)), _) => not(format!("The test query never left this computer: {e}")),
        (Some(_), Some((false, msg))) => (Status::Unfiltered, msg.clone()),
        // Only a failed route shows as SERVFAIL or silence. A refusal, NXDOMAIN, an empty answer or any other rcode is
        // the resolver's own doing (a policy toward this client, a blocklist).
        (Some(Lookup::Answered { err, .. }), Some(_)) if err == "REFUSED" => not("The resolver refused the test name".into()),
        (Some(Lookup::Answered { ok: true, .. }), Some(_)) => {
            not("The resolver answered the test name, but DNS-OARC didn't see how".into())
        }
        (Some(Lookup::Answered { err, .. }), Some(_)) if err != "SERVFAIL" => {
            not(format!("The resolver answered {err} for the test name, which doesn't show route filtering"))
        }
        (Some(_), Some(_)) if !seen => not("DNS-OARC never saw this resolver ask for the test name".into()),
        (Some(_), Some(_)) if !family => not("This resolver wasn't seen sending queries over this address family".into()),
        (Some(_), Some((true, msg))) => (Status::Filtered, msg.clone()),
        _ => match unreachable {
            Some(why) => not(format!("Check My DNS unreachable: {why}")),
            None => not("Check My DNS didn't finish".into()),
        },
    }
}

/// `beacon` for a lookup name: the name minus its first label and trailing dot.
fn beacon_of(dn: &str) -> Option<String> {
    let rest = dn.trim_end_matches('.').split_once('.')?.1;
    (!rest.is_empty()).then(|| rest.to_string())
}

// ---- Protocol messages

/// What the server said, in the parts we use.
#[derive(Debug, PartialEq)]
enum Event {
    PrepareTotal(usize),
    /// A check is ready. Some of these carry neither id nor name; they still count toward the total.
    Prepared {
        id: Value,
        name: Option<String>,
    },
    Lookup {
        id: Value,
        dn: String,
    },
    /// A query for a check's name reached the server, over IPv6 or IPv4.
    Query {
        id: Value,
        v6: bool,
    },
    Complete {
        id: Value,
        succ: bool,
        msg: String,
    },
    Rating,
}

/// The events in one text frame: it may hold several JSON objects separated by newlines.
fn parse_events(text: &str) -> Vec<Event> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|m| {
            if let Some(p) = m.get("prepare") {
                return match (p["done"].as_bool(), p["total"].as_u64()) {
                    (Some(false), Some(n)) => Some(Event::PrepareTotal(n as usize)),
                    (Some(true), _) => Some(Event::Prepared { id: p["id"].clone(), name: p["name"].as_str().map(str::to_string) }),
                    _ => None,
                };
            }
            if let Some(l) = m.get("lookup") {
                return Some(Event::Lookup { id: l["id"].clone(), dn: l["dn"].as_str()?.to_string() });
            }
            if let Some(d) = m.get("dns") {
                // The server reports its replies too, marked `qr`.
                let query = !d["qr"].as_bool().unwrap_or(false);
                return query.then(|| Event::Query { id: d["cid"].clone(), v6: d["ipv"] == 6 });
            }
            if let Some(c) = m.get("complete") {
                return Some(Event::Complete {
                    id: c["id"].clone(),
                    succ: c["succ"].as_bool().unwrap_or(false),
                    msg: c["msg"].as_str().unwrap_or("").to_string(),
                });
            }
            m.get("rating").map(|_| Event::Rating)
        })
        .collect()
}

/// What the session does next.
#[derive(Debug, PartialEq)]
enum Action {
    Send(String),
    Lookup { check: Option<String>, id: Value, dn: String },
    Query { check: Option<String>, v6: bool },
    Complete { check: Option<String>, succ: bool, msg: String },
    Finish,
}

/// Where the server is in the exchange: counts the prepared checks and maps ids to check names.
#[derive(Default)]
struct Protocol {
    total: Option<usize>,
    prepared: usize,
    started: bool,
    names: HashMap<String, String>,
}

impl Protocol {
    fn check(&self, id: &Value) -> Option<String> {
        self.names.get(&id.to_string()).cloned()
    }

    fn feed(&mut self, text: &str) -> Vec<Action> {
        let mut out = Vec::new();
        for ev in parse_events(text) {
            match ev {
                Event::PrepareTotal(n) => self.total = Some(n),
                Event::Prepared { id, name } => {
                    if let Some(key) = name.as_deref().and_then(check_key) {
                        self.names.insert(id.to_string(), key.to_string());
                    }
                    self.prepared += 1;
                    if !self.started && self.total == Some(self.prepared) {
                        self.started = true;
                        out.push(Action::Send(json!({ "check": { "all": true } }).to_string()));
                    }
                }
                Event::Lookup { id, dn } => out.push(Action::Lookup { check: self.check(&id), id, dn }),
                Event::Query { id, v6 } => out.push(Action::Query { check: self.check(&id), v6 }),
                Event::Complete { id, succ, msg } => out.push(Action::Complete { check: self.check(&id), succ, msg }),
                Event::Rating => out.push(Action::Finish),
            }
        }
        out
    }
}

/// Which of our checks a server-side name is: it has been `trans_rpkiv4` and, live, `RPKI IPv4`.
fn check_key(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    CHECKS.into_iter().find(|c| n.ends_with(&c[c.len() - 2..]))
}

/// The reply to a lookup.
fn lookup_reply(id: &Value, dn: &str, outcome: &Lookup) -> String {
    let (ok, err) = match outcome {
        Lookup::Answered { ok, err } => (*ok, err.as_str()),
        Lookup::Timeout => (false, "timeout"),
        Lookup::Local(_) => (false, "local"),
    };
    json!({ "lookup": { "id": id, "dn": dn, "ok": ok, "err": if ok { "" } else { err } } }).to_string()
}

// ---- Websocket frames (RFC 6455)

/// A client frame: FIN set, masked with `mask`. `None` when the payload is over the cap.
fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Option<Vec<u8>> {
    if payload.len() > MAX_FRAME {
        return None;
    }
    let mut f = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n => {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    Some(f)
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// The first frame in `buf` and how many bytes it took. `Ok(None)` means more bytes are needed; `Err` means the
/// frame is over the cap.
fn decode_frame(buf: &[u8]) -> Result<Option<(Frame, usize)>, ()> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let masked = buf[1] & 0x80 != 0;
    let (len, mut at) = match buf[1] & 0x7f {
        126 if buf.len() >= 4 => (u16::from_be_bytes([buf[2], buf[3]]) as u64, 4),
        127 if buf.len() >= 10 => (u64::from_be_bytes(buf[2..10].try_into().unwrap()), 10),
        126 | 127 => return Ok(None),
        n => (n as u64, 2),
    };
    if len > MAX_FRAME as u64 {
        return Err(());
    }
    let len = len as usize;
    let mask = if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        at += 4;
        Some([buf[at - 4], buf[at - 3], buf[at - 2], buf[at - 1]])
    } else {
        None
    };
    if buf.len() < at + len {
        return Ok(None);
    }
    let mut payload = buf[at..at + len].to_vec();
    if let Some(m) = mask {
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= m[i % 4]);
    }
    Ok(Some((Frame { fin: buf[0] & 0x80 != 0, opcode: buf[0] & 0x0f, payload }, at + len)))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    b.iter_mut().for_each(|x| *x = fastrand::u8(..));
    b
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// A websocket over an upgraded HTTP connection.
struct Socket {
    io: reqwest::Upgraded,
    buf: Vec<u8>,
}

impl Socket {
    async fn send(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let f = encode_frame(opcode, payload, random_bytes())?;
        self.io.write_all(&f).await.ok()?;
        self.io.flush().await.ok()
    }

    /// The next text message already read; `Ok(None)` when more bytes are needed, `Err` when the server closed or
    /// sent something we don't speak.
    async fn buffered_text(&mut self) -> Result<Option<String>, ()> {
        while let Some((f, used)) = decode_frame(&self.buf)? {
            self.buf.drain(..used);
            match (f.opcode, f.fin) {
                (1, true) => return String::from_utf8(f.payload).map(Some).map_err(|_| ()),
                (9, true) => self.send(10, &f.payload).await.ok_or(())?,
                _ => return Err(()),
            }
        }
        Ok(None)
    }

    /// Read more bytes; `None` when the stream ended. Dropping this mid-way loses nothing.
    async fn fill(&mut self) -> Option<()> {
        let mut chunk = [0u8; 4096];
        let n = self.io.read(&mut chunk).await.ok()?;
        self.buf.extend_from_slice(&chunk[..n]);
        (n > 0).then_some(())
    }
}

/// Open the websocket, or say why it wouldn't open.
async fn connect(ws: &reqwest::Client, url: &str) -> Result<Socket, String> {
    let resp = ws
        .get(url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", base64(&random_bytes::<16>()))
        .send()
        .await
        .map_err(|e| cause(&e))?;
    if resp.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS {
        return Err(format!("the server answered {}", resp.status()));
    }
    Ok(Socket { io: resp.upgrade().await.map_err(|e| cause(&e))?, buf: Vec::new() })
}

/// The bottom of an error's chain. reqwest's own message only repeats the URL.
fn cause(e: &reqwest::Error) -> String {
    let mut at: &dyn std::error::Error = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

/// The client `probe` needs: HTTP/1.1 only, since a websocket upgrade doesn't exist on HTTP/2.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(crate::USER_AGENT)
        .http1_only()
        .connect_timeout(Duration::from_secs(8))
        .build()
        .expect("websocket client")
}

// ---- The session

/// What a session collected, kept outside the future so the cap leaves it intact.
#[derive(Default)]
struct Collected {
    /// Why the websocket isn't open. `probe` starts it as the cap's reason, since the cap leaves no error of its own.
    unreachable: Option<String>,
    /// Per check name: the lookup name and what the resolver did with it.
    lookups: HashMap<String, (String, Lookup)>,
    /// Check names whose lookup name reached the server.
    seen: HashSet<String>,
    /// The address families those queries came over.
    families: Families,
    /// Per check name: the server's `succ` and `msg`.
    completes: HashMap<String, (bool, String)>,
}

/// The address families a resolver has been seen sending queries over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Families {
    pub v4: bool,
    pub v6: bool,
}

impl Families {
    /// From the outbound addresses other servers reported for the resolver.
    pub fn of(egress: &[String]) -> Families {
        let ips = || egress.iter().filter_map(|a| a.parse::<std::net::IpAddr>().ok());
        Families { v4: ips().any(|a| a.is_ipv4()), v6: ips().any(|a| a.is_ipv6()) }
    }
}

/// One session. `None` when the service couldn't be reached or closed early.
async fn session(
    ws: &reqwest::Client,
    url: &str,
    resolve: &Arc<impl Fn(&str) -> Lookup + Send + Sync + 'static>,
    got: &mut Collected,
) -> Option<()> {
    let opened = connect(ws, url).await;
    got.unreachable = opened.as_ref().err().cloned();
    let mut sock = opened.ok()?;
    sock.send(1, json!({ "prepare": { "checks": CHECKS } }).to_string().as_bytes()).await?;
    let mut proto = Protocol::default();
    let mut lookups = tokio::task::JoinSet::new();
    'talk: while got.completes.len() < CHECKS.len() {
        let Some(text) = sock.buffered_text().await.ok()? else {
            tokio::select! {
                more = sock.fill() => more?,
                Some(done) = lookups.join_next() => {
                    let (check, id, dn, outcome): (Option<String>, Value, String, Lookup) = done.ok()?;
                    sock.send(1, lookup_reply(&id, &dn, &outcome).as_bytes()).await?;
                    if let Some(c) = check {
                        got.lookups.insert(c, (dn, outcome));
                    }
                }
            }
            continue;
        };
        for a in proto.feed(&text) {
            match a {
                Action::Send(s) => sock.send(1, s.as_bytes()).await?,
                Action::Lookup { check, id, dn } => {
                    let r = resolve.clone();
                    lookups.spawn_blocking(move || {
                        let outcome = r(&dn);
                        (check, id, dn, outcome)
                    });
                }
                Action::Query { check, v6 } => {
                    got.seen.extend(check);
                    got.families.v4 |= !v6;
                    got.families.v6 |= v6;
                }
                Action::Complete { check: Some(c), succ, msg } => {
                    got.completes.insert(c, (succ, msg));
                }
                Action::Finish => break 'talk,
                _ => {}
            }
        }
    }
    // The server can reach its conclusion before the resolver's answer gets here.
    while let Some(done) = lookups.join_next().await {
        if let (Some(c), _, dn, outcome) = done.ok()? {
            got.lookups.insert(c, (dn, outcome));
        }
    }
    Some(())
}

/// Test one resolver. `resolve` asks it for a name (blocking); `families` are the ones the run already saw it send
/// queries over. The server only sees the query that finds the test name's own servers, and a dual-stack resolver
/// may send that over either family, so what the run saw counts too.
pub async fn probe(ws: &reqwest::Client, resolve: impl Fn(&str) -> Lookup + Send + Sync + 'static, families: Families) -> RovResult {
    probe_at(ws, URL, resolve, families).await
}

async fn probe_at(
    ws: &reqwest::Client,
    url: &str,
    resolve: impl Fn(&str) -> Lookup + Send + Sync + 'static,
    families: Families,
) -> RovResult {
    let resolve = Arc::new(resolve);
    let mut got = Collected::default();
    if let Ok(_permit) = SESSIONS.acquire().await {
        // A connection that fails or drops is the service's trouble, not the resolver's: once more, from the start,
        // unless a check had finished by then.
        for _ in 0..2 {
            got = Collected { unreachable: Some(format!("no answer in {} s", SESSION_CAP.as_secs())), ..Default::default() };
            let ended = tokio::time::timeout(SESSION_CAP, session(ws, url, &resolve, &mut got)).await;
            if ended != Ok(None) || !got.completes.is_empty() {
                break;
            }
        }
    }
    let check = |name: &str, family: bool| {
        let lookup = got.lookups.get(name);
        let (status, detail) =
            verdict(lookup.map(|l| &l.1), got.completes.get(name), got.seen.contains(name), family, got.unreachable.as_deref());
        RovCheck { status, detail, beacon: lookup.and_then(|l| beacon_of(&l.0)) }
    };
    RovResult { v4: check(CHECKS[0], families.v4 || got.families.v4), v6: check(CHECKS[1], families.v6 || got.families.v6) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let f = encode_frame(1, b"hello", mask).unwrap();
        assert_eq!(f[1], 0x80 | 5);
        let (d, used) = decode_frame(&f).unwrap().unwrap();
        assert_eq!((d, used), (Frame { fin: true, opcode: 1, payload: b"hello".to_vec() }, f.len()));

        let big = vec![b'x'; 300];
        let f = encode_frame(1, &big, mask).unwrap();
        assert_eq!(f[1], 0x80 | 126);
        assert_eq!(&f[2..4], &300u16.to_be_bytes());
        let (d, used) = decode_frame(&f).unwrap().unwrap();
        assert_eq!((d.payload, used), (big, f.len()));
        // A partial frame asks for more bytes.
        assert_eq!(decode_frame(&f[..10]), Ok(None));
        assert!(encode_frame(1, &vec![0; MAX_FRAME + 1], mask).is_none());
    }

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(&[0u8; 16]).len(), 24);
    }

    #[test]
    fn transcript_becomes_actions() {
        let mut p = Protocol::default();
        assert!(p.feed(r#"{"prepare":{"done":false,"total":4}}"#).is_empty());
        assert!(p.feed(r#"{"prepare":{"done":true,"id":"a","name":"RPKI IPv4"}}"#).is_empty());
        // Two messages in one frame, separated by a newline.
        assert!(p.feed("{\"prepare\":{\"done\":true,\"id\":\"b\",\"name\":\"RPKI IPv6\"}}\n{\"progress\":{}}\n").is_empty());
        // The server also sends done messages with no id or name, and they count toward the total.
        assert!(p.feed(r#"{"prepare":{"done":true,"total":0}}"#).is_empty());
        let acts = p.feed(r#"{"prepare":{"done":true,"total":0}}"#);
        assert_eq!(acts, vec![Action::Send(r#"{"check":{"all":true}}"#.into())]);
        assert_eq!(
            parse_events(r#"{"lookup":{"id":"a","dn":"x1.cmdns3-sjc.dns-oarc.net."}}"#),
            vec![Event::Lookup { id: json!("a"), dn: "x1.cmdns3-sjc.dns-oarc.net.".into() }]
        );
        assert_eq!(
            p.feed(r#"{"dns":{"cid":"a","src":"2001:db8::1","ipv":6,"op":"QUERY","rc":"NOERROR","q":[{"n":"x1.","t":"A","c":"IN"}]}}"#),
            vec![Action::Query { check: Some("trans_rpkiv4".into()), v6: true }]
        );
        // The server's own reply is no sign of the resolver.
        assert!(p.feed(r#"{"dns":{"cid":"a","ipv":6,"qr":true,"op":"QUERY","rc":"NOERROR"}}"#).is_empty());
        let acts = p.feed(r#"{"complete":{"id":"a","succ":true,"msg":"enabled"}}"#);
        assert_eq!(acts, vec![Action::Complete { check: Some("trans_rpkiv4".into()), succ: true, msg: "enabled".into() }]);
        let acts = p.feed("{\"complete\":{\"id\":\"b\",\"succ\":false,\"msg\":\"no\"}}\n{\"rating\":{\"text\":\"t\",\"class\":\"c\"}}");
        assert_eq!(acts, vec![Action::Complete { check: Some("trans_rpkiv6".into()), succ: false, msg: "no".into() }, Action::Finish]);
    }

    #[test]
    fn replies_and_beacons() {
        let r = lookup_reply(&json!("a"), "x.y.z.", &Lookup::Answered { ok: false, err: "SERVFAIL".into() });
        assert_eq!(r, r#"{"lookup":{"dn":"x.y.z.","err":"SERVFAIL","id":"a","ok":false}}"#);
        assert!(lookup_reply(&json!("a"), "x.y.z.", &Lookup::Timeout).contains(r#""err":"timeout""#));
        assert_eq!(beacon_of("abc.cmdns3-sjc.dns-oarc.net.").as_deref(), Some("cmdns3-sjc.dns-oarc.net"));
    }

    #[test]
    fn verdict_table() {
        let yes = (true, "msg".to_string());
        let no = (false, "msg".to_string());
        let ans = Lookup::Answered { ok: false, err: "SERVFAIL".into() };
        let local = Lookup::Local("refused".into());
        // `seen`: the server saw the query; `family`: the resolver sends over this address family.
        let v = |l: Option<&Lookup>, c: Option<&(bool, String)>, seen: bool, family: bool| verdict(l, c, seen, family, None);
        let not = |why: &str| (Status::NotTested, why.to_string());
        assert_eq!(v(Some(&local), Some(&yes), true, true), not("The test query never left this computer: refused"));
        assert_eq!(v(Some(&ans), Some(&yes), true, true), (Status::Filtered, "msg".into()));
        assert_eq!(v(Some(&Lookup::Timeout), Some(&yes), true, true), (Status::Filtered, "msg".into()));
        // The server says "enabled" of a name it never saw, so a dead resolver must not pass as filtering.
        for l in [&Lookup::Timeout, &ans] {
            assert_eq!(v(Some(l), Some(&yes), false, true), not("DNS-OARC never saw this resolver ask for the test name"));
            assert_eq!(v(Some(l), Some(&yes), true, false), not("This resolver wasn't seen sending queries over this address family"));
            assert_eq!(v(Some(l), Some(&no), false, false), (Status::Unfiltered, "msg".into()));
        }
        let nx = Lookup::Answered { ok: false, err: "NXDOMAIN".into() };
        assert_eq!(
            v(Some(&nx), Some(&yes), true, true),
            not("The resolver answered NXDOMAIN for the test name, which doesn't show route filtering")
        );
        assert_eq!(v(Some(&nx), Some(&no), true, true), (Status::Unfiltered, "msg".into()));
        assert_eq!(v(Some(&ans), None, true, true), not("Check My DNS didn't finish"));
        assert_eq!(verdict(None, None, false, false, Some("refused")), not("Check My DNS unreachable: refused"));
        let refused = Lookup::Answered { ok: false, err: "REFUSED".into() };
        assert_eq!(v(Some(&refused), Some(&yes), true, true), not("The resolver refused the test name"));
    }

    #[test]
    fn families_come_from_outbound_addresses() {
        let of = |a: &[&str]| Families::of(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(of(&[]), Families::default());
        assert_eq!(of(&["192.0.2.1"]), Families { v4: true, v6: false });
        assert_eq!(of(&["2001:db8::1", "192.0.2.1", "?"]), Families { v4: true, v6: true });
    }

    /// Accept one websocket and send it these messages.
    async fn serve_one(server: &tokio::net::TcpListener, messages: &[Value]) -> tokio::net::TcpStream {
        let (mut s, _) = server.accept().await.unwrap();
        assert!(s.read(&mut [0; 1024]).await.unwrap() > 0);
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").await.unwrap();
        for m in messages {
            let m = m.to_string();
            assert!(m.len() < 126);
            s.write_all(&[&[0x81, m.len() as u8], m.as_bytes()].concat()).await.unwrap();
        }
        s
    }

    #[tokio::test]
    async fn a_check_that_finished_before_the_drop_is_kept() {
        crate::install_crypto_provider();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(async move {
            let messages = [
                json!({"prepare": {"done": false, "total": 1}}),
                json!({"prepare": {"done": true, "id": "a", "name": "RPKI IPv4"}}),
                json!({"lookup": {"id": "a", "dn": "one.beacon.example."}}),
            ];
            let mut s = serve_one(&server, &messages).await;
            // The hello, the start, then the reply to the lookup: read until the reply is in.
            let mut seen = 0;
            while seen < 3 {
                let mut head = [0; 6];
                s.read_exact(&mut head).await.unwrap();
                let mut n = (head[1] & 0x7f) as usize;
                if n == 126 {
                    n = u16::from_be_bytes([head[2], head[3]]) as usize + 2;
                }
                s.read_exact(&mut vec![0; n]).await.unwrap();
                seen += 1;
            }
            let done = json!({"complete": {"id": "a", "succ": false, "msg": "not enabled"}}).to_string();
            s.write_all(&[&[0x81, done.len() as u8], done.as_bytes()].concat()).await.unwrap();
        });
        let resolve = |_: &str| Lookup::Answered { ok: true, err: String::new() };
        let got = probe_at(&client(), &url, resolve, Families::default()).await;
        assert_eq!((got.v4.status, got.v4.detail.as_str()), (Status::Unfiltered, "not enabled"));
        assert_eq!(got.v6.status, Status::NotTested);
    }

    /// A stand-in for Check My DNS: drops the first connection, then says it saw only the IPv4 check's name, and only
    /// over IPv6, and calls both checks "enabled".
    #[tokio::test]
    async fn a_dropped_session_is_retried_and_only_seen_names_count() {
        crate::install_crypto_provider();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(async move {
            serve_one(&server, &[]).await;
            let messages = [
                json!({"prepare": {"done": false, "total": 2}}),
                json!({"prepare": {"done": true, "id": "a", "name": "RPKI IPv4"}}),
                json!({"prepare": {"done": true, "id": "b", "name": "RPKI IPv6"}}),
                json!({"lookup": {"id": "a", "dn": "one.beacon.example."}}),
                json!({"lookup": {"id": "b", "dn": "two.beacon.example."}}),
                json!({"dns": {"cid": "a", "ipv": 6}}),
                json!({"dns": {"cid": "b", "ipv": 4, "qr": true}}),
                json!({"complete": {"id": "a", "succ": true, "msg": "enabled"}}),
                json!({"complete": {"id": "b", "succ": true, "msg": "enabled"}}),
            ];
            let mut s = serve_one(&server, &messages).await;
            // Hold the connection until the client is done with it.
            while s.read(&mut [0; 1024]).await.is_ok_and(|n| n > 0) {}
        });
        let resolve = |_: &str| Lookup::Answered { ok: false, err: "SERVFAIL".into() };
        let got = probe_at(&client(), &url, resolve, Families { v4: true, v6: false }).await;
        assert_eq!((got.v4.status, got.v4.detail.as_str()), (Status::Filtered, "enabled"));
        assert_eq!(got.v4.beacon.as_deref(), Some("beacon.example"));
        assert_eq!((got.v6.status, got.v6.detail.as_str()), (Status::NotTested, "DNS-OARC never saw this resolver ask for the test name"));
    }

    #[tokio::test]
    async fn connect_says_why() {
        crate::install_crypto_provider();
        let ws = client();
        // Nothing listens on a port once its listener is gone.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let why = connect(&ws, &format!("http://127.0.0.1:{port}/")).await.err().unwrap();
        assert!(!why.is_empty() && !why.contains("127.0.0.1"), "{why}");

        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = server.accept().await.unwrap();
            let n = s.read(&mut [0; 1024]).await.unwrap();
            assert!(n > 0);
            s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        });
        assert_eq!(connect(&ws, &url).await.err().unwrap(), "the server answered 503 Service Unavailable");
    }
}
