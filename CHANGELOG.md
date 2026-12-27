# Changelog

Notable changes to Recursa, newest first. Versions follow [Semantic Versioning](https://semver.org/).

## 0.8.1 (2026-12-27)

- Linux: one command downloads and installs Recursa's command line on x86-64 and ARM64, and the same command updates it.
- Linux: on Debian 12 or later and Ubuntu 22.04 or later, apt can install and update Recursa's command line.
- `recursa run` shows which test is running and the time left, and its summary starts with the verdict.
- `recursa run` draws a live chart of every resolver's spread, with its score and its cached, uncached and TLD times beside it. The full table still follows at the end.
- `recursa` on its own opens a menu in the terminal: benchmarks, past runs, resolvers, time and network checks. `recursa serve` opens the interface in your browser.
- `recursa run --checks` chooses the checks to make, including the adult-content and live threat tests.
- Windows 11: Acrylic is back in the sidebar, toolbar, status bar, Settings and the tray panel, and stays right after a theme change.
- Windows: the tray and taskbar icons are the dial on a transparent background, and follow the taskbar's light or dark theme.
- Windows: the first click on the tray icon after launch opens the panel.
- Windows: confirmations follow Recursa's theme, and Enter no longer confirms a delete or a clear.
- Windows: when the active adapter has IPv4 turned off, Recursa shows that adapter's name and DNS servers, not another's.
- Builds made on Windows show their build date.
- When a device on your network answers plain DNS, those rows stay out of the ranking during a run and after you stop one early. A stopped run shows the warning too.
- When a device on your network answered for every resolver, the result says so.
- Recursa now detects a device on your network that answers cached names itself and passes other lookups on.
- An Extended run leaves out resolvers whose plain DNS is answered by a device on your network, and names them.
- The estimated run time is closer to how long a run takes.
- The CDN tab no longer says resolvers never answered while the earlier tests are still running.
- The "Benchmark finished" notification also appears when you have left the run's page, or minimised or closed the window.
- `recursa run --samples` refuses a count outside 3 to 500.
- A resolver's page leads with its best-ranked transport and lists notable incidents newest first.
- The Time page says when your clock was measured, and the Resolvers page says when nothing matches the filter.
- Grey text on Liquid Glass and Acrylic is easier to read: darker in the light theme, brighter in the dark one.
- In a narrow window, a run's view tabs are icons instead of a pop-up menu.
- In a narrow window, the picks on a results page fit without a sideways scrollbar, and the status bar no longer cuts off Measurement conditions.
- In a narrow window, a resolver's Path tab no longer scrolls sideways.
- In a short window, the sidebar leaves more room for the list of runs.
- The view tabs hold still while a run moves from one test to the next.
- In the latency list, rows no longer show above the scale as you scroll, and a long resolver name no longer cuts off its transport.
- A confirmation opens over the window that asked for it.
- The arrow keys, Home and End move between tabs.
- Backing out of the file chooser in Edit names no longer undoes your changes to the list.
- Windows: the keyboard keeps working after the file chooser in Edit names closes.
- Escape closes the measurement conditions without also closing the resolver open beside them.
- You can click the page you just left in the sidebar again.

## 0.8.0 (2026-12-25)

- On a network without IPv4, the capability checks and CDN map use each resolver's IPv6 address, where they used to come back empty.
- `recursa run --json` leaves out the database path and your public address, as exports from the app do.
- CSV exports replace addresses in your own IPv6 prefix with their role, as JSON exports do. In both, the ids of resolvers you added no longer show that prefix.
- `recursa run` takes `--format table|json|csv`, like `recursa ntp`. `--json` still works.
- `recursa run` exits 1 when a run fails partway. The README lists the exit codes.
- Exported runs carry a `schema_version`. In CSV it is the first column.
- A database that a newer version of Recursa has used is refused, with a message to update.
- Route filtering shows "Filtered" only when DNS-OARC saw the resolver ask for the test name. A resolver that was down or blocked could show as filtering.
- A run that couldn't be saved says so on its page.
- Recursa checks GitHub once a day for a newer release and links to it. Settings, General switches this off.
- On a network without IPv4, Reliability tests both of a resolver's IPv6 addresses.
- `recursa run` takes `--family v4|v6|both` and `--tests cached,uncached,tld`.
- The README says what stays stable from version 1.0, and why to benchmark.

## 0.7.4 (2026-12-21)

- When no public address was found, often just after a wake, the network is looked at again on its own and before a run.
- A run says when the network changed while it ran.
- Reliability keeps each system resolver's history by address, so resolvers on two networks no longer share one record.
- The first check after a network change no longer counts a silent resolver as down.
- The selected sidebar row is easier to see on glass.

## 0.7.3 (2026-12-09)

- A move to another network is noticed within seconds, on wake and before a run. The ISP, system resolvers, interception and leak checks are read again, where they used to stay as they were at launch.
- An ISP lookup that failed is tried again, through Cloudflare and then Quad9 when the system resolver doesn't answer it.
- A network that hands out an IPv6 address that reaches nothing no longer delays the public address or adds failed IPv6 rows to a run.
- Networks carry the name PeeringDB gives them once its downloads are allowed, and a sync that fails is tried again.
- Port 53: one fast answer on a jittery link no longer reads as partly intercepted, and an IPv6 target is not judged by an IPv4 timing.
- Reliability shows a move as "Network changed", not as an outage. Border pairs and a stored Peering map say which network they were recorded on.
- A run exported as JSON replaces addresses in your own IPv6 prefix with their role.

## 0.7.2 (2026-12-07)

- Plain DNS: a reply the system stamped after the timeout counts as a timeout, not as a slow answer.
- The run list names the same fastest pick as the run itself for runs made before forwarder detection.
- serde_json 1.0.157 fixes two RustSec advisories (RUSTSEC-2026-0649, -0650).
- A run exported as JSON leaves out the database path, which named your home folder, and your public address.
- Method says that looking up your network sends your public address to Team Cymru over plain DNS.
- Capabilities shows whether each resolver's DoT and DoH use a post-quantum key exchange, with the TLS version and group in the resolver panel.

## 0.7.1 (2026-12-06)

- A simpler app icon, drawn the same at every size.
- A DoH or DoT answer re-asked after a dropped connection no longer counts as a fast uncached or TLD answer.
- Plain DNS: a reply that arrives just before the timeout is read instead of counted as lost, and a bad kernel timestamp falls back to the app's own clock.
- The network-blip rule scales with the number of resolvers, so a flaky resolver's own timeouts aren't excused in large runs; warm-up queries are paced like the measured ones.
- Ad blocking, QNAME minimisation, route-origin filtering, DNS Cookies and NSID no longer report a result from too few or ambiguous answers; over DoT or DoH a missing cookie reads "Not seen".
- Extended names a resolver dropped mid-run, says "Ended early" when that leaves too few to compare, and counts a timeout against the resolver that timed out.
- Resolver monitoring no longer counts a failure the confirming round cleared, and Reliability describes uptime as a share of checks.
- Clearer wording on port 53 interception, DNS leaks, the timing floor, cacheable probe names and single-resolver runs.
- The speed score caps each answer at four times its test's median, so a few more slow answers no longer make the score jump.
- Timeouts and failed answers cost what their test is worth in the mix: a TLD timeout counts for less than a cached one.
- A tie is judged by redrawing the run's rounds, pairing the resolvers round by round, and every resolver within the run's variation of the fastest is named.
- A resolver dropped for timeouts, or answering under 98%, is never ranked as a pick; timeouts shared with other resolvers at the same moment no longer drop one.
- Accurate mode keeps every resolver within two rounds of the slowest, so all are measured over the same stretch of time.
- Filter checks count a refusal as blocking only when the resolver still answers example.com, and mark a category untested when its test names stop resolving.
- DNSSEC and rebinding checks report Inconclusive when their test zones are broken upstream; a refused ROV test name reads as not tested.
- EDNS checks no longer read SERVFAIL or FORMERR answers as a result.
- Extended names a winner only when it leads every other resolver, otherwise a tie or too close to call.
- Steadiest picks the reliable resolver whose answer times vary least.
- A saved run keeps the forwarder verdict it was made with.
- Time: a dual-stack server with a dead address keeps its vote, and there is no clock verdict when the servers' answers don't overlap.
- Time monitoring no longer counts sleep or a lost connection against servers, and an NTP run that crashes shows as failed.
- Reliability no longer shows an outage as ongoing after monitoring stopped, and the monitors keep their schedule after the clock is set back.
- Monitoring settings show the saved value after a failed save; removing a resolver says when it fails; a malformed saved draft no longer blocks start-up.
- Windows: start at login works when Recursa is installed in a path with spaces.
- macOS and Windows: the sidebar no longer draws a line through the glass title and status bars.
- Keyboard: tooltips show on focus, menus return focus when they close, and arrow keys, Home and End move through the run list. Tooltips also show on tap.
- Reliability: a live outage's length matches the chart, and the outages table and live group headings fit on a phone.
- Animations follow a change to the system's reduce-motion setting without a restart.
- A gateway or Pi-hole added by hand no longer wins runs saved before forwarders were detected.
- DoH and DoT to an IPv6 address work; a late ICMP error no longer fails the next query; a question-less NOERROR reply is no longer taken as an answer.
- Time: a malformed reply is reported as a bad reply, not a timeout; NTS key exchange accepts warnings and long cookie lists.
- Multicast and 0.0.0.0/8 addresses count as private, so they are never looked up with Team Cymru.
- The live run stream backs off when it keeps dropping.

## 0.7.0 (2026-12-06)

- DoT and DoH offer post-quantum key exchange (X25519MLKEM768). Handshakes can read slightly slower than in earlier runs; query latency is unchanged.
- Windows: installing a new version over an older one no longer asks to uninstall it first.
- macOS: the picked toolbar tab no longer shows its label twice when the tabs are squeezed.
- Peering and Time: the tabs stay in place when Over time hides the page's Map or Start button.
- In a tight window the page title gives way before the toolbar tabs, so their labels are no longer cut off.
- A finished run's sidebar row no longer shows its old and new text overlapping for a moment as the results slide in.
- Benchmark setup no longer suggests DoT or DoH when they are already picked, and on a network that intercepts port 53 it says they are unaffected.

## 0.6.8 (2026-12-05)

- Windows 11: the main window and Settings open straight onto Acrylic, without a flash of the accent-coloured title bar.
- Windows: Ctrl+F opens the find bar on pages that have no filter.
- Windows: About shows the build time in UTC.
- Windows: the toolbar still drags the window after a quick click on it.
- Windows: a window that comes back maximized restores onto the screen, not above it.
- Windows: the title bar no longer repeats the name and icon shown in the sidebar; the taskbar still shows them.
- Benchmark's port 53 interception warning is one line, with the details in its (i).
- macOS: the Dock icon follows the system's light or dark appearance, not the theme picked in Settings.
- macOS: the sidebar shows the Recursa mark and name beside the window buttons.
- iPhone: when Recursa can't reach its engine, the page says to close it from the app switcher.
- In a narrow browser window, Benchmark puts the test plan under the resolver list.
- `recursa trace` labels its columns and names each network without its registry handle.
- Tauri 2.13, which drops three unmaintained or unsound crates from the build.

## 0.6.7 (2026-12-05)

- Windows 11: Acrylic now shows behind the main window, Settings and the monitoring panel. In 0.6.6 the page stayed opaque over it.
- Windows 11: the windows are Acrylic to their edges. The title bar and border no longer take the accent colour, even when Windows is set to show it on title bars and borders.
- Windows: a double click on the tray icon opens the window.
- The selection stays on the picked tab when the Inspector's views are scrolled sideways.
- Pressing ⌘F (Ctrl+F) once no longer moves the focus to the filter each time Benchmark or Resolvers opens.
- In a browser, tooltips no longer name shortcuts that only the app has.
- Windows: when Recursa can't reach its engine, the page says to quit from the tray icon, not from the menu bar it no longer has.

## 0.6.6 (2026-12-04)

- Windows 11 22H2 and later: the main window, Settings and the monitoring panel sit on Acrylic, with the same translucent sidebar, toolbar and status bar as on macOS.
- Windows: a click on the tray icon opens a monitoring panel (resolvers, time, border link); a right click still opens the menu.
- Windows: the menu bar is gone. Its keyboard shortcuts still work, and its commands are in the sidebar, the toolbar, Settings and the tray menu.

## 0.6.5 (2026-12-03)

- macOS 26 and later: the monitoring panel, the sidebar, the toolbar, the status bar and Settings are Liquid Glass, and follow the system's transparency and tint settings. Menus, tooltips and popovers are frosted.
- The selection slides between choices in every segmented control and between places in the sidebar.
- Peering map: link labels no longer sit on each other, on a box, or run off the top.
- macOS: the menu-bar icon opens a monitoring panel (resolvers, time, border link) in place of the menu.
- When the resolver you already use is the fastest, the verdict, the picks and the CLI table say so and that nothing needs changing. An ISP resolver one hop away is no longer left out as answered locally when port 53 is direct.
- When a forwarder's fresh lookups beat every pick, the verdict says its upstream is already faster than any resolver tested; the picks remain the alternatives.
- A forwarder added by hand (your router's address, say) is a baseline like the system one, never the pick.
- A default gateway that resolves names itself is a candidate, not a forwarder: one lookup through it shows where its queries leave from.
- Reliability: hours the computer mostly slept through are marked as asleep even when a brief wake checked one resolver. A brief gap is a small marker at the top of the chart.
- A run asked for over IPv6 on a network without it uses IPv4 and says so.
- Fixed: filter tests counted a SERVFAIL answer as "not filtered".
- Fixed: a provider-wide incident could be shown as regional.
- Fixed: a time server could be skipped for a week after a harmless kiss code.
- Fixed: `recursa run` could hang when the run ended at once.

## 0.6.3 (2026-11-29)

- The DNS leak test runs in the background when Recursa starts. The status bar shows the result, each run records it, and Measurement conditions lists the addresses it saw.
- Status bar: a labelled Measurement conditions control opens the conditions, which are larger and easier to scan.

## 0.6.2 (2026-11-29)

- Settings, Monitoring: a Resolvers · Time · Peering switch sets each background monitor: on or off, how often it checks, how long it keeps history, and the time servers to watch.
- Sidebar: the monitor cards sit under a Monitoring heading, the first is named Resolver, and each shows its page's icon.
- DNS leak test: Measurement conditions and `recursa leak` compare where this computer's lookups leave the network with where its system resolvers send them.
- Rebinding protection is checked for each private IPv4 and IPv6 range, and a resolver that filters only some is shown as partial.
- Extended test: the bundled name lists drop names that no longer resolve or that common blocklists and filtering resolvers block.
- Extended test: a resolver that starts refusing lookups mid-run is asked no more and noted. It is left out of the result, or the run ends there when only two were compared.
- Latency table: Jitter is the spread of uncached lookups within each zone, averaged over the zones.
- The CLI results table shows the speed score it ranks by.
- A benchmark asks 60 queries per test by default, up from 30, and the choices offer 60 in place of 50.

## 0.6.1 (2026-11-26)

- Extended test: choose 5,000 or 10,000 lookups and a Fast, Standard or Thorough pace (`--samples`, `--pace`).
- Extended test: a third chart shows all counted lookups together.
- Extended charts explain their shading, and "Medians together" shades every resolver's variation at once, blended, or only the line nearest the pointer (Variation: All · Nearest).
- Extended test: charts and keys open smoothly as the run goes, and the filled cache pours into the repeat chart's warm-up when it starts, where its dots drift onto the lines while the run sends.
- Extended test: the repeat chart now draws the first asks that fill the caches, in its Cache filling span.
- Start and Run again show the turning mark at once, while the engine gets the run going.
- Time, Over time: the clock chart has labelled axes, a new chart compares every server's offset, and each server gets a daily answered strip.
- The sidebar shows the Time monitor beside Monitoring and Peering, and opens Time, Over time.
- `recursa serve` takes `--port` and `--no-open`, and stops cleanly on SIGTERM.
- Peering: a table download that was cut short, or a PeeringDB sync that stopped halfway, no longer counts as complete.
- Status feeds and network names that could not be fetched are tried again instead of kept as empty.
- Fixed the Resolvers page showing a deleted run as the last one, and the capability note saying the resolvers differ while a run is still going.

## 0.6.0 (2026-11-25)

- Added the Extended test, sized to [Google Public DNS's benchmarking advice](https://developers.google.com/speed/public-dns/faq): 5,000 lookups per resolver, so packet loss and retransmits average out and each resolver's cache is thoroughly exercised. It compares two to four resolvers over about 25 minutes and gives a verdict, with charts of repeat and cold lookups over the run (`recursa run --extended`).
- Extended charts mark stretches where every resolver slowed together and name the likely cause: Wi-Fi or local network, this computer, or the internet link.
- Reliability charts now show each resolver's median and spread over time.
- Background monitoring checks one resolver at a time, spread through the interval, instead of all at once; all are checked together only when one stops answering.
- Removed AdGuard DNS from the resolver list and the status feeds.
- Fixed the router check on macOS, which timed the computer's reply to itself instead of the router's and so never showed a slow or lost echo.
- A run now records the network link it starts on, not the one seen at the last interception check.

## 0.5.9 (2026-11-21)

- Removed route-origin (ROA) lookups. They added little to a resolver comparison and depended on tables downloaded from third-party validators. The live route-filtering test is unchanged.
- Removed CleanBrowsing from the resolver list to respect its terms of service.
- Reduced requests to outside services: the Peering map no longer contacts Meta's site, and threat feeds refresh weekly instead of hourly.
- The Method page now names every host the Peering map contacts to find serving sites.
- Fixed the monitored-resolver count, which included resolvers no longer in the list.

## 0.5.8 (2026-11-21)

- Route origins are now checked by default against the tables of two public validators (rpki-client console and RIPE NCC).
- The built-in route-origin validator is removed and its data deleted.
- Reliability: a failure seen across several operators at once is no longer counted against any resolver, and time the computer was asleep is marked instead of left blank.
- Peering: a finished or reopened map is fitted to the window.

## 0.5.7 (2026-11-12)

- Windows: route traces, the Peering map and the border-link monitor work without Administrator.
- Windows: opening Recursa a second time, or Settings from the page, no longer freezes the app.
- Windows: the database moves out of the install folder, so uninstalling can remove it.
- Peering: a map on which no router answered reports an error instead of saving an empty map.
- Windows: the build time reads UTC, and the View menu says Peering.

## 0.5.6 (2026-11-10)

- Layout and style clean-ups in the Time summary and transport labels, and the iOS build carries the release version.

## 0.5.5 (2026-11-10)

- The sidebar icons and transport labels are neutral, and spacing, corners and type are more consistent across the app.

## 0.5.4 (2026-11-04)

- Peering: the map is more compact, with each box's round trip inside it.
- Peering: a network reached through two exchanges is drawn as two boxes, one under each exchange.
- Settings sits in the sidebar under Method and opens only its own window.
- Peering: the map no longer flickers after Fit when it is wider than the window.
- Peering: a network reached at an exchange port held by one of its sibling networks is read as its own port, and a network's name appears once per finding.
- Settings › Data: Clear Cache removes cached lookups and downloaded reference data; Clear All Data returns Recursa to a fresh install.
- Peering: the map no longer makes the page shake at some window sizes.
- Peering: runs start faster and use less memory; after an update, the prefix tables are fetched at startup instead of by the next map.
- Peering: the toolbar and the map say when a run is fetching the prefix tables, and the IPv4 and IPv6 tables are refreshed each on its own.
- Settings › Monitoring: the monitored resolvers can be chosen there as well as in Reliability.
- Release builds are smaller.
- Quitting, and the CLI's one-shot commands, fold the database journal back into the file instead of leaving it beside it.

## 0.5.3 (2026-11-02)

- Windows answers now carry the IP hop count, so the hops and interception signals work there.
- Windows waits for each answer without reusing a timed-out socket and discards late answers to earlier queries.
- Windows adapter detection falls back to the IPv6 route when there is no IPv4 one.
- Release builds pin the disk-image tool and check every version file against the tag.

## 0.5.2 (2026-11-02)

- Network map opens at a readable size and scrolls sideways when it is wider than the pane; Fit shows all of it.
- Local route-origin validation updated, fixing two quick-xml denial-of-service advisories.

## 0.5.1 (2026-11-01)

- Network intel shows its checks live, resolver by resolver, and names CDN edges alongside them instead of after.
- Network map: grows to fit the pane. The setup dial now opens it and the Time test.
- Interface: tabular figures throughout, and long headlines step down a size.
- Path and probe boards: a resolver that never answered reads silent, and progress no longer waits for it.
- Method: corrected the router privacy note. Router names and registry records each send a router's address when turned on.
- Network map: the intro says it traces about 30 sites, not twenty.
- Network map: Fastly's "Served from" now matches its round trip instead of naming a far site.
- Network intel: "Check My DNS unreachable" says why.
- Network intel: the CDN edge count starts at zero instead of done, the network count leaves out resolvers with no
  known exit, and screen readers reach each tile's detail. Progress mentions CDN edges only when that test is on.
- Settings: in a narrow window the section list loses its side border and is announced as horizontal.

## 0.5.0 (2026-10-29)

- Network map: US routers are placed by city and state, so Ashburn, VA is not read as Washington.
- Network map: a network no longer lands on another's row, and the labels of two links into one network sit on
  opposite sides.
- Network map: links are coloured by peering or transit, and a CDN reached both at an exchange and past it sits in one
  labelled cloud. Your home is drawn as a house.
- Network map: Apple, Microsoft and Netflix join the destinations.
- Network map: destinations are traced over IPv6 as well; a different IPv6 route is drawn and highlighted.
- **Peering page (beta).** A map of where your ISP hands traffic off: Recursa traces the way to about twenty sites,
  names each router's network from a prefix table it fetches from CAIDA, and draws the path with the hand-off between
  networks, an exchange name from PeeringDB if you allow it, and the evidence under every sentence. Routers that don't
  answer between two networks are counted on the line between them, not drawn as a network of their own, and a
  destination that never answers is still drawn at the end of its path, marked not reached. A table view shows the
  same findings. Router names are looked up only if you turn that on, and so are the registry records of address
  space that no network announces: with that on, an unknown network past your ISP is named for the holder the
  regional registry lists, cited as registry evidence with a low grade. An "Over time" view probes the two routers
  either side of your ISP's border towards each CDN in the background and says, after a day, whether the evening
  slowdown sits on the link between them or before it.
- **Route-origin filtering is tested live.** Each resolver is asked for a name served only from an RPKI-invalid route, over IPv4 and IPv6, through Check My DNS by DNS-OARC. This replaces the RoVista operator score, which did not cover every resolver.
- **Network map links name the relationship.** Links now say transit, peering or customer, from CAIDA's AS
  relationships, where it lists the pair.
- **Live threat test uses malware feeds only.** The OpenPhish feed is no longer downloaded; live hosts come from
  URLhaus and ThreatView.
- **Default sets trimmed.** pool.ntp.org and its vendor zones are no longer time-server defaults, and CleanBrowsing
  is no longer a default resolver. Mullvad is removed, since its public DNS ends on November 2, 2026.

## 0.4.3 (2026-10-26)

- **Installer layout.** The macOS disk image opens with Recursa on the left, Applications on the right and an arrow
  between them.
- **CDN notes collapsed.** The notes under the CDN results are one line that expands on click.

## 0.4.2 (2026-10-26)

- **Signed macOS app.** Recursa.app and the DMG are Developer ID signed and notarized, so macOS opens them without
  the right-click workaround.

## 0.4.1 (2026-10-25)

- **Inspector views.** A resolver's Inspector holds its six views as tabs, with each check in its own view; the
  separate resolver page is gone.
- **Batch checks.** Select resolvers in the Resolvers list to run a check on each in turn, with the results as new
  columns.
- **Hardening.** Run CSV exports defuse cells that start like a spreadsheet formula, and the launch link Recursa
  opens no longer appears on the opener's command line.
- **Leaner runs.** A run checks its helper resolvers once rather than once per test, and the CLI states the current
  score weights.
- **Path check.** A run that tests several transports now shows the path check while it runs.
- **Live threat test.** An optional last phase looks up the same live malware and phishing hosts through every selected
  resolver; Best protection ranks on it, or shows the protections each resolver holds.
- **Live threat feeds.** Malware hosts come from URLhaus, through the malware-filter mirror, and ThreatView, so Check
  live feeds downloads them again.

## 0.4.0 (2026-10-25)

- **Blocking tests.** Malware and phishing now show whether blocking was confirmed on the services' own test names;
  Check live feeds shows how much a resolver blocks. AdGuard and DNS4EU block pages are recognised.
- **Path tab.** A run keeps the path check as its own tab, with the traced route and handshake time to each resolver.
- **Probe board.** Resolvers are listed fastest cached lookup first, with a status tile per capability check, coloured
  by group, and pass counts per check.
- **Live CDN mapping.** The CDN tab shows each provider's edges as the run maps them.
- **Pick sheet.** The Overview picks are one row per goal: resolver, deciding figure, a short note and the graph the
  goal was decided on, with the full sentence on hover. Best from here closes the sheet as the total with the terms it
  adds up; a finished run's Overview no longer repeats the ranking, and a tall, wide window adds a query timeline.
- **Time.** A run of only your own servers shows its real two-second pace.

## 0.3.13 (2026-10-24)

- **Pick cards.** The Overview picks are compact cards: goal, resolver, deciding figure and a short note, with the
  full sentence on hover.
- **Cache and fresh-lookup picks.** Two more picks name the fastest resolver on cached answers and on fresh lookups; the
  speed score is the average of the two.
- **Failed answers cost.** Error replies and network failures count against the speed score like timeouts. A failure
  that hits three or more resolvers at once is excused as a network blip.
- **Speed score.** One slow answer no longer moves a resolver's score, and TLD lookups weigh less.
- **TLD test.** Queries are paced so the test no longer trips rate limits. A resolver that still refuses has that test
  marked limited and left out of its score.
- **Run status.** The check under way shows in the status bar, clear of the latency sheet.
- **Resolver details.** The panel uses the full width beside the shortlist, and CDN table values no longer wrap.
- **Sidebar.** Navigation, runs and monitoring read as three distinct sections.

## 0.3.12 (2026-10-24)

Security fixes from an audit, and dependency updates.

- **Browser UI token.** The CLI no longer puts its session token in the page it serves, where another user on the same
  computer could read it from the port, and no launch link carries a token. The link Recursa opens, and the one it
  prints for another browser, each carry a one-time code (`#code=`) that the page trades for its own session. A link
  opened twice ends the session it started, its live streams included, and Recursa prints a new one. The opened link
  expires after two minutes if no page used it. Exports send the token in a header, so it stays out of the download
  list.
- **TCP and DoT deadlines.** A server that sent a reply one byte at a time could hold a query, and so a whole run, for
  hours. Each exchange and TLS handshake now has a deadline.
- **NTS.** A forged or unverifiable reply, a Kiss-o'-Death or an unsynchronized one included, no longer ends an
  authenticated check; it is discarded, as RFC 8915 asks. Only an NTS NAK may come unauthenticated. A public NTS-KE
  server can't name a loopback, LAN or multicast address as its time server, and when it names no server, or itself,
  the queries go to the address the key exchange used. DNS query IDs, NTS identifiers and DNS cookies come from the
  system's secure random source.
- **Smaller fixes.** Feed downloads stop at 16 MB while they are read. Incident links from status pages must be https.
  The data directory is private (0700) on macOS and Linux and is never in the shared temp directory. The desktop app
  opens other `localhost` pages in the browser, not in its window, and its Settings window's outside links open in the
  browser again. Recursa doesn't query local, multicast or broadcast addresses a resolver under test gives it (Deep
  Dive, CDN mapping, cached-test TTLs). A backward clock step can't wrap a round trip. `npm run dev` works again.
- **Dependencies.** rustls 0.23.46, rustls-webpki 0.103.16 and webpki-roots 1.0.11 fix eight RustSec advisories. Tauri
  2.12.5, tokio 1.54.1, Vite 8, TypeScript 6 and Vitest 5. CI builds on Node 26 with its actions pinned by commit.
  quick-xml 0.39 (RUSTSEC-2026-0194, -0195), used by Routinator's RRDP client, waits for a new `rpki` release.
- **Pending fixes.** `docs/PENDING.md` lists what waits on upstream. CI runs `cargo audit`, which fails on any new
  advisory, and `tools/pending.py`, which reports each pending item in the run summary and warns once its fix is out.

## 0.3.10 (2026-10-22)

Refinements to the resolver detail introduced in 0.3.9.

- Selecting a resolver now shows a compact shortlist (name, score bar) beside the detail pane instead of a floating
  overlay with a resize grip. ↑↓ still walk the list; Esc or the list header restores the full view. Phones keep the
  sheet.
- **Where the time goes** uses a linear axis in milliseconds beyond the wire; the wire's own value moves to the legend.
- **Where it answers from** keeps the round trip, time strip and path together, with egress, service network, RPKI and
  CDN mapping under an "Addresses and routing" heading.

## 0.3.9 (2026-10-22)

- **Resolver page and Inspector redesign.** The Inspector and the new `/resolver/:id` page share one layout: a verdict
  line, then sections for where it answers from, latency, behaviour, blocking, reliability, usage limits and policy.
  Sections with a problem come first and open; the rest fold to a one-line summary.
- **Checks where their evidence is.** Trace path, Sample 18 queries, Check behaviour and Check live feeds are buttons on
  their sections, with a status line while they run and their result kept for the session. **Run all checks** runs the
  first three in turn. One check runs at a time; the others say why they wait. The Deep Dive page is gone;
  `/deep-dive/:id` opens the resolver page.
- **Keyboard.** ↑↓ move the selection through the resolvers on screen, ⌘↵ opens the selected resolver's page.

## 0.3.8 (2026-10-21)

- **Trace route.** A button in the Inspector traces the path to the resolver over ICMP and draws every hop, its
  network, and each round's round trip. Also `recursa trace <resolver|ip>`. Windows needs Administrator. By Trippy
  (trippy.rs).
- **Where the time goes.** The ladder marks each resolver's wire floor (best TCP handshake), and the Inspector splits
  cached and uncached medians into wire, resolver and recursion. The floor is now the best of five handshakes.

## 0.3.7 (2026-10-18)

- The About screens show the same tagline on every platform: "Find the fastest, best-placed DNS resolver for your
  network." Windows showed older text, macOS none, and the iPhone app now shows it in Settings › About.

## 0.3.6 (2026-10-17)

- **Blocking checks in a run use published test domains**: `malware.testcategory.com` and `isitblocked.org` for
  malware, `phishing.testcategory.com` and `internetbadguys.com` for phishing, `nudity.testcategory.com` and
  `exampleadultsite.com` for adult content. They are what Cloudflare, Quad9 and Cisco OpenDNS publish for testing their
  own blocking, and replace live malware and phishing hosts and well-known adult sites. Malware, phishing and ad
  checks are on by default; the adult-content check stays off until you turn it on, since the network can see its
  lookups.
- **Deep Dive: blocking against live threat feeds.** An opt-in check asks one resolver for up to 20 live URLhaus
  malware and 20 OpenPhish phishing hosts that still resolve elsewhere, and shows the share it blocked, each host as
  blocked or resolved, and the malware hosts grouped by how long URLhaus has listed them. Resolvers checked within 30
  minutes of each other get the same hosts and line up in a table, so their blocking compares directly. A warning beside it
  says that security tools on the network may flag the lookups or block the device. The names go over DoT or DoH, or
  over plain DNS to your own resolver on the local network or when you allow it.
- **Deep Dive: deeper checks.** About 90 queries for test names, started by hand, check what a run doesn't: whether
  a large signed answer is truncated cleanly when it's larger than a 512- or 1232-byte buffer and comes whole over
  TCP; whether the resolver caps long and short TTLs, compared with what the zone's own servers publish; how long it
  keeps a nonexistent name; how it handles DNSSEC across algorithms 8, 13, 15 and 16 and with expired signatures or a
  mismatched DS, with the EDE codes it returns; how many separate caches answer behind the address; and what TCP, DoT
  and DoH connection setup costs against UDP.
- Results show **Not tested** for a blocking check the run left off, and the Capabilities verdict no longer says no
  resolver blocks malware when malware blocking wasn't tested.

## 0.3.5 (2026-10-17)

- **Kernel receive stamps on Windows**: UDP answers are stamped by the network stack as they arrive
  (`SIO_TIMESTAMPING`, Windows 10 2004 and later) instead of when the measurement thread wakes up, and the engine's
  clock is the performance counter those stamps use. Windows stamps a packet where the adapter hands it up, so
  this needs the adapter's software timestamping turned on; loopback answers, older Windows and adapters without
  it keep the userspace stamps. Recursa asks the adapter whether it stamps, and the calibration and the Method
  page say which applied and how to turn stamps on.

## 0.3.4 (2026-10-17)

- **EDNS Client Subnet** is checked against four authorities (Akamai, Fastly, Google, PowerDNS) instead of two, so a
  resolver that sends your subnet only to some CDNs shows **Selective** rather than passing as "Sends /24" or
  "Not sent". The check's evidence, the Inspector's CDN mapping line and the CDN matrix chip list what each
  authority saw.
- **Run actions where the runs are**: each run in the sidebar shows a bookmark (save) and a "…" menu on hover
  (Open, Export, Save, Delete); the Runs heading has a "…" menu with **Clear All Runs…** and a link to the
  history settings. The Results toolbar carries the same bookmark and menu, replacing the export pop-down, the
  trash button and the Inspector's Save button. Delete or Backspace on a focused run deletes it.
- **Settings window**: a resizable window with sections down the left (General, Benchmark, Monitoring, Run
  history, Route origins, About) instead of one long scroll, always opening at its designed size. About shows the
  mark. The desktop File menu gains **Save Run** (⌘S / Ctrl+S), **Delete Run…** (⌘⌫ on a Mac) and
  **Clear All Runs…**.
- **Measurement conditions** opens above the chevron that opens it, at the right end of the status bar.
- **Check progress**: the progress rail sweeps only until a check reports, then fills with what it reports; the
  line naming the check no longer animates on its own.

## 0.3.0 (2026-10-17)

- **Check progress**: after the latency rounds, a progress line names the check under way (path check, capability
  probes, CDN mapping, network intel) with a sweeping segment on the progress rail. The segment holds still when
  reduced motion is on.
- **Run housekeeping**: **Save Run** in a run's sidebar menu, or the Save button in the Inspector, keeps a run
  for good; **Clear All Runs…** deletes every unsaved run after confirming how many go. Settings gains a **Run
  history** section that deletes old unsaved runs automatically, keeping the last 50 and the last 90 days by
  default, each rule switchable off. Cleanup runs when Recursa starts and after each run, never during one. A
  database with runs from an earlier version starts with both rules off.

## 0.2.1 (2026-10-17)

- **Accurate mode** keeps one query in flight per resolver with sends 4 ms apart, so a run with many resolvers
  finishes in a fraction of the time and a slow resolver no longer delays the others.
- **Per lookup** column and **Best from here** pick: one number per resolver that combines speed, a traffic-mix
  setting (Home, Office, Lab), the measured cache-hit rate and the CDN edge penalty. The speed score and the other
  picks are unchanged.
- **CDN mapping** asks each CDN for several hostnames, scores penalties first against a measured noise floor, and
  shows tiers and coverage. Runs recorded by earlier builds show the CDN tab's no-data state.
- **Time tab** setup is one sheet (presets, query count, NTS toggle, grouped server list) and the run is drawn as it
  goes, one lane per server.
- **Tooltips** sit under short elements, drop on a scroll and come back for whatever is under the pointer once it
  settles.
- **Windows**: the engine finds the system resolvers, gateway and link through the IP Helper API instead of parsing
  `ipconfig`, measurement threads run at time-critical priority, a start-up failure shows a dialog, and the Windows
  build runs the full test and lint suite. Receive stamps are taken in userspace there (the Method page says so).
  The link check pings the gateway through `IcmpSendEcho2`, timed in userspace; it reports stalls and loss but
  not the loopback echo or interface counters the macOS check reads.
- Cleanup: unused result fields, two API routes (`GET /api/resolvers`, `POST /api/env/refresh`) and `ntp --json` are
  gone (`ntp --format` stays); `--port` and `--no-open` go before the subcommand; the desktop app takes `--db=path`;
  Copy works on Windows. The Windows tray shows the app icon, a left click on it opens the window, the menus hold
  only the items Windows has, and F11 toggles full screen.

## 0.1.0-rc1

The first public version.

- **Recursa.app** for macOS and the **`recursa`** command line, built from one engine and one interface. The command
  line runs benchmarks in the terminal or serves the same interface to your browser on 127.0.0.1.
- **Latency** of cached, uncached and TLD lookups over UDP, TCP, DoT and DoH, with kernel receive timestamps on macOS
  and Linux and a published self-calibration floor.
- **The latency ladder** draws each lane's distribution as a density ridge under its samples, with a crosshair that
  reads any point on the axis. During a run every target holds its row from the start: warm-up answers show as rings,
  new samples stream in and land at their value, rows slide into rank as their first answers arrive, and the axis holds
  steady when measuring begins.
- **Capabilities**: DNSSEC validation, EDNS(0), ECS, QNAME minimisation, NSID, DNS Cookies, Extended DNS Errors,
  NXDOMAIN rewriting, rebinding protection, and TCP/DoT/DoH/IPv6 reachability, each with its evidence. The
  Capabilities view leads with one sentence on which resolver protects best and which is most private, names the gaps,
  and counts who answers over encrypted DNS and who passes your subnet on. Below it, one sheet with a row per capability
  and a column per resolver: a row where every resolver agrees collapses to one line, blocking shows how many test
  hosts each one blocked, and a run without probes says so instead of showing an empty grid.
- **Blocking** checks with live malware and phishing hosts, sent only over encrypted DNS, or over plain DNS to your own
  resolver on the local network (a Pi-hole, your router) so you can check that its blocking works. Your own resolver
  keeps Best protection and Most private when it qualifies, and Most private puts resolvers that block trackers first.
- **CDN mapping**: each resolver's CDN answers are timed and compared with the answer each CDN gives this computer
  directly, and the table shows each network's mark above its name. Nearest CDN edges is a pick of its own, beside fastest answers.
- **Interception** detection for port 53, **RPKI** and route-origin validation, live operator status and an incident
  history. Status is judged for where you are: a report about another region (Quad9's "Service degradation in Asia",
  say) leaves a resolver operational in your country, with the report in one line beside it; a report that names no
  place counts for everyone.
- **Deep Dive**: a short, read-only look at one resolver, from the Inspector or its menu: the spread of its latency,
  cold versus warm cache, how long answers stay cached, and each response's fields (rcode, flags, EDNS, DNSSEC, EDE, NSID).
- **Link check**: while a run measures, Recursa pings your gateway and records how its replies behaved. A run on a stalling
  link (Wi-Fi scans, a busy channel) says so, and the status bar shows the link's typical time and 95th percentile.
  On macOS the warning also names the likely cause: a busy Mac, other traffic, AirDrop, a driver fault or the Wi-Fi link.
- **Background monitoring** with an hourly history and an outage record. Each cycle tests both servers of a resolver
  (primary and secondary) and weighs them together into one line. The Reliability page leads with one sentence on what
  the record shows (who stopped answering, how often, and the hours Recursa wasn't running), then draws each resolver's
  answer times as a distribution over time, not an average: a cache's fast answers and the slower lookups show as two
  bands, with the median, the share left unanswered, outages and operator-reported incidents marked on the same axis.
  Outages are listed with an honest bound on how long each lasted.
- There is no overall ranking: each goal (fastest answers, nearest CDN edges, best protection, most private, steadiest) has its own pick. The
  speed score weighs consistency and cached answers more: cached 40%, uncached 35%, TLD 25%, and each test counts its
  median pulled halfway toward its 95th percentile with a quarter of its standard deviation added. A CDN edge farther
  away is described in round trips per new connection, three at least, rather than folded into the speed score. A dnsmasq forwarder on your network (a Pi-hole,
  or your router's DNS proxy, found by what it says it is or as the default gateway) is shown as a baseline and never
  named the best pick; your ISP's resolvers and any other resolver still compete. The Method page explains dnsmasq. A resolver with no reliability record gets a note
  under the verdict, and the transport badges (UDP, TCP, DoT, DoH) on the Latency view are filled in distinct colors.
- The names the Cached test asks are listed in the Test plan, where you can add and remove them, load a file of your own
  (one name per line; hosts files and URLs work) and keep named lists. `recursa run` takes `--cached-names` and
  `--cached-names-file`. A name that doesn't resolve is left out of the run, and the run says so.
- Each answer's TTL is recorded and used to check the tests. An Uncached answer that comes back below the zone's full TTL
  came from a cache: it is left out and the run says so. The Cached test shows how often each resolver really answered from
  cache, judged against the TTL the zone's own name servers give, and warns when custom names often miss.
- The Uncached test spreads its names over four zones on different DNS hosts (NS1, Vercel, Google Cloud DNS and Route 53).
  At the start of each run it checks that every zone is still unsigned and answers any name, and drops one that isn't.
- The TLD test asks under `.com`, `.org` and `.uk` in turn (three registry operators). At the start of each run it checks that
  each TLD still proves names don't exist with opt-out NSEC3, which no resolver may reuse for another name, and drops one
  that doesn't.
- An answer of 0.0.0.0, 127.0.0.1, `::` or `::1`, or a blocking Extended DNS Error, counts as blocked, not as a fast answer.
  So does a TLD-test NXDOMAIN without the TLD's own SOA record. When a resolver blocks some of the Cached test's names
  (a Pi-hole with your own list, say), the run names them and says whether that kept the resolver out of the ranking.
- Timeouts count in the ranking: each adds 1 s spread over every query sent, so a resolver that drops 1% of queries carries
  10 ms more. When two resolvers are too close for the run's own variation to separate, the verdict calls it a tie, and the
  sidebar names both ("A or B"). The
  Method page explains both, and how the Cached and Uncached tests behave on resolvers that run many caches.
- **Time**: an NTP test page. It asks about 60 public time servers (Google, Cloudflare, Meta, Apple, Microsoft, Amazon, NIST, USNO, PTB,
  Netnod, NPL, NICT and other national labs, and the pool's regional zones) for the time, eight seconds apart, and reports each one's offset, its error bound,
  latency, jitter, stratum and source, and how far it sits from the consensus of all of them, which is also how far your own clock is off. It is gentle with servers:
  at most 8 packets to an address, 8 seconds apart and staggered, no second look at a name within 10 minutes, no more queries to an address that answers
  none of three, and a Kiss-o'-Death is obeyed and remembered (an hour for RATE, a week for DENY or RSTR). A Features view sets
  leap-second handling, anycast, policy, IPv6 and a live NTS key-exchange check side by side. `recursa ntp` does the same in a terminal.
  NTS is checked with a full authenticated exchange. You can add servers of your own (they are measured and judged but never vote), export CSV or
  JSON with a `schema_version`, and use `recursa ntp --plugin` as a Nagios-style check (exit 0 to 3). Latency is timed to the kernel's receive stamp,
  and servers that fail together (one operator, or one upstream) count as one voice in the consensus. An Over time view can watch up to eight servers in
  the background (every 15 minutes or more) and chart each one's uptime, offset and delay, and your clock's drift.
- Rate limits: Google's and Cloudflare's published limits are shown beside their resolvers (only what each publishes, with its
  source). A run measures the most queries per second it sent to each resolver, warns when a published number is within reach,
  and flags a resolver that answered and then went silent or began refusing, setting the limit beside what was sent.
- When port 53 is answered locally, the check says what answered: a box that names itself dnsmasq is matched to your Pi-hole
  or gateway, replies that crossed no router point to your own link, TCP port 53 is compared with UDP, and a name the box has
  seen answering much faster than one it hasn't shows it keeps a cache.
- A run in progress shows the time elapsed and about how long is left, and says when timeouts make it run long. Screen
  readers hear the verdict once when a run finishes.
- A live run moves continuously between its two-second updates: the latency figures glide to each new reading, rows
  slide to their new rank, new answers land in place, and the axis eases to a new range. The warm-up shows its answers
  as hollow rings (they are never recorded) and fills its progress bar. With reduced motion on, everything updates in
  place.
- The Capabilities view can show one group at a time: Privacy & security, Blocking, Routing or Protocol.
- **Network intel**: the origin AS, BGP prefix and AS name come from Team Cymru's
  IP-to-ASN DNS service, asked through your system resolvers.
- **Route origins (RPKI)** are checked on this computer, and only if you turn it on in Settings. Recursa uses NLnet
  Labs' Routinator as a library, over RRDP only, to download and validate the five regional registries' route data, keeps a
  compact table of it, and applies RFC 6811 to each resolver's prefix and origin AS. The first sync takes 5 to 15
  minutes and downloads about 725 MB, and the data takes about 2.5 GB of disk; it refreshes every 12 hours, never during a measurement, and turning
  the setting off deletes it. Each sync runs in a short-lived helper process, so the memory it needs (about 1 GB) is
  given back when it ends. Off, the ROA cell says "Not checked". The ARIN trust anchor
  is covered by ARIN's Relying Party Agreement.
- Licensed under the GNU GPL, version 3 or later.
