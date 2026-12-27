# Pending fixes

Known problems that can't be fixed in this repository yet, because the fix has to come from upstream first. Every CI
run checks each one with `tools/pending.py`, writes the result to the run's summary, and raises a warning when a fix
can be applied. Remove an entry here and in `tools/pending.py` once its fix is in.

## Unmaintained or unsound crates under Tauri

- **What:** RustSec warnings, not vulnerabilities: `paste` (RUSTSEC-2024-0436), `zvariant`, `zvariant_derive` and
  `zbus_names` (RUSTSEC-2026-0370, -0371, -0372) are unmaintained. Tauri 2.13 removed `proc-macro-error`,
  `rustls-pemfile` and the unsound `glib` 0.18.
- **Where they come from:** Tauri and its Linux and build-time dependencies. Recursa calls none of them directly.
- **Fixed when:** a Tauri update drops them from `Cargo.lock`.

## zbus on Linux

- **What:** a message with an unknown header field can cut a program off from D-Bus (RUSTSEC-2026-0724). `cargo audit`
  skips it through `.cargo/audit.toml`.
- **Where it comes from:** `tauri-plugin-notification` and `tauri-plugin-single-instance`, on Linux only. No Recursa
  download contains `zbus`: the Linux one is the command line. A Linux desktop app would, so fix this before building one.
- **Fixed when:** every `zbus` in `Cargo.lock` is 6.9.0 or later. The two plugins still ask for `zbus` 5. Then remove the
  advisory from `.cargo/audit.toml`.

## Patched tao and window-state

- **What:** `patches/` holds tao 0.38.0 and tauri-plugin-window-state 2.5.1 with our fixes (`patches/README.md`).
  On Windows, without them, window drags by the page stop after a quick click until the title bar is dragged, and a
  window saved maximized can restore to the screen's corner. On Windows 11 a theme change can also leave the Acrylic out
  of step.
- **Where:** `[patch.crates-io]` in `Cargo.toml`.
- **Fixed when:** releases of both carry the fixes. Then delete the folders and the `[patch.crates-io]` lines.

## Our copy of Tauri's Windows installer template

- **What:** Tauri's NSIS installer asks whether to uninstall an older version before installing a new one, with
  "uninstall" chosen. `crates/desktop/windows/installer.nsi` is Tauri's template with that page skipped on upgrades, as
  Tauri's own updater does, so an upgrade installs in place.
- **Where:** `bundle.windows.nsis.template` in `crates/desktop/tauri.windows.conf.json`.
- **Fixed when:** Tauri offers a setting for this. Until then, each Tauri CLI update needs the template copied again
  from its tag, with the changes marked "Recursa:" carried over; the check warns when `web/package.json` moves past
  the version the copy names.
