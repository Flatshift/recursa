//! The DNS leak test: where do this computer's lookups really leave the network?
//!
//! A few "who asked" names answer with the address of the recursive resolver that queried them. They are asked two
//! ways: through the operating system's resolver, the path every app takes, and straight to each resolver the system
//! is set to use. An egress network seen on the first path and never on the second is a mismatch: a VPN or profile
//! resolver, an IPv6 resolver or a second upstream may be answering. Browsers with their own secure DNS bypass the
//! system path and are not covered. The echo names take no random labels, so each gives one answer per TTL.

use std::net::{IpAddr, ToSocketAddrs};

use crate::dns::{RData, TYPE_A, TYPE_AAAA};

/// The echo names and the record types each is asked for on the configured path.
const ECHOES: [(&str, &[u16]); 4] = [
    ("whoami.akamai.net", &[TYPE_A]),
    ("whoami.v4.powerdns.org", &[TYPE_A]),
    ("whoami.v6.powerdns.org", &[TYPE_AAAA]),
    ("whoami.ultradns.net", &[TYPE_A, TYPE_AAAA]),
];

/// What the two paths gave back.
#[derive(Debug, Default)]
pub struct Gathered {
    pub servers: Vec<IpAddr>,
    /// Echo name and the egress address it answered with, through the system resolver.
    pub system: Vec<(&'static str, IpAddr)>,
    /// Resolver asked, echo name and the egress address it answered with.
    pub configured: Vec<(IpAddr, &'static str, IpAddr)>,
    /// Echo names that gave no usable address through the system resolver.
    pub unanswered: Vec<&'static str>,
}

/// An answer is an egress address only when it is a routable one: filtering resolvers answer blocked names with
/// `0.0.0.0`, and a private address is a local forwarder, not a network.
fn usable(ip: &IpAddr) -> bool {
    !ip.is_unspecified() && !crate::catalog::is_private(ip)
}

fn push<T: PartialEq>(v: &mut Vec<T>, x: T) {
    if !v.contains(&x) {
        v.push(x);
    }
}

/// Ask every echo name both ways. Blocking, and one question at a time: resolvers refuse bursts.
pub fn gather() -> Gathered {
    let servers = crate::sysdns::discover();
    let mut out = Gathered { servers: servers.clone(), ..Gathered::default() };
    for (name, _) in ECHOES {
        let mut answered = false;
        for addr in (name, 0u16).to_socket_addrs().into_iter().flatten() {
            let ip = addr.ip().to_canonical();
            if usable(&ip) {
                answered = true;
                push(&mut out.system, (name, ip));
            }
        }
        if !answered {
            out.unanswered.push(name);
        }
    }
    for server in servers {
        let resolve = crate::resolve::Resolve::new(vec![server]);
        for (name, qtypes) in ECHOES {
            for &qtype in qtypes {
                let Ok(msg) = resolve.query(name, qtype) else { continue };
                for r in &msg.answers {
                    let ip = match r.data {
                        RData::A(a) => IpAddr::V4(a),
                        RData::Aaaa(a) => IpAddr::V6(a),
                        _ => continue,
                    };
                    if usable(&ip) {
                        push(&mut out.configured, (server, name, ip));
                    }
                }
            }
        }
    }
    out
}

/// An egress address and the AS it belongs to, when that could be looked up.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub ip: IpAddr,
    pub asn: Option<u64>,
}

/// Whether the configured path shows the network `s` leaves by: the same AS, or when either AS is unknown, the same
/// address. `None` when nothing matches and an AS is unknown: one operator leaves by many addresses, so a different
/// address alone decides nothing.
pub fn expected(s: &Seen, configured: &[Seen]) -> Option<bool> {
    let same = |c: &Seen| match (s.asn, c.asn) {
        (Some(a), Some(b)) => a == b,
        _ => s.ip == c.ip,
    };
    if configured.iter().any(same) {
        Some(true)
    } else if s.asn.is_none() || configured.iter().any(|c| c.asn.is_none()) {
        None
    } else {
        Some(false)
    }
}

/// `"unknown"` when either path gave nothing, `"mismatch"` when the system path shows an egress the configured one
/// doesn't, `"unknown"` when that can't be told for one of them, else `"match"`.
pub fn verdict(system: &[Seen], configured: &[Seen]) -> &'static str {
    let each: Vec<Option<bool>> = system.iter().map(|s| expected(s, configured)).collect();
    if system.is_empty() || configured.is_empty() {
        "unknown"
    } else if each.contains(&Some(false)) {
        "mismatch"
    } else if each.contains(&None) {
        "unknown"
    } else {
        "match"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(ip: &str, asn: Option<u64>) -> Seen {
        Seen { ip: ip.parse().unwrap(), asn }
    }

    #[test]
    fn the_same_as_with_different_addresses_matches() {
        let system = [seen("104.23.210.10", Some(13335))];
        let configured = [seen("172.70.1.2", Some(13335))];
        assert_eq!(verdict(&system, &configured), "match");
    }

    #[test]
    fn a_foreign_as_is_a_mismatch() {
        let system = [seen("104.23.210.10", Some(13335)), seen("203.0.113.9", Some(64500))];
        let configured = [seen("172.70.1.2", Some(13335))];
        assert_eq!(verdict(&system, &configured), "mismatch");
        assert_eq!(expected(&system[1], &configured), Some(false));
    }

    #[test]
    fn an_unknown_as_falls_back_to_the_address() {
        let configured = [seen("203.0.113.9", None)];
        assert_eq!(verdict(&[seen("203.0.113.9", Some(64500))], &configured), "match");
        assert_eq!(verdict(&[seen("203.0.113.9", None)], &[seen("203.0.113.9", Some(64500))]), "match");
    }

    #[test]
    fn an_unknown_as_with_another_address_decides_nothing() {
        let known = [seen("172.70.1.2", Some(13335))];
        assert_eq!(verdict(&[seen("203.0.113.10", Some(64500))], &[seen("203.0.113.9", None)]), "unknown");
        assert_eq!(verdict(&[seen("104.23.210.10", None)], &known), "unknown");
        assert_eq!(expected(&seen("104.23.210.10", None), &known), None);
        // A foreign AS is still a mismatch when another lookup failed.
        assert_eq!(verdict(&[seen("104.23.210.10", None), seen("203.0.113.9", Some(64500))], &known), "mismatch");
    }

    #[test]
    fn either_side_empty_is_unknown() {
        let one = [seen("203.0.113.9", Some(64500))];
        assert_eq!(verdict(&[], &one), "unknown");
        assert_eq!(verdict(&one, &[]), "unknown");
        assert_eq!(verdict(&[], &[]), "unknown");
    }

    #[test]
    fn unspecified_and_private_answers_are_not_egress() {
        for ip in ["0.0.0.0", "::", "192.168.1.1", "127.0.0.1", "fd00::1"] {
            assert!(!usable(&ip.parse().unwrap()), "{ip}");
        }
        assert!(usable(&"104.23.210.10".parse().unwrap()));
    }
}
