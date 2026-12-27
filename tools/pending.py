#!/usr/bin/env python3
"""Check the pending fixes in docs/PENDING.md: is a fix out yet?

Each check prints a line and adds a row to the CI run's summary. When a fix can be applied, or a problem is gone, it
also raises a GitHub Actions warning so the run shows it. It never fails the build: the problems are known.

Usage: python3 -I tools/pending.py    (needs cargo and network access to crates.io)
"""

import json
import os
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UA = "recursa-pending-check (https://github.com/flatshift/recursa)"


def ver(s):
    return tuple(int(x) for x in re.findall(r"\d+", s)[:3])


def locked():
    """Every package in Cargo.lock: name -> list of versions."""
    out = {}
    for name, v in re.findall(r'^name = "([^"]+)"\nversion = "([^"]+)"', (ROOT / "Cargo.lock").read_text(encoding="utf-8"), re.M):
        out.setdefault(name, []).append(v)
    return out


def dry_run():
    """What `cargo update` would change, without changing it."""
    # Cargo writes UTF-8 whatever the locale; text mode alone would decode in the system code page (cp1252 on Windows).
    r = subprocess.run(["cargo", "update", "--dry-run"], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    return r.stderr


def fetch_json(url):
    req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.load(r)


def cleared(name, v, plan, fixed=None):
    """Does `cargo update` remove this exact locked version, or (with `fixed`) move it to `fixed` or later? Several
    versions of a crate can be locked at once: a line about some other one proves nothing."""
    version = re.escape(v) + r"(?![\w.])"
    if re.search(rf"Removing {re.escape(name)} v{version}", plan):
        return True
    m = fixed and re.search(rf"Updating {re.escape(name)} v{version} -> v(\S+)", plan)
    return bool(m) and ver(m.group(1)) >= fixed


def tauri_crates(lock, plan):
    names = ["paste", "proc-macro-error", "rustls-pemfile", "zvariant", "zvariant_derive", "zbus_names"]
    # RUSTSEC-2024-0429 is patched in glib 0.20.0: 0.19 is still unsound.
    glib_fixed = (0, 20)
    # Each locked version on its own: an unmaintained crate is gone only when removed, a flagged glib also when moved
    # past the fix ("Updating glib v0.18.5 -> v0.20.0").
    left = [(n, v, None) for n in names for v in lock.get(n, [])]
    left += [("glib", v, glib_fixed) for v in lock.get("glib", []) if ver(v) < glib_fixed]
    if not left:
        return "resolved", "none of them is in Cargo.lock any more"
    gone = [f"{n} {v}" for n, v, fixed in left if cleared(n, v, plan, fixed)]
    if gone:
        return "available", f"cargo update removes or fixes {', '.join(gone)}"
    return "pending", f"still in Cargo.lock: {', '.join(f'{n} {v}' for n, v, _ in left)}"


def zbus(lock, plan):
    # RUSTSEC-2026-0724 is patched in 6.9.0. The advisory can go only once every locked version is past it.
    fixed = (6, 9, 0)
    left = [v for v in lock.get("zbus", []) if ver(v) < fixed]
    if not left:
        return "resolved", "no zbus before 6.9.0 in Cargo.lock: remove the advisory from .cargo/audit.toml"
    if all(cleared("zbus", v, plan, fixed) for v in left):
        return "available", f"cargo update removes or fixes zbus {', '.join(left)}"
    return "pending", f"still in Cargo.lock: zbus {', '.join(left)}"


# The crates in patches/: a published release with our fixes (patches/README.md).
PATCHED = {"tao": "0.38.0", "tauri-plugin-window-state": "2.5.1"}


def patched(lock, plan):
    # Cargo.lock lists a crate patched with a path without a source.
    text = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    unused = [n for n in PATCHED if not re.search(rf'^name = "{re.escape(n)}"\nversion = "[^"]+"\n(?!source = )', text, re.M)]
    if unused:
        return "available", f"Cargo.lock takes {', '.join(unused)} from crates.io, so the patch is unused: check that release for the fix"
    newer = []
    for name, have in PATCHED.items():
        latest = fetch_json(f"https://crates.io/api/v1/crates/{name}")["crate"]["max_stable_version"]
        if ver(latest) > ver(have):
            newer.append(f"{name} {latest}")
    if newer:
        return "available", f"newer than the patched releases: {', '.join(newer)}; check them for the fix"
    return "pending", "no release after " + ", ".join(f"{n} {v}" for n, v in PATCHED.items())


def nsis_template(lock, plan):
    # The copy names the Tauri CLI release it came from on its first line.
    head = (ROOT / "crates/desktop/windows/installer.nsi").read_text(encoding="utf-8").splitlines()[0]
    m = re.search(r"Tauri CLI (\d+\.\d+\.\d+)", head)
    copied = m.group(1) if m else "?"
    pkg = json.loads((ROOT / "web/package.json").read_text(encoding="utf-8"))
    cli = pkg.get("devDependencies", {}).get("@tauri-apps/cli", "")
    if ver(cli) != ver(copied):
        return "available", f"the template is from Tauri CLI {copied}, the build uses {cli}: copy it again from that tag"
    return "pending", f"the template matches Tauri CLI {cli}; no setting to skip the reinstall page yet"


def data(s):
    """A workflow command's message, escaped as GitHub Actions asks."""
    return s.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def prop(s):
    """A workflow command's property value: a comma or colon would otherwise end it."""
    return data(s).replace(":", "%3A").replace(",", "%2C")


CHECKS = [
    ("Unmaintained crates under Tauri", tauri_crates),
    ("zbus on Linux", zbus),
    ("Patched tao and window-state", patched),
    ("Our copy of Tauri's Windows installer template", nsis_template),
]


def main():
    lock, plan = locked(), dry_run()
    rows = []
    for title, check in CHECKS:
        try:
            state, detail = check(lock, plan)
        except Exception as e:  # A registry that's down is no reason to fail a build.
            state, detail = "unknown", f"check failed: {e}"
        print(f"{state:9} {title}: {detail}")
        if state in ("available", "resolved"):
            print(f"::warning title={prop(f'Pending fix {state}: {title}')}::{data(detail)}. See docs/PENDING.md.")
        rows.append(f"| {title} | {state} | {detail} |")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write("### Pending fixes (docs/PENDING.md)\n\n| Item | State | Detail |\n|---|---|---|\n")
            f.write("\n".join(rows) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
