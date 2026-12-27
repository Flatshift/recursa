# Recursa

[![Latest release](https://img.shields.io/github/v/release/Flatshift/recursa)](https://github.com/Flatshift/recursa/releases/latest)
[![CI](https://github.com/Flatshift/recursa/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Flatshift/recursa/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/github/license/Flatshift/recursa)](LICENSE)

A recursive DNS resolver benchmark that measures from **your** computer. It compares public resolvers (Cloudflare, Google,
Quad9, OpenDNS, Control D, NextDNS, DNS4EU, …), your system or ISP resolver, and any custom server. It
covers latency, what each resolver actually does, how well it maps you onto CDNs, and how reliable it is.

**[Download for macOS, Windows or Linux](https://github.com/Flatshift/recursa/releases/latest)**, or see [Install](#install).

![A finished benchmark in Recursa: the pick for this network and why, with fastest answers, cache, fresh lookups, CDN edges, protection, privacy and steadiness](docs/images/overview.png)

It comes two ways, built from the same engine and interface:

* **The Recursa app** for macOS and Windows. It keeps a menu-bar (tray) item, so monitoring continues with the window
  closed, and it can open at login.
* **`recursa`**, a single command-line binary. It runs benchmarks in the terminal, or serves the same interface to your
  browser on `127.0.0.1`.

[docs/PLATFORMS.md](docs/PLATFORMS.md) lists what each build can do.

## Why benchmark

Which resolver is fastest depends on where you are: how far its nearest site is, how your ISP reaches it, and whether it
already holds the answer. Google's [Public DNS FAQ](https://developers.google.com/speed/public-dns/faq) says this of its
own service, and advises against judging a resolver by ping or traceroute alone, because the time it takes to resolve a
name counts too. In its example, a resolver 300 ms away that resolves in 1 ms beats one 20 ms away that needs 500 ms.

The choice also affects what happens after the lookup. Many CDNs send you to a server near the resolver that asked, so a
distant resolver can mean a distant server. Recursa times lookups with and without the cache, and times the connection to
the CDN servers each resolver returns.

## Install

Download the app from the [Releases page](https://github.com/flatshift/recursa/releases). It runs on macOS 13 or later and
on Windows. On Linux, Recursa is a command line with a menu, and can open the same interface in your browser.

* **macOS** (`Recursa_<version>_universal.dmg`, Apple silicon and Intel): open the DMG and drag Recursa to Applications.
  The app is Developer ID signed and notarized by Apple, so it opens without a warning.

* **Windows** (`Recursa_<version>_x64-setup.exe`, or `_arm64-setup.exe` for Windows on ARM): run the installer; it
  installs for the current user and needs no administrator rights. The installers are not yet signed with a
  certificate, so Windows warns once. When SmartScreen appears, choose **More info**, then
  **Run anyway**. The ARM installer has not been tested on an ARM computer.

* **Linux** (x86-64 and ARM64): on Debian 12 or later and Ubuntu 22.04 or later, add the apt repository. Later
  updates arrive with `sudo apt upgrade`.

  ```bash
  sudo curl -fsSLo /etc/apt/sources.list.d/recursa.sources https://flatshift.github.io/recursa/recursa.sources
  sudo apt update && sudo apt install recursa
  ```

  On any other distribution, or without root, run this as your own user:

  ```bash
  curl -fsSL https://github.com/Flatshift/recursa/releases/latest/download/install.sh | sh
  ```

  The script checks the download against the release's checksums and puts `recursa` in `~/.local/bin`. To let that copy
  trace routes, run `sudo setcap cap_net_raw+ep ~/.local/bin/recursa`, again after each update. To remove it, delete the
  file.

  Either way, `recursa` opens a menu in the terminal, and `recursa serve` opens the interface in your browser.

To update, install the newer version over the old one; your runs and settings stay. While Recursa is open it asks GitHub
once a day for the number of the latest release and shows a link when yours is older. GitHub sees your public address and
the version you run. Settings, General switches this off.

Or build it yourself (Rust 1.90+, Node 22.12+, Python 3.11+):

```bash
./build.sh            # installs the UI's packages if needed, builds the UI, then the command-line binary
./build.sh app        # also bundles Recursa.app and a DMG (target/release/bundle/)
./target/release/recursa
```

## What it measures

| Area | How |
|---|---|
| **Latency** | Cached, uncached (random names under unsigned wildcard zones, so the resolver must recurse) and TLD (random `.com` NXDOMAIN) lookups over UDP, TCP, DoT and DoH. Every resolver gets one query per round in shuffled order. |
| **Extended test** | A long comparison of two to four resolvers: 5,000 or 10,000 lookups each, paced Fast (75 ms), Standard (300 ms, about 25 minutes for 5,000) or Thorough (600 ms), each name sent to every resolver in random order. The names are bundled: a list of common names plus less common ones sampled from a list built from Wikidata, drawn from your region's countries (by regional internet registry) when your country is known, both screened through a family filter when they are built. Resolvers are ranked on the median, with the gap to the lowest and a range that holds about 19 times in 20, and the result says lowest median, practical tie or too close to call. The run is mostly repeat asks of common names, as in ordinary use; the first ask of each fills the caches and is not ranked. The names asked once are also ranked on their own as cold lookups. Three charts show repeat, cold and all counted lookups over the run; a sleep or a dropped link is shown and left out of the figures. |
| **Timing precision** | UDP receive stamps come from the kernel (`SO_TIMESTAMP_MONOTONIC` on macOS, `SO_TIMESTAMPNS` on Linux, `SIO_TIMESTAMPING` on Windows 10 2004 and later) on dedicated, prioritized measurement threads (user-interactive QoS on macOS, time-critical priority on Windows). Queries are encoded before the send stamp. A loopback self-calibration publishes the instrument's own floor (≈ 45–50 µs on an M4 Max). |
| **Interception** | Two independent signals. A TCP handshake to each resolver gives the true path RTT, and no genuine answer can beat it. The IP TTL of every UDP answer gives the router hops it crossed, and a public resolver 0–1 hops away is a device on your LAN (DNAT rules, or AP features such as UniFi DNS Assistance). Flagged targets are measured but not ranked, and their probes switch to encrypted DNS. A standalone check runs at startup with **Re-check**, or run `recursa check`. |
| **DNS leak test** | Asks four "who asked" names through the operating system and directly through each system resolver, and names the network behind every address that comes back. A network that only the operating-system path shows is a possible leak (a VPN or profile resolver, an IPv6 resolver, a second upstream). Runs once in the background at start, and again on request. |
| **Path** | Each run times a TCP handshake to every resolver and traces the route to it with ICMP probes of rising TTL, naming the network each hop belongs to. The run's Path tab shows both; `recursa trace` traces one resolver from the terminal. |
| **Capabilities** | DNSSEC validation (and AD bit), EDNS(0) and version negotiation, ECS, QNAME minimisation, NSID and anycast site, DNS Cookies, Extended DNS Errors, NXDOMAIN rewriting, rebinding protection (per private IPv4 and IPv6 range), TCP/DoT/DoH/IPv6 reachability. Probes use random labels where the test zone allows, so no cache can answer them, and each check keeps its evidence. |
| **Blocking** | Ad/tracker hosts, and the malware, phishing and adult-content test domains that Cloudflare, Quad9 and Cisco OpenDNS publish for testing their blocking. Results show the block style (0.0.0.0, NXDOMAIN, block page, EDE 15–18), and **Not tested** for a check the run left off. For a closer look, Check live feeds in the Inspector tests one resolver against live URLhaus and ThreatView hosts, and the optional live threat test asks every resolver in a run for the same hosts. |
| **CDN mapping** | Each resolver resolves DNS-steered CDN hostnames (Akamai, CloudFront, Google, Meta; Fastly and Cloudflare as anycast controls). Recursa times TCP handshakes to the edges returned and reports each resolver's penalty against the best edge seen. It labels why: on-net, ECS with your subnet, ECS with a substitute subnet, or resolver location. Edges inside your own ISP are marked. |
| **Routing security** | Origin AS and prefix of the resolver (from Team Cymru), and route-origin filtering on the resolver's path, tested live with Check My DNS by DNS-OARC. |
| **Inspector** | One resolver beside the list or a run, in six views (Overview, Latency, Path, Behaviour, Blocking, Service), with each check in its view. Select resolvers in the Resolvers list to run a check on each in turn, with the results as new columns. **Sample 18 queries** sends 18 ordinary queries to give the spread of its latency, cold versus warm cache, how long answers stay cached, and the fields of one response (rcode, flags, EDNS, DNSSEC, EDE, NSID). A diagnostic, not a load test: the query count is fixed. **Check behaviour**, when you start it, tests large answers and TCP fallback, TTL caps, negative caching, DNSSEC with known-broken test names, how many caches sit behind the address, and what each transport's connection setup costs. **Check live feeds**, opt-in, asks it for live malware hosts (URLhaus, ThreatView) to gauge how well it blocks; a network's IDS/IPS (a UniFi gateway, Azure, a corporate firewall) may flag those lookups. **Live names go over DoT/DoH** except to your own resolver on the local network (a Pi-hole, your router), or when you allow plain DNS. |
| **Link check** | While a run measures, Recursa pings your default gateway every 100 ms and times the replies with the same kernel stamps. If the link stalls (a Wi-Fi scan, a busy channel), the run says its scores are inflated, and on macOS names the likely cause. The scores are not changed. |
| **Reliability** | Live operator status (Cloudflare, Quad9, Cisco Umbrella/OpenDNS) judged for your country, a sourced incident history, and optional background monitoring that tests each resolver's primary and secondary server and builds an uptime record from your network, leaving out failures that several operators share. |
| **Time (NTP)** | How accurate and how fast about 60 public time servers are from your network: offset, an error bound, latency, jitter, stratum and source, and each server's distance from the consensus of all of them (which is also how far your clock is off). Queries go out eight seconds apart, a server is left alone for ten minutes after it is asked, and a Kiss-o'-Death is obeyed and remembered; a Features view sets leap-second handling, anycast, policy, IPv6 and a live NTS key-exchange check side by side. |
| **Peering** (beta) | A map of where your ISP hands traffic off. Recursa traces the way to about thirty sites (nine CDNs, public DNS and an NTP server) with its own echo probes, names each router's network from a local copy of CAIDA's prefix table, and draws the networks in path order with the hand-off between them. With your permission it adds exchange and facility names from PeeringDB, and names address space that no network announces for the holder its regional registry lists (one RDAP query per block, kept a month). Every sentence shows its evidence: seen in the trace, read from a list, or inferred. A table view carries the same findings. Over time, a light background probe of the two routers either side of your ISP's border towards each CDN; when only the far one slows at the same hours each day, the queue is on the link between them. |
| **NTP over time** | Optional background monitoring of up to eight time servers, one light query per server every 15 minutes or more while Recursa runs, kept for weeks: each server's uptime, offset and delay (all servers' offsets on one chart, plus an answered-share strip per server), and how your own clock drifts. |

![An Extended test of four resolvers: cold-lookup medians with the gap to the lowest, and each resolver's response time over the six-minute run](docs/images/extended.png)

Results are labeled by provenance: **●** measured from your network, **○** published by the operator, **–** unknown.

## Command line

```bash
recursa                                   # a menu in the terminal: benchmarks, past runs, network checks
recursa serve                             # open the interface in your browser (default port 7353)
recursa --no-open --port 8080             # serve without opening a browser
recursa run --samples 30                  # benchmark the default set in the terminal
recursa run --resolvers quad9,cloudflare,google --transports udp,dot,doh
recursa run --quick                       # up to 8 queries in flight to different resolvers
recursa run --extended --resolvers quad9,cloudflare,google   # 25-minute comparison of two to four resolvers; --samples 10000 and --pace fast|standard|thorough change its length and pace
recursa run --tests cached,uncached       # some of the latency tests: cached, uncached, tld
recursa run --family both                 # measure over IPv4 and IPv6; --family is v4, v6 or both
recursa run --latency-only                # skip capability probes and CDN mapping
recursa run --checks capabilities,adult   # choose the checks: capabilities, malware, ads, adult, cdn, live
recursa run --format json > result.json   # full result; --format is table, json or csv (one row per query)
recursa run --cached-names example.com,wikipedia.org   # your own names for the Cached test
recursa run --cached-names-file names.txt # or a file of them (one per line)
recursa check                             # is port 53 direct, or answered on your LAN?
recursa leak                              # do lookups leave through the resolvers this computer is set to use?
recursa ntp --samples 4                   # how accurate and fast are the default time servers?
recursa ntp --servers time.cloudflare.com --no-nts   # chosen servers, skipping the NTS check
recursa ntp --all --format csv            # every catalog server; --format is table, json or csv
recursa ntp --plugin                      # one-line monitoring check, exit 0 to 3 (-w, -c set the limits)
recursa calibrate                         # measure the timing floor
recursa list                              # resolver ids
recursa trace cloudflare                  # the route to a resolver (an id or an address)
```

`recursa run` draws a live chart while it measures, then prints the results:

```text
$ recursa run --samples 30 --resolvers quad9,cloudflare,google

Cloudflare Standard answers fastest from this network, 13.0 ms ahead of Google
Public DNS.
Accurate test, 3 resolvers over UDP, 270 queries in 38 s.

  Uncached, 30 answers each   numbers are medians in ms
                          0         50      100 score   cached ● uncached   TLD
  Cloudflare Standard     ···━●················  17.7     14.8       18.1  18.3
  Google Public DNS       ····━━●━━━···········  30.7     19.9       31.1  21.9
  Quad9 Secure            ········━━━━●━━━━━━━·  51.9     40.7       58.1  60.9
  ━ fastest to p95   ● median   ▸ past 100 ms

times in ms          score     cached   uncached        tld   cdn failed
Cloudflare Standard   17.7    14.8/17    18.1/21   18.3/149  best     0%
Google Public DNS     30.7    19.9/40    31.1/47   21.9/786  +4.5   1.1%
Quad9 Secure          51.9    40.7/42    58.1/94   60.9/221 +23.1     0%

checks                    DNSSEC  client subnet  malware  phishing  ads
Cloudflare Standard       yes     selective      no       no        0/6
Google Public DNS         yes     sends /24      no       no        0/6
Quad9 Secure              yes     not sent       blocked  no        0/6

Each test shows the median and the 95th percentile. The score is an average: it
counts very slow answers as four times the test's median, weights cached,
uncached and TLD 50/40/10, and adds a cost for failed queries.
cdn is the extra time per round trip to the CDN edges a resolver picks. It
isn't scored.
```

In the menu, the Benchmark page shows the command that does the same, to copy into a script. Without a terminal, or with
`--port` or `--no-open`, plain `recursa` starts the browser interface.

Exit codes: 0 when the command finished, whatever it found (`check` and `leak` print their verdict), 1 when it couldn't, including a run that failed or was stopped partway, and 2 for bad arguments. `ntp --plugin` has its own, 0 to 3.

`recursa run` shows its progress on stderr, so it stays out of results you redirect to a file. Ctrl-C stops the run and prints the results so far; a second Ctrl-C quits without them, with exit code 130.

JSON and CSV carry a `schema_version`, which goes up when a field is renamed, removed or changes meaning.

### Stability

From version 1.0, scripts can rely on these until the next major version:

* the commands, their flags and their exit codes
* the JSON and CSV that `run` and `ntp` write, for a given `schema_version`

Every new version opens the databases of older ones. Versions after 0.7.4 refuse a database that a newer
version has used.

Anything else can change in any release, including the `/api` routes, the database schema and `data/catalog.json`.

## Build

Requirements: Rust 1.90+ (edition 2024), Node 22.12+ and Python 3.11+. `./build.sh` runs these steps, the last only with `app`:

```bash
cd web && npm ci && cd ..
python3 -I tools/notices.py                                      # third-party notices, embedded in both builds
cd web && npm run build && cd ..
cargo build --release                                            # the CLI
cd crates/desktop && ../../web/node_modules/.bin/tauri build     # the app (Tauri 2); see build.sh for signing and the DMG
```

The UI in `web/dist` is embedded into both at compile time. For UI work, run `recursa --no-open` and `npm run dev` in
`web/`, then open the link Recursa printed with port 5173 in place of 7353. Vite proxies `/api` to port 7353.

To check the desktop bridge without clicking, run a debug build in smoke mode. It boots the real UI, follows a short run
live, checks the timing floor with the window open and a menu command, then exits 0 or 1:

```bash
cargo build -p recursa-desktop --features custom-protocol
RECURSA_SMOKE=1 target/debug/recursa-desktop --db /tmp/smoke.db
```

## Architecture

```
crates/engine/src/   the engine (library), shared by both front ends
  app.rs         AppState and the API: every REST route, for HTTP and IPC alike
  dns.rs         wire-format encoder/decoder (OPT, NSID, ECS, Cookies, EDE)
  clock.rs       one monotonic clock domain shared with kernel stamps
  net.rs         UDP (kernel stamps), TCP, DoT (rustls), DoH (HTTP/2) transports
  bench.rs       run orchestration: setup, warm-up, interleaved phases, path check, probes, CDN, intel
  caps.rs        what each build can do: the UI reads it, and docs/PLATFORMS.md is generated from it
  trace.rs       route trace with ICMP probes of rising TTL (Trippy; IP Helper on Windows), hops named by network, for the path check and `recursa trace`
  probes.rs      capability and blocking probes with evidence
  catalog.rs     resolver catalog: curated, system and custom resolvers in one shape (data/catalog.json)
  names.rs       names for the Cached test: checking, importing and parsing lists
  stats.rs       order statistics (quantiles) over round-trip samples
  resolve.rs     plain DNS questions through the system resolvers, with the engine's own DNS code
  forwarder.rs   spots a dnsmasq forwarder (a Pi-hole, a router's DNS proxy) so it is a baseline, not a pick
  deepdive.rs    Deep Dive: a short read-only look at one resolver (latency spread, cache behaviour, response fields)
  link.rs        link check: pings the gateway during a run and classifies stalls
  regions.rs     where an operator's status report applies, so a report about another region doesn't count here
  cdn.rs         CDN mapping: resolution, edge timing, penalty scoring
  edge.rs        the edge roll call: which site each CDN serves this connection from, by the CDN's own answer
  netmap/        the network map: traces to about thirty sites, routers named by network from CAIDA's prefix table, PeeringDB and RDAP lookups when allowed, and the wording of each claim
  border.rs      background border-link monitoring: the routers either side of your ISP's border towards each CDN, probed for weeks
  endpoints.rs   per-transport endpoints, DoH/DoT bootstrap that bypasses the system resolver
  intercept.rs   standalone port-53 interception check (timing + TTL hops, and what answered)
  leak.rs        DNS leak test: where lookups leave through the operating system, against the system resolvers asked directly
  ntp.rs         NTP client, NTS key-exchange check, consensus (data/ntp.json is the server catalog)
  ntp_monitor.rs background NTP monitoring: uptime, offset and delay history for a few servers
  ntp_report.rs  an NTP run as JSON and CSV with a schema version, and the Nagios-style check
  calibrate.rs   loopback self-calibration
  extended.rs    the Extended test: two to four resolvers asked the same names, thousands of times, with the analysis
  namelist.rs    name lists for the Extended test and the plan that orders a run's lookups
  power.rs       sleep and wake notifications from the OS, to tell a slept computer from a slow one
  intel.rs       Team Cymru lookups, status feeds, threat feeds (cached; never during measurement)
  rov.rs         route-origin filtering on a resolver's path, tested live over the Check My DNS websocket
  cymru.rs       Team Cymru DNS: address to origin AS, prefix and AS name
  attribution.rs the monitor's pure drop attribution: which cycles count, which resolvers share an operator, what a failure is down to
  monitor.rs     background monitoring and history aggregation
  store.rs       SQLite: runs, monitoring, cache, settings, custom resolvers
  lock.rs        cross-process locks: one measurement at a time per machine, one monitor per database
  sysdns.rs      system resolvers, gateway and link (scutil/route on macOS, IP Helper on Windows, resolv.conf/ip on Linux)
crates/cli/src/      the `recursa` binary
  main.rs        CLI commands and server start-up
  server.rs      HTTP transport: embedded UI, API, SSE, export; Host/Origin/token guards
crates/desktop/src/  the desktop app (Tauri 2)
  lib.rs         the app: engine in-process, UI in the system WebView
  mobile.rs      the iOS shell: one window, none of the desktop chrome
  ipc.rs         IPC transport: API calls, live run channels, native save and confirm dialogs
  shell.rs       window, app menu, menu-bar item, launch at login
  chrome.rs      keeps the page clear of the macOS title bar and full-screen menu bar
  smoke.rs       debug-only end-to-end check (RECURSA_SMOKE=1)
data/
  catalog.json   curated resolvers and their published claims
  incidents.json sourced incident history
  ntp.json       curated NTP servers and what their operators publish
docs/            PLATFORMS.md (generated from caps.rs), PENDING.md (fixes we wait on upstream)
tools/           notices.py (third-party notices), icons.mjs (app icons), build-names.py (builds the Extended test's name pool), dmg.sh (the disk image), ios.sh (the iOS build), mac-check.sh (the macOS checks, run before a merge), pending.py (checks docs/PENDING.md); dev helper: gen-monitor.py (synthetic monitoring history)
web/             Svelte 5 + Vite + TypeScript interface; lib/api.ts picks HTTP or IPC at runtime
```

### Local security

The app has no network listener: its window talks to the engine over in-process IPC. In browser mode, the server binds
to loopback only. Any request with a Host header other than `127.0.0.1`, `localhost` or `[::1]` on its
port is refused, which defeats DNS-rebinding. API calls need a session token, and state-changing calls must come from
the app's own Origin. No token is ever in the served page or a launch link, so another user on the same computer can't
read one from the port or from a browser's command line. Recursa opens one launch link and prints another for a second
browser. Each carries a one-time code (`#code=`) that the page trades for its own session. A link opened a second time
ends the session it started, and Recursa prints a new link: if someone else used the code first, their session ends
too. The opened link stops working after two minutes if no page used it.

### Data

A SQLite database lives in the OS application-data directory (`~/Library/Application Support/Recursa/recursa.db` on
macOS, `%LOCALAPPDATA%\net.morisette.recursa\recursa.db` on Windows, `~/.local/share/Recursa/recursa.db` on Linux),
shared by the app and the CLI. Use `--db` to put it somewhere else. On macOS and Linux the folders Recursa
creates for it are private to your user (0700), and the default folder is made private if an older version left it
open. Only one process measures at a time: a run waits briefly for a monitoring cycle in another process and refuses
if another run is in progress, and only one process records monitoring for a given database.

## Limits

* DoQ, DNSCrypt and ODoH are shown from operator documentation only; they aren't measured.
* On Windows the stack stamps a packet where the adapter hands it up, so stamps need an adapter whose driver has
  software timestamping turned on and Windows 10 2004 or later. To turn it on, open the adapter's properties in
  Device Manager, choose the Advanced tab, set **Software Timestamp** to **RxAll** (not every driver offers it)
  and restart Recursa. Answers without a stamp are timed in userspace, loopback answers always are, and the
  Method page says which applied and how to change it. The Windows link check times each echo in userspace, and
  reports only how late its own ticks ran, not loopback echoes or interface counters.
* Tracing a route needs CAP_NET_RAW or root on Linux ([Install](#install) has the command); macOS and Windows run it as the user.
  Without it, the path check times handshakes only.
* On a network with only IPv6, resolvers without an IPv6 address can't be measured: Recursa doesn't look for a NAT64
  gateway to reach them through. Recursa has not been tested on such a network yet.
* Background monitoring runs while Recursa is running; it isn't installed as a system service.

## License

Copyright (C) 2026 Brian Morisette

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later
version.

This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied
warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.

You should have received a copy of the GNU General Public License along with this program (the [LICENSE](LICENSE) file).
If not, see <https://www.gnu.org/licenses/>.

Some files keep their own licenses: the Recursive font in `web/src/fonts/` is under the SIL Open Font License 1.1
([OFL.txt](web/src/fonts/OFL.txt)). The licenses of the libraries built into the app and the CLI are collected in
`web/src/legal/third-party-notices.txt` (regenerate with `python3 -I tools/notices.py`), which ships in both and opens
from Settings › About.

The Extended test's names come from two bundled lists. `data/names-common.txt` is written by hand.
`data/names-pool.txt` is built from Wikidata official-website values (CC0) with `tools/build-names.py`. The tool keeps
a name only if Google Public DNS and Cloudflare's family filter (1.1.1.1 for Families) both resolve it and neither a
common public blocklist nor `data/names-denied.txt` holds it, and reduces names to registrable domains with the Public
Suffix List (MPL-2.0). Names under top-level domains that filters, firewalls and intrusion prevention often block, such
as .ru, .cn, .su and .top, and adult top-level domains such as .xxx and .porn, are left out of every list.

The GPL covers the code. It grants no rights to the Recursa name or the Recursa icon: see
[TRADEMARKS.md](TRADEMARKS.md). Contributions are welcome under the terms in [CONTRIBUTING.md](CONTRIBUTING.md).
