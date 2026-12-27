// Stamps the build into the binary as `RECURSA_BUILD` ("d8c0189 · 2026-10-10 03:41 PDT"), so the About screens can show
// which build is running. It reruns when the sources, data, built UI or git state change, which is when a new build starts.
use std::process::Command;

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Seconds since 1970 as "2026-10-10 10:41 UTC".
fn utc(secs: u64) -> String {
    let (mut days, mut year) = (secs / 86_400, 1970);
    let leap = |y: u64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 1;
    for len in [31, 28 + u64::from(leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < len {
            break;
        }
        days -= len;
        month += 1;
    }
    format!("{year}-{month:02}-{:02} {:02}:{:02} UTC", days + 1, secs / 3600 % 24, secs / 60 % 60)
}

fn main() {
    for p in ["src", "../../data", "../../web/dist", "../../.git/HEAD", "../../.git/index"] {
        // Only paths that exist: a missing one would make cargo rerun this script on every build.
        if p.starts_with("../../.git") && !std::path::Path::new(p).exists() {
            continue;
        }
        println!("cargo:rerun-if-changed={p}");
    }
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let commit = run("git", &["rev-parse", "--short=7", "HEAD"]).filter(|s| !s.is_empty());
    // `git status` can call a file changed when only its line endings differ, as a build leaves one on Windows. This
    // compares contents, and exits with 1 for a difference.
    let dirty = Command::new("git").args(["diff", "--quiet", "HEAD"]).output().is_ok_and(|o| o.status.code() == Some(1));
    // SOURCE_DATE_EPOCH pins the stamp for reproducible builds. Windows has no `date` command, so there the stamp is in UTC.
    let when = match std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|e| e.parse().ok()) {
        Some(e) => utc(e),
        // The local zone's name, except that Git for Windows' `date` (a Windows CI runner's) calls UTC "CUT".
        None => run("date", &["+%Y-%m-%d %H:%M %Z"])
            .map(|s| s.replace(" CUT", " UTC"))
            .unwrap_or_else(|| utc(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))),
    };
    let build = match commit {
        Some(c) => format!("{c}{}", if dirty { "+dirty" } else { "" }),
        None => "unknown".into(),
    };
    println!("cargo:rustc-env=RECURSA_BUILD={build} · {when}");
}
