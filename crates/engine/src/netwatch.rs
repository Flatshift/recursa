//! Noticing that the computer has moved to another network, so the state read at launch (system resolvers, public address,
//! interception, leak) is read again instead of being kept for a network that is gone.
//!
//! A [`Fingerprint`] says which network this is: the interface, the gateway (and its link-layer address, which tells two
//! home routers on 192.168.1.1 apart), and the system resolvers (one in common is enough). [`Debounce`] decides when a change is real. The loop in
//! [`spawn`] reads a fingerprint every ten seconds and hands a settled change to [`AppState::network_changed`].

use crate::app::AppState;
use crate::bench;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;

/// A change must stand this long before it counts, so a flapping link or a half-finished DHCP exchange doesn't.
const SETTLE_MS: i64 = 1000;
/// Re-detecting twice within this is pointless: the second change waits it out.
const COOLDOWN_MS: i64 = 5000;
/// The first ASN retry comes this long after the address was found, then doubles up to [`ASN_RETRY_MAX_MS`].
const ASN_RETRY_MS: i64 = 30_000;
const ASN_RETRY_MAX_MS: i64 = 600_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    pub iface: Option<String>,
    pub gateway: Option<IpAddr>,
    /// A salted hash of the gateway's link-layer address. The salt lives in memory for this process only, so the value
    /// means nothing outside it and is never stored, logged or exported.
    pub gateway_mac: Option<u64>,
    pub resolvers: Vec<IpAddr>,
}

impl Fingerprint {
    /// Blocking: runs system commands.
    pub fn read() -> Self {
        static SALT: OnceLock<RandomState> = OnceLock::new();
        let (gateway, iface) = crate::sysdns::default_route();
        let gateway_mac = gateway.and_then(crate::sysdns::gateway_link_address).map(|mac| SALT.get_or_init(RandomState::new).hash_one(mac));
        Fingerprint { iface, gateway, gateway_mac, resolvers: crate::sysdns::discover() }
    }

    /// Something to reach the network through: a gateway or at least one resolver.
    pub fn online(&self) -> bool {
        self.gateway.is_some() || !self.resolvers.is_empty()
    }

    /// The same network. A missing link-layer address on either side is not a difference: the ARP entry is often absent just
    /// after a change, and a VPN's gateway has none. The resolver lists need only share a server: router advertisements add
    /// and withdraw IPv6 resolvers on a network that hasn't changed.
    pub fn same_network(&self, other: &Self) -> bool {
        self.iface == other.iface
            && self.gateway == other.gateway
            && (self.resolvers.iter().any(|r| other.resolvers.contains(r)) || (self.resolvers.is_empty() && other.resolvers.is_empty()))
            && match (self.gateway_mac, other.gateway_mac) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }
}

/// Decides, from the fingerprints seen so far, when a re-detect should fire.
pub(crate) struct Debounce {
    applied: Option<Fingerprint>,
    /// A different network, and when it was first seen.
    pending: Option<(Fingerprint, i64)>,
    last_fire: Option<i64>,
    online: bool,
}

impl Default for Debounce {
    fn default() -> Self {
        Debounce { applied: None, pending: None, last_fire: None, online: true }
    }
}

impl Debounce {
    /// Whether the last fingerprint had a way out. True until the first read.
    pub fn online(&self) -> bool {
        self.online
    }

    /// A different network has been seen and is waiting to settle.
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether `seen` is a network other than the applied one.
    pub fn differs(&self, seen: &Fingerprint) -> bool {
        self.applied.as_ref().is_some_and(|a| !a.same_network(seen))
    }

    /// `seen` was acted on elsewhere (the check before a run): it is the applied network now.
    pub fn mark_applied(&mut self, now_ms: i64, seen: &Fingerprint) {
        self.applied = Some(seen.clone());
        self.pending = None;
        self.last_fire = Some(now_ms);
        self.online = true;
    }

    /// Feed one reading. True exactly when a re-detect should happen now; `seen` is then the applied network.
    pub fn step(&mut self, now_ms: i64, seen: &Fingerprint) -> bool {
        self.online = seen.online();
        let Some(applied) = &mut self.applied else {
            self.applied = Some(seen.clone());
            return false;
        };
        if !seen.online() {
            self.pending = None;
            return false;
        }
        if applied.same_network(seen) {
            // The ARP entry showed up after the change: learn it without calling that a change.
            if applied.gateway_mac.is_none() {
                applied.gateway_mac = seen.gateway_mac;
            }
            self.pending = None;
            return false;
        }
        let since = match &self.pending {
            Some((p, since)) if p.same_network(seen) => *since,
            _ => now_ms,
        };
        self.pending = Some((seen.clone(), since));
        if now_ms - since < SETTLE_MS || self.last_fire.is_some_and(|t| now_ms - t < COOLDOWN_MS) {
            return false;
        }
        self.applied = Some(seen.clone());
        self.pending = None;
        self.last_fire = Some(now_ms);
        true
    }
}

/// The loop: watch for a network change, and ask again for an AS the lookup missed. Does nothing during a run, which
/// records one network and must not be disturbed.
pub(crate) fn spawn(app: Arc<AppState>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let power = crate::power::watch();
        let mut woke = power.woke_at.load(Ordering::Relaxed);
        let mut seen_gen = *app.network.borrow();
        // When the AS is next asked for (0 = not scheduled) and the wait after that.
        let mut asn_at = 0i64;
        let mut asn_wait = ASN_RETRY_MS;
        loop {
            let wait = if app.netwatch.lock().unwrap().pending() { 500 } else { 10_000 };
            let mut slept = 0;
            while slept < wait {
                tokio::time::sleep(Duration::from_millis(500)).await;
                slept += 500;
                // After a wake the network usually needs a moment to come up: look 2 s later, not at the next tick.
                let now_woke = power.woke_at.load(Ordering::Relaxed);
                if now_woke != woke {
                    woke = now_woke;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    break;
                }
            }
            if app.run_active.load(Ordering::SeqCst) {
                continue;
            }
            let Ok(fp) = tokio::task::spawn_blocking(Fingerprint::read).await else { continue };
            let now = bench::now_ms();
            let fire = app.netwatch.lock().unwrap().step(now, &fp);
            let online = fp.online();
            if fire {
                app.network_changed(fp.resolvers);
            }
            if *app.network.borrow() != seen_gen {
                seen_gen = *app.network.borrow();
                (asn_at, asn_wait) = (0, ASN_RETRY_MS);
            }
            let vantage = app.vantage.read().unwrap().clone();
            // A detection is still going: it reports on its own, and the retry schedule keeps its place.
            if vantage.is_null() {
                continue;
            }
            let addr = address(&vantage);
            if !online || (addr.is_some() && vantage["network"]["asn"].is_number()) {
                (asn_at, asn_wait) = (0, ASN_RETRY_MS);
                continue;
            }
            if asn_at == 0 {
                asn_at = now + asn_wait;
            }
            if now < asn_at {
                continue;
            }
            // No public address at all: the lookups ran before the link passed traffic (just after a wake, say), and what
            // the other checks found then is as doubtful. Look at the whole network again, as the same network.
            let Some(ip) = addr else {
                app.detect_network();
                app.network.send_modify(|_| {});
                asn_wait = (asn_wait * 2).min(ASN_RETRY_MAX_MS);
                asn_at = bench::now_ms() + asn_wait;
                continue;
            };
            let network = app.intel.network_of(ip).await;
            if network["asn"].is_number() {
                let mut v = app.vantage.write().unwrap();
                // Only if it is still the address and the detection hasn't started over meanwhile.
                if v["ipv4"] == vantage["ipv4"] && v["ipv6"] == vantage["ipv6"] && *app.network.borrow() == seen_gen {
                    v["network"] = network;
                    drop(v);
                    // The network is the same one: tell the front ends without starting the monitors afresh.
                    app.network.send_modify(|_| {});
                }
            }
            asn_wait = (asn_wait * 2).min(ASN_RETRY_MAX_MS);
            asn_at = bench::now_ms() + asn_wait;
        }
    })
}

/// The public address a vantage holds, IPv4 first.
pub(crate) fn address(vantage: &serde_json::Value) -> Option<IpAddr> {
    [&vantage["ipv4"], &vantage["ipv6"]].into_iter().find_map(|v| v.as_str()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vantage_without_an_address_has_none() {
        use serde_json::json;
        assert_eq!(address(&json!({ "ipv4": null, "ipv6": null, "v6": "none" })), None);
        assert_eq!(address(&json!(null)), None);
        assert_eq!(address(&json!({ "ipv4": "198.51.100.7", "ipv6": null })), Some("198.51.100.7".parse().unwrap()));
        assert_eq!(address(&json!({ "ipv4": null, "ipv6": "2001:db8::7" })), Some("2001:db8::7".parse().unwrap()));
    }

    fn fp(gw: Option<&str>, mac: Option<u64>, dns: &[&str]) -> Fingerprint {
        Fingerprint {
            iface: Some("en0".into()),
            gateway: gw.map(|g| g.parse().unwrap()),
            gateway_mac: mac,
            resolvers: dns.iter().map(|d| d.parse().unwrap()).collect(),
        }
    }

    fn home() -> Fingerprint {
        fp(Some("192.168.1.1"), Some(1), &["192.168.1.1"])
    }

    fn cafe() -> Fingerprint {
        fp(Some("10.0.0.1"), Some(2), &["10.0.0.1"])
    }

    fn offline() -> Fingerprint {
        fp(None, None, &[])
    }

    #[test]
    fn same_network_ignores_a_missing_mac_but_not_a_different_one() {
        assert!(home().same_network(&home()));
        assert!(home().same_network(&fp(Some("192.168.1.1"), None, &["192.168.1.1"])));
        assert!(fp(Some("192.168.1.1"), None, &["192.168.1.1"]).same_network(&home()));
        assert!(!home().same_network(&fp(Some("192.168.1.1"), Some(9), &["192.168.1.1"])));
        assert!(!home().same_network(&cafe()));
    }

    #[test]
    fn same_network_needs_only_one_resolver_in_common() {
        let a = fp(Some("192.168.1.1"), Some(1), &["192.0.2.1", "192.0.2.2"]);
        // Router advertisements added two IPv6 resolvers ahead of the same two.
        assert!(a.same_network(&fp(Some("192.168.1.1"), Some(1), &["2001:db8::1", "2001:db8::2", "192.0.2.1", "192.0.2.2"])));
        assert!(a.same_network(&fp(Some("192.168.1.1"), Some(1), &["192.0.2.2", "192.0.2.1"])));
        // DNS set by hand to something else: looked at again.
        assert!(!a.same_network(&fp(Some("192.168.1.1"), Some(1), &["198.51.100.1"])));
        assert!(!a.same_network(&fp(Some("192.168.1.1"), Some(1), &[])));
        assert!(fp(None, None, &[]).same_network(&fp(None, None, &[])));
    }

    #[test]
    fn online_needs_a_gateway_or_a_resolver() {
        assert!(!offline().online());
        assert!(fp(Some("10.0.0.1"), None, &[]).online());
        assert!(fp(None, None, &["1.1.1.1"]).online());
    }

    #[test]
    fn first_sight_is_applied_without_firing() {
        let mut d = Debounce::default();
        assert!(!d.step(0, &home()));
        assert!(!d.step(20_000, &home()));
    }

    #[test]
    fn a_change_fires_once_it_has_stood_a_second() {
        let mut d = Debounce::default();
        d.step(0, &home());
        assert!(!d.step(10_000, &cafe()));
        assert!(d.pending());
        assert!(!d.step(10_999, &cafe()));
        assert!(d.step(11_000, &cafe()));
        assert!(!d.pending());
        assert!(!d.step(12_000, &cafe()));
    }

    #[test]
    fn flapping_within_a_second_does_not_fire() {
        let mut d = Debounce::default();
        d.step(0, &home());
        assert!(!d.step(10_000, &cafe()));
        // Back to the applied network before it settled.
        assert!(!d.step(10_500, &home()));
        assert!(!d.pending());
        // A fresh change starts its second again.
        assert!(!d.step(10_900, &cafe()));
        assert!(!d.step(11_800, &cafe()));
        assert!(d.step(11_900, &cafe()));
    }

    #[test]
    fn offline_never_fires_and_the_same_network_returning_does_not() {
        let mut d = Debounce::default();
        d.step(0, &home());
        assert!(!d.step(10_000, &offline()));
        assert!(!d.online());
        assert!(!d.step(20_000, &offline()));
        assert!(!d.step(30_000, &home()));
        assert!(d.online());
        assert!(!d.step(40_000, &home()));
    }

    #[test]
    fn a_different_network_after_offline_fires() {
        let mut d = Debounce::default();
        d.step(0, &home());
        d.step(10_000, &offline());
        assert!(!d.step(20_000, &cafe()));
        assert!(d.step(21_000, &cafe()));
    }

    #[test]
    fn two_changes_within_five_seconds_fire_the_second_late() {
        let mut d = Debounce::default();
        d.step(0, &home());
        d.step(10_000, &cafe());
        assert!(d.step(11_000, &cafe()));
        assert!(!d.step(12_000, &home()));
        assert!(!d.step(13_000, &home()));
        assert!(!d.step(15_999, &home()));
        assert!(d.step(16_000, &home()));
    }

    #[test]
    fn a_mac_that_turns_up_is_adopted_silently() {
        let mut d = Debounce::default();
        d.step(0, &fp(Some("192.168.1.1"), None, &["192.168.1.1"]));
        assert!(!d.step(10_000, &home()));
        assert!(!d.pending());
        // Now the MAC counts: another router on the same address is a change.
        assert!(!d.step(20_000, &fp(Some("192.168.1.1"), Some(7), &["192.168.1.1"])));
        assert!(d.step(21_000, &fp(Some("192.168.1.1"), Some(7), &["192.168.1.1"])));
    }

    #[test]
    fn the_pre_run_check_marks_a_network_applied() {
        let mut d = Debounce::default();
        d.step(0, &home());
        assert!(d.differs(&cafe()));
        d.mark_applied(5_000, &cafe());
        assert!(!d.differs(&cafe()));
        assert!(!d.step(10_000, &cafe()));
    }
}
