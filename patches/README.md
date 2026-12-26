# Patched dependencies

Each folder is a crate exactly as published on crates.io, with only the fixes below applied, used through
`[patch.crates-io]` in the workspace `Cargo.toml`. Every change is marked `Recursa patch`. Once a release carries a
fix, delete its folder and its `[patch.crates-io]` line, and its entry in `docs/PENDING.md` and `tools/pending.py`.
Every CI run's `tools/pending.py` says when a newer release is out, and when Cargo no longer uses a patch.

| Folder | Release | Fix |
|---|---|---|
| `tao` | 0.38.0 | Windows: a `drag_window` or `drag_resize_window` that starts no move or size loop, because the button is already up, leaves `dragging` set, and every later drag returns early. `dragging` is now also cleared once `DefWindowProcW` has handled `WM_NCLBUTTONDOWN`, which runs the loop if there is one. A theme change flips the window inactive and active to redraw its title bar, which can leave Windows 11's Acrylic drawn for the wrong state or theme; Windows 11 redraws without it, so only older builds do it now. `Cargo.toml` allows the crate's own warnings. |
| `tauri-plugin-window-state` | 2.5.1 | Only a change of position shifts `x`/`y` into `prev_x`/`prev_y`. Windows repeats `Moved` at the same place, and a repeat while maximized replaced the place from before maximizing with the maximized corner. |

A Tauri update that needs a newer release than the one here leaves the patch unused, and the fix with it: Cargo warns
that the patch "was not used in the crate graph". Check the new release for the fix; if it's still missing, copy the
new release here from `~/.cargo/registry/src` and apply the change again.
