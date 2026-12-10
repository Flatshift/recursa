//! Recursa's engine: a recursive DNS resolver benchmark that measures from the client.
//!
//! Both front ends sit on [`app::AppState`]: the CLI (terminal commands plus the browser UI
//! over a local HTTP server) and the desktop app (native window over IPC).

/// Which build this is: the git commit (`+dirty` when the tree had uncommitted changes) and when it was built.
pub const BUILD: &str = env!("RECURSA_BUILD");

/// What the engine calls itself to the services it fetches from.
pub(crate) const USER_AGENT: &str = concat!("Recursa-DNS-Benchmark/", env!("CARGO_PKG_VERSION"));

pub mod app;
pub(crate) mod attribution;
pub mod bench;
pub mod border;
pub mod calibrate;
pub mod caps;
pub(crate) mod catalog;
pub(crate) mod cdn;
pub(crate) mod clock;
pub(crate) mod cymru;
pub(crate) mod deepdive;
pub(crate) mod dns;
pub mod edge;
pub(crate) mod endpoints;
pub mod extended;
pub(crate) mod forwarder;
pub(crate) mod intel;
pub mod intercept;
pub mod leak;
pub(crate) mod link;
pub(crate) mod lock;
pub(crate) mod monitor;
pub(crate) mod namelist;
pub mod names;
pub mod net;
pub mod netmap;
pub(crate) mod netwatch;
pub mod ntp;
pub(crate) mod ntp_monitor;
pub mod ntp_report;
pub mod power;
pub(crate) mod probes;
pub(crate) mod regions;
pub mod resolve;
pub mod rov;
pub(crate) mod stats;
pub(crate) mod store;
pub mod sysdns;
pub mod trace;

/// Install the process-wide TLS crypto provider. Call once at startup, before any DoT,
/// DoH or HTTPS traffic. It is aws-lc-rs, which offers post-quantum key exchange (X25519MLKEM768) first.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    // aws-lc sets itself up on first use, which takes tens of milliseconds: that happens here, not in the first query a
    // run sends.
    let _ = unpredictable::<1>();
}

/// Bytes from the operating system's secure random source, for values that only work if an attacker can't guess them:
/// DNS query IDs, the random bits of an NTP origin timestamp, NTS unique identifiers and nonces, DNS client cookies,
/// the CLI's launch codes and session tokens.
pub fn unpredictable<const N: usize>() -> [u8; N] {
    // Kept once: building the whole provider each time allocates its cipher-suite and key-exchange lists.
    static RANDOM: std::sync::LazyLock<&'static dyn rustls::crypto::SecureRandom> =
        std::sync::LazyLock::new(|| rustls::crypto::aws_lc_rs::default_provider().secure_random);
    let mut b = [0u8; N];
    RANDOM.fill(&mut b).expect("the system random source");
    b
}
