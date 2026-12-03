//! Is a local resolver a DNS forwarder, like the dnsmasq inside most home routers and Pi-hole?
//!
//! Such a resolver isn't an alternative to choose: it answers repeats from a small cache on your
//! own network and forwards everything else to whatever it is set to use. Benchmarks show it as a
//! baseline and never name it the best pick, but ISP and other resolvers still compete.
//!
//! The rule, in order (settled 2026-12; change it only with a case these three get wrong):
//! 1. It names itself dnsmasq or Pi-hole in `version.bind`: a forwarder.
//! 2. It is the default gateway: a forwarder, unless a lookup through it is seen to leave from this
//!    network's own public IPv4 address: it recurses for itself, or hands off to a server on this
//!    network that does, and either way the names are resolved here.
//! 3. Anything else: not a forwarder.
//!
//! Why not judge the gateway by its `version.bind` text: recursive gateways (pfSense, OPNsense) hide
//! it by default, and a proxy can relay its upstream's answer ("9.18…"), so the text proves nothing
//! either way. The egress test can only prove recursion. When it can't tell (public address unknown,
//! carrier NAT, the lookup left over IPv6) the gateway stays a forwarder, the common case.

use crate::dns::{self, QuerySpec};
use crate::net::{Exchanger, UdpX};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Text a device on the network supplied, made safe to show: printable ASCII, at most 80 characters.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| (' '..='~').contains(c)).take(80).collect::<String>().trim().to_string()
}

/// What `version.bind` says, as a short description, if it names a forwarder we know.
pub fn describe(version: &str) -> Option<String> {
    let v = version.trim();
    let lower = v.to_ascii_lowercase();
    if lower.contains("pi-hole") {
        Some(format!("Pi-hole ({v})"))
    } else if lower.contains("dnsmasq") {
        Some(format!("dnsmasq ({v})"))
    } else {
        None
    }
}

/// The first non-empty answer, cleaned, to a CHAOS TXT question (`version.bind`, `id.server`) asked through `x`.
pub fn chaos_txt(x: &mut dyn Exchanger, name: &str, timeout: Duration) -> Option<String> {
    let m = dns::ask_msg(x, &QuerySpec::chaos_txt(name), timeout).ok()?;
    m.txt_answers().into_iter().map(|t| clean(&t)).find(|t| !t.is_empty())
}

/// Ask a resolver for its version name over plain DNS. Blocking; a second at most.
pub fn version_bind(ip: IpAddr) -> Option<String> {
    let mut x = UdpX::connect(SocketAddr::new(ip, 53)).ok()?;
    chaos_txt(&mut x, "version.bind", Duration::from_millis(900))
}

/// The IPv4 address a resolver's own lookups reach authoritative servers from. Blocking; two seconds at most.
fn egress(ip: IpAddr) -> Option<IpAddr> {
    let mut x = UdpX::connect(SocketAddr::new(ip, 53)).ok()?;
    let m = dns::ask_msg(&mut x, &QuerySpec::new("whoami.akamai.net", dns::TYPE_A), Duration::from_secs(2)).ok()?;
    m.ipv4_answers().first().map(|a| IpAddr::V4(*a))
}

/// The module's rule, on what was found: `named` from `version.bind`, `recurses` from the egress test.
fn role(named: Option<String>, is_gateway: bool, recurses: impl FnOnce() -> bool) -> Option<String> {
    match (named, is_gateway) {
        (Some(n), true) => Some(format!("{n}, your default gateway")),
        (Some(n), false) => Some(n),
        (None, true) if !recurses() => Some("your default gateway (a router's DNS proxy)".into()),
        (None, _) => None,
    }
}

/// A description of the forwarder at `ip`, when it is one (see the module's rule). `public` is this network's public
/// IPv4 address, when known. Only private addresses are ever asked. Blocking.
pub fn identify(ip: IpAddr, gateway: Option<IpAddr>, public: Option<IpAddr>) -> Option<String> {
    if !crate::catalog::is_private(&ip) {
        return None;
    }
    let named = version_bind(ip).and_then(|v| describe(&v));
    role(named, gateway == Some(ip), || public.is_some() && egress(ip) == public)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dnsmasq_and_pi_hole_name_themselves() {
        assert_eq!(describe("dnsmasq-pi-hole-v2.93").as_deref(), Some("Pi-hole (dnsmasq-pi-hole-v2.93)"));
        assert_eq!(describe("dnsmasq-UNKNOWN").as_deref(), Some("dnsmasq (dnsmasq-UNKNOWN)"));
        assert_eq!(describe("dnsmasq-2.90").as_deref(), Some("dnsmasq (dnsmasq-2.90)"));
        // Real recursive resolvers that run on a LAN are alternatives like any other.
        assert_eq!(describe("unbound 1.19.0"), None);
        assert_eq!(describe("9.18.24-1-Debian"), None);
        assert_eq!(describe(""), None);
    }

    /// The module's rule, case by case. A change here is a change of the rule: read the module comment first.
    #[test]
    fn the_rule_names_forwarders_and_proves_a_gateway_recursive_only_by_its_egress() {
        let proxy = Some("your default gateway (a router's DNS proxy)".to_string());
        let pi = || Some("Pi-hole (x)".to_string());
        // 1. Named: a forwarder wherever it sits, and the egress test is never asked.
        assert_eq!(role(pi(), false, || unreachable!()), pi());
        assert_eq!(role(pi(), true, || unreachable!()).as_deref(), Some("Pi-hole (x), your default gateway"));
        // 2. The gateway: a forwarder unless its lookups leave from our own public address.
        assert_eq!(role(None, true, || false), proxy);
        assert_eq!(role(None, true, || true), None);
        // 3. Anything else is a resolver like any other.
        assert_eq!(role(None, false, || unreachable!()), None);
    }

    #[test]
    fn text_from_the_network_is_made_safe_to_show() {
        assert_eq!(clean("dnsmasq-2.90"), "dnsmasq-2.90");
        assert_eq!(clean("a\u{0}b\u{1b}[31mc\n"), "ab[31mc");
        assert_eq!(clean(&"x".repeat(300)).len(), 80);
        assert_eq!(clean("  \u{7f}é "), "");
    }

    #[test]
    fn public_addresses_are_never_asked() {
        assert_eq!(identify("1.1.1.1".parse().unwrap(), None, None), None);
        assert_eq!(identify("203.0.113.9".parse().unwrap(), Some("203.0.113.9".parse().unwrap()), None), None);
    }
}
