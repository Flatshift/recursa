# Platforms

What each build of Recursa can do. Generated from `crates/engine/src/caps.rs` by
`cargo test -p recursa-engine caps`; edit that file, not this one.

The command line runs on macOS, Windows and Linux; the app is macOS and Windows. The iOS build is not released.

| Feature | macOS | Windows | iOS | Browser (CLI) |
|---|---|---|---|---|
| Export runs as CSV or JSON | yes | yes | no | yes |
| Settings in its own window | yes | yes | no | no |
| Native menus | yes | yes | no | no |
| App menu bar | yes | no | no | no |
| Open at login, monitor from the menu bar or tray | yes | yes | no | no |
| Trace the route to a resolver | yes | yes | no | yes |

Trace route needs CAP_NET_RAW or root on Linux; macOS and Windows run it as the user.
