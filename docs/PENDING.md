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

## Patched tao and window-state

- **What:** `patches/` holds tao 0.38.0 and tauri-plugin-window-state 2.5.1, each with one fix (`patches/README.md`).
  On Windows, without them, window drags by the page stop after a quick click until the title bar is dragged, and a
  window saved maximized can restore to the screen's corner.
- **Where:** `[patch.crates-io]` in `Cargo.toml`.
- **Fixed when:** releases of both carry the fixes. Then delete the folders and the `[patch.crates-io]` lines.

## TypeScript 7

- **What:** the interface stays on TypeScript 6.
- **Why:** svelte-check's peer range ends at TypeScript 6.
- **Fixed when:** a svelte-check release accepts TypeScript 7. Then update both together.
