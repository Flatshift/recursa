export type Transport = 'udp' | 'tcp' | 'dot' | 'doh';
export type TestKind = 'cached' | 'uncached' | 'tld';
export type Outcome =
  | 'ok'
  | 'nxdomain'
  | 'nodata'
  | 'servfail'
  | 'refused'
  | 'rcode'
  | 'hijack'
  | 'blocked'
  | 'from_cache'
  | 'timeout'
  | 'unreachable'
  | 'neterr';

export interface Published {
  dnssec?: boolean | null;
  ecs?: boolean | null;
  qmin?: boolean | null;
  filtering: string[];
  doq?: boolean | null;
  dnscrypt?: boolean | null;
  odoh?: boolean | null;
  logging?: string | null;
  jurisdiction?: string | null;
}

export interface Resolver {
  id: string;
  provider: string;
  name: string;
  variant: string;
  group: 'public' | 'legacy' | 'system' | 'custom';
  default: boolean;
  udp: boolean;
  ipv4: string[];
  ipv6: string[];
  dot?: string | null;
  doh?: string | null;
  status_feed?: string | null;
  published: Published;
  notes?: string | null;
  links: { home?: string | null; privacy?: string | null };
  /** On a system resolver: the custom entry that names it (same address). */
  custom_id?: string;
  /** Custom entries folded into this catalog entry. */
  aliases?: string[];
  /** On a system resolver, or one you added, that is a local forwarder (dnsmasq, Pi-hole, a router's DNS proxy): what it is. */
  forwarder?: string | null;
  /** What the operator publishes about how much one client may send; only present when it publishes something. */
  limits?: { qps?: number | null; per?: string | null; text: string; source: string } | null;
}

interface Summary {
  sent: number;
  ok: number;
  timeouts: number;
  errors: number;
  /** Errors that cost in the score (SERVFAIL, REFUSED, other error codes, network errors); a subset of `errors`. */
  failures: number;
  success: number;
  min: number | null;
  p25: number | null;
  p50: number | null;
  p75: number | null;
  p90: number | null;
  p95: number | null;
  max: number | null;
  mean: number | null;
  sd: number | null;
  iqr: number | null;
  wmean: number | null;
  limited?: boolean;
}

export interface Target {
  idx: number;
  resolver_id: string;
  provider: string;
  variant: string;
  transport: Transport;
  family: 'v4' | 'v6';
  ip: string;
  endpoint: string;
  bootstrap: string | null;
  state: 'pending' | 'ready' | 'failed' | 'unreachable' | 'dropped';
  reason: string | null;
  setup_ms: number | null;
  /** DoT and DoH: what the handshake settled on. Absent in runs made before 0.7.2. */
  tls?: TlsInfo | null;
  stats: Partial<Record<TestKind, Summary>>;
  intercepted: boolean;
  hops: number | null;
  /** Share of Cached-test answers given from the resolver's cache, judged by TTL (absent in older runs). */
  cache_hits?: number | null;
}

export interface Sample {
  t: number;
  k: TestKind;
  i: number;
  us: number;
  o: Outcome;
  at: number;
  /** IP TTL the answer arrived with (0 = unknown). */
  h: number;
  /** DNS TTL of the first answer record, in seconds (absent for negative answers and older runs). */
  d?: number;
  /** Excused by the engine: this failure hit several resolvers at once and counts as nothing. */
  x?: boolean;
}

/** A warm-up answer: shown while the run warms up, never recorded. */
export interface WarmSample {
  t: number;
  k: TestKind;
  us: number;
}

/** One resolver's CDN lookups, before the edges are timed: hostnames that answered from their CDN, of those asked.
 *  `cells` fill in per lookup; `finished` once the resolver is done (or given up on). */
interface CdnLookup {
  answered: number;
  asked: number;
  finished?: boolean;
  cells?: Record<string, CdnCell>;
}

/** What one resolver has handed out for one CDN so far: edge addresses, hostnames that answered from the CDN, and
 *  hostnames that haven't yet. */
export interface CdnCell {
  ips: string[];
  ok: string[];
  missed: string[];
}

/** How far the CDN edge timing has got: handshakes done of those planned, over `edges` addresses. `best` is each
 *  timed edge's fastest handshake so far; `silent` the edges whose first handshake got no answer. */
export interface CdnTiming {
  timed: number;
  total: number;
  edges: number;
  best?: Record<string, number>;
  silent?: string[];
}

/** How far the CDN edge naming has got during intel; `latest` is the edge named last. */
interface CdnNaming {
  done: number;
  total: number;
  latest?: string;
}

export type CheckStatus = 'pass' | 'fail' | 'partial' | 'info' | 'unknown';

export interface Check {
  key: string;
  status: CheckStatus;
  present: boolean | null;
  value: string;
  evidence: string;
}

interface FilterSample {
  domain: string;
  blocked: boolean | null;
  how: string;
}

interface FilterCategory {
  tested: number;
  blocked: number;
  source: string;
  samples: FilterSample[];
}

interface ProbeReport {
  resolver_id: string;
  via: string;
  checks: Check[];
  egress: string[];
  /** ECS as Google's nameservers saw it. */
  ecs: string | null;
  /** ECS as Akamai's nameservers saw it; resolvers can treat the two differently. */
  ecs_akamai: string | null;
  /**
   * What each echoing authority saw, by name (Akamai, Fastly, Google, PowerDNS): the subnet, or null when it answered
   * without one. Absent in runs recorded by earlier versions.
   */
  ecs_by_authority?: Record<string, string | null>;
  nsid: string | null;
  pop: string | null;
  filtering: Record<string, FilterCategory>;
  block_style: string | null;
  duration_ms: number;
}

interface IpInfo {
  ip: string;
  asn?: number | null;
  prefix?: string | null;
  holder?: string | null;
  /** The name PeeringDB gives the network, once the user allowed PeeringDB. */
  brand?: string | null;
  private?: boolean;
}

/** One Check My DNS test: whether a lookup for a name served only from an RPKI-invalid route reached DNS-OARC's server. */
export interface RovCheck {
  status: 'filtered' | 'unfiltered' | 'not_tested';
  detail: string;
  beacon?: string | null;
}

interface ResolverIntel {
  service: IpInfo | null;
  egress: IpInfo | null;
  /** Route-origin filtering on the resolver's path, tested live with Check My DNS by DNS-OARC. Not what the operator runs. */
  rov?: { v4: RovCheck; v6: RovCheck } | null;
}

export interface Edge {
  ip: string;
  /** Minimum handshake RTT: the best estimate of path latency. */
  rtt_ms: number | null;
  samples: number[];
  /** Answered with a reset: still a round trip. */
  refused?: boolean;
  asn: number | null;
  holder: string | null;
  on_net: boolean;
}

type AsYou = 'same' | 'near' | 'different';
export type HostStatus = 'ok' | 'failed' | 'blocked' | 'unreachable' | 'off_cdn';

/** One hostname through one resolver. */
interface HostMapping {
  ips: string[];
  /** Last name in the CNAME chain, the one the CDN's own nameservers answer for. */
  target: string | null;
  /** Repeated lookups returned different edges. */
  rotated: boolean;
  status: HostStatus;
  error: string | null;
  /** S: median over the edges of each one's best round trip. */
  rtt_ms: number | null;
  /** p: S minus the best any resolver (or the CDN's own answer) found for this name. */
  penalty_ms: number | null;
  /** The penalty is under the noise floor (or 5% of the best). */
  same: boolean | null;
  as_you: AsYou | null;
}

/** One resolver's result for a CDN. */
export interface Mapping {
  rtt_ms: number | null;
  penalty_ms: number | null;
  /** Same edges (or as near) as the CDN gives this computer's own address; null without a reference. */
  as_you: AsYou | null;
  error: string | null;
  worst_host: [string, number] | null;
  hosts_used: number;
  hosts_total: number;
  hosts: Record<string, HostMapping>;
}

/** The CDN's own answer for this computer: its nameserver asked directly, no resolver in between. */
export interface Reference {
  name: string;
  server: string;
  ips: string[];
  rtt_ms: number | null;
  penalty_ms: number | null;
  error: string | null;
}

interface Coverage {
  cdns_used: number;
  cdns_total: number;
  hosts_used: number;
  hosts_total: number;
}

interface ResolverCdn {
  mappings: Record<string, Mapping>;
  /** The headline: mean penalty over the steered CDNs every ranked resolver has. */
  penalty_ms: number | null;
  tier?: number | null;
  worst: [string, number] | null;
  coverage?: Coverage;
  basis: 'on_net' | 'ecs' | 'ecs_substitute' | 'resolver_location' | 'unknown';
  ecs: string | null;
  ecs_akamai: string | null;
  ecs_is_client: boolean | null;
}

interface HostInfo {
  name: string;
  /** Every resolver (and the CDN's own answer) returned the same edges. */
  uniform: boolean;
  /** A steered name that came back uniform, or an anycast control that didn't. */
  unexpected: boolean;
  you: Reference | null;
}

export interface CdnInfo {
  id: string;
  name: string;
  role: 'steered' | 'control';
  hosts: HostInfo[];
  best_ms: number | null;
}

export interface CdnReport {
  /** 2 for the multi-hostname test; older reports have none and are not shown. */
  version: number;
  /** The noise floor δ: how far two handshakes to one edge differ by chance in this run. */
  noise_ms: number;
  cdns: CdnInfo[];
  edges: Record<string, Edge>;
  resolvers: Record<string, ResolverCdn>;
}

export interface PathInfo {
  rtt_ms: number | null;
  port: number;
  samples: number[];
}

interface Note {
  level: 'info' | 'warn';
  text: string;
  resolver_id: string | null;
}

export interface RunConfig {
  resolvers: string[];
  transports: Transport[];
  family: 'v4' | 'v6' | 'both';
  tests: TestKind[];
  samples: number;
  mode: 'accurate' | 'quick' | 'extended';
  probes: boolean;
  filters: { threats: boolean; ads: boolean; adult: boolean };
  cdn: boolean;
  /** Look up live malware hosts through every resolver after the other checks. */
  live: boolean;
  /** The names the Cached test asks, in rotation. */
  cached_names: string[];
  /** Extended only: the time between lookups. Runs from before there were paces lack it and ran at Standard. */
  pace?: 'fast' | 'standard' | 'thorough';
  /** Setup only, never sent: the lookups per resolver the Extended test will ask (5,000 or 10,000). */
  ext_samples?: number;
}

/** Where the Extended test's names came from. */
export interface ExtNames {
  source: 'bundled';
  list_id: string;
  list_date: string;
  seed: number;
  /** Common names (each asked several times: 3 in older runs, 8 now), and less common ones. */
  common: number;
  tail: number;
  /** The internet registry (`arin`, `ripe`, …) serving the user's country when it was known, and how many of the
   *  less common names came from its countries. Runs from before the regional lists have neither. */
  region?: string | null;
  regional?: number;
}

/** One resolver's lookups in one 15-second bin. Percentiles are null when nothing answered. */
export interface ExtBinCell {
  sent: number;
  lost: number;
  p5: number | null;
  p25: number | null;
  p50: number | null;
  p75: number | null;
  p95: number | null;
}

/** `at` and `end` are ms since the run started on the wall clock; `r` is by target index. */
export interface ExtBin {
  at: number;
  end: number;
  /** Every resolver lost half or more, so the bin is in no figure. */
  removed: boolean;
  r: ExtBinCell[];
  /** The later asks of common names alone, by target index. Runs from before the split charts lack it; empty on a cold bin. */
  rep?: ExtBinCell[];
  /** The counted lookups by target index: repeat asks and names asked once, leaving out first asks, as the ranking counts them. Older runs lack it; empty on a cold bin. */
  all?: ExtBinCell[];
  /** The first asks of common names alone, which fill the caches, by target index. Older runs lack it; empty on a cold bin. */
  first?: ExtBinCell[];
}

/** The gap to the lowest median, with its range. */
export interface ExtVs {
  diff: number;
  lo: number;
  hi: number;
}

export type ExtCall = 'lead' | 'tie' | 'slower' | 'unclear';

export interface ExtRow {
  /** Target index. */
  t: number;
  sent: number;
  lost: number;
  loss_pct: number;
  blocked: number;
  p50: number | null;
  p90: number | null;
  p95: number | null;
  vs: ExtVs | null;
  call: ExtCall | null;
}

export interface ExtGroup {
  key: string;
  count: number;
  r: { p50: number | null; lost: number }[];
}

export interface ExtResult {
  final: boolean;
  /** Resolvers stopped mid-run for refusing, and whether that ended the run. Absent in runs from before 0.7.1. */
  left_out?: number[];
  ended_by_drop?: boolean;
  no_verdict: boolean;
  margin: number;
  loss_flag: boolean;
  removed_s: number;
  dropped_names: number;
  /** Best first. */
  rows: ExtRow[];
  /** The ranking over the once-asked names alone, best first. Runs from before the cold ranking lack it. */
  cold?: ExtRow[];
  /** The gap in ms under which a cold gap counts as a tie. Runs from before the cold ranking lack it. */
  cold_margin?: number;
  /** Share (0 to 1) of counted queries answered within each threshold in `x` (ms), by target index. */
  ecdf: { x: number[]; r: number[][] };
  groups: ExtGroup[];
}

/** `[start_ms, end_ms, cause]`: a stretch with nothing sent. */
export type ExtGap = [number, number, 'sleep' | 'stall'];

/** The Extended test's part of a run; present only for Extended runs. */
export interface ExtendedState {
  total: number;
  per_bin: number;
  /** Seconds in a bin: 3.75, 15 or 30, by pace. Runs from before the paces stored whole seconds (15). */
  bin_s: number;
  /** Seconds in a cold bin. Runs from before the split charts lack it and `cold_bins`. */
  cold_bin_s?: number;
  gap_ms: number;
  timeout_ms: number;
  names: ExtNames;
  bins: ExtBin[];
  /** The once-asked lookups in wider bins. */
  cold_bins?: ExtBin[];
  gaps: ExtGap[];
  result: ExtResult;
}

interface Calibration {
  clock: string;
  kernel_rx: boolean;
  samples: number;
  stamped: number;
  floor_p50_us: number | null;
  floor_p99_us: number | null;
  wake_p50_us: number | null;
  wake_p99_us: number | null;
  at: number;
}

interface Vantage {
  ipv4: string | null;
  ipv6: string | null;
  /** Null when the public-address lookup found nothing, so it isn't known. */
  ipv6_reachable: boolean | null;
  /** Whether IPv6 carries traffic: an address and a route can still pass nothing. Absent in stored runs. */
  v6?: 'works' | 'dead' | 'none';
  network?: IpInfo;
  geo?: { country?: string } | null;
}

interface Interception {
  verdict: 'direct' | 'intercepted' | 'partial' | 'unknown';
  link: { interface: string; wifi: boolean } | null;
  results: {
    ip: string;
    name: string;
    path_ms: number | null;
    udp_ms: number | null;
    hops: number | null;
    on_lan: boolean;
    intercepted: boolean;
  }[];
  /** Who answered the first locally answered address, from CHAOS questions, TCP and a name it hadn't seen. */
  fingerprint?: {
    ip: string;
    name: string;
    kind: 'match' | 'elsewhere' | 'other' | 'passes' | 'silent';
    summary: string;
    udp: { version: string | null; id: string | null };
    tcp: { version: string | null; id: string | null; port53: 'intercepted' | 'direct' | 'closed' | 'unknown' };
  } | null;
}

/** The DNS leak test: where lookups leave through the system resolver, and where the configured resolvers show them leaving. */
export interface LeakTest {
  verdict: 'match' | 'mismatch' | 'unknown';
  servers: string[];
  /** `expected` is null when a network couldn't be looked up, so the address decides nothing. */
  system: { name: string; ip: string; asn: number | null; holder: string | null; brand?: string | null; expected: boolean | null }[];
  configured: { server: string; name: string; ip: string; asn: number | null; holder: string | null; brand?: string | null }[];
  unanswered: string[];
}

export interface Env {
  interception?: Interception | null;
  /** The last DNS leak test: run in the background with the other checks, and recorded with each run. */
  leak?: LeakTest | null;
  platform: string;
  version: string;
  /** Git commit and build time of the running binary. */
  build: string;
  clock: string;
  kernel_rx: boolean;
  calibration: Calibration | null;
  vantage: Vantage | null;
  /** Bumped by the engine when it read the network again after a change. */
  net_gen?: number;
  /** False when the last look found no gateway and no resolver. */
  online?: boolean;
  system: string[];
  db: string;
  /** Whether a trace route can run here: as the user on macOS and Windows, with CAP_NET_RAW or root on Linux. */
  trace?: 'ok' | 'needs_admin' | 'unsupported';
}

/** One hop of a trace route (`POST /api/resolvers/:id/trace`). */
export interface TraceHop {
  ttl: number;
  /** Every address that answered at this TTL; empty when none did. */
  addrs: string[];
  /** A private or link-local address: the user's own network. */
  private: boolean;
  asn: number | null;
  holder: string | null;
  /** One entry per round: the round trip in ms, or null when that round got no reply. */
  samples_ms: (number | null)[];
  best_ms: number | null;
  avg_ms: number | null;
  sent: number;
  recv: number;
}

export interface Trace {
  target: string;
  protocol: string;
  rounds: number;
  /** The target itself answered. */
  reached: boolean;
  /** Dense: one hop per TTL from 1 to the last that answered (or the target). */
  hops: TraceHop[];
}

/** How the link to the gateway behaved while a run measured. Times in ms; samples are [ms into the run, µs], 0 µs = lost (a run over five minutes keeps the worst of each second). */
export interface LinkStats {
  gateway: string;
  sent: number;
  lost: number;
  p50: number;
  p95: number;
  max: number;
  stalls: number;
  /** `[at_ms, us]` for each echo; a long run has one row a second, `[at_ms, worst_us, stalled, sent]`. */
  samples: number[][];
  /** What the Mac itself was doing, and the cause named from it. Absent in runs from before cause detection. */
  host?: LinkHost;
}

/** Why a noisy link stalled, as far as this Mac could tell: null when the link was not noisy. */
export type LinkCause = 'busy' | 'traffic' | 'awdl' | 'driver' | 'unknown';

/** One row per second: [ms into the run, loopback echo µs, tick lag µs, en0 rx bps, en0 tx bps, en0 errors+drops, awdl0 bps]. null = not readable. */
export type HostSample = [number, number | null, number, number | null, number | null, number | null, number | null];

export interface LinkHost {
  samples: HostSample[];
  cause: LinkCause | null;
}

export interface LinkUnavailable {
  state: 'unavailable';
  reason: string;
}

export interface RunState {
  id: string;
  started_at: number;
  finished_at: number | null;
  status: 'running' | 'done' | 'cancelled' | 'failed';
  phase: string;
  done: number;
  total: number;
  config: RunConfig;
  env: Env;
  resolvers: Resolver[];
  targets: Target[];
  samples: Sample[];
  /** Warm-up answers, present only while the run is live. */
  warm?: WarmSample[];
  probes: Record<string, ProbeReport>;
  intel: Record<string, ResolverIntel>;
  /** The run's live threat test, one result per resolver; absent unless the run asked for it. */
  live?: Record<string, LiveBlocking>;
  notes: Note[];
  /** The zones the Uncached test rotated through, round by round; absent on runs from before they were recorded. */
  zones?: string[];
  cdn: CdnReport | null;
  /** Resolvers whose CDN lookups are done, present only while the mapping is live. */
  cdn_lookups?: Record<string, CdnLookup>;
  /** The edge timing after the lookups, present only while it runs. */
  cdn_timing?: CdnTiming;
  /** The edge naming during intel, present only while it runs. */
  cdn_naming?: CdnNaming;
  /** Absent in runs from before the link check, and when it is turned off. */
  link?: LinkStats | LinkUnavailable;
  paths: Record<string, PathInfo>;
  /** Route traces from the path check, one per resolver address, filled round by round. */
  routes?: Record<string, Trace>;
  /** The most queries per second Recursa sent to each resolver in any one second. */
  rates?: Record<string, number>;
  /** Extended runs only. */
  extended?: ExtendedState;
  /** Forwarder detection ran before this run: each resolver's `forwarder` is final. Absent in older runs. */
  forwarders_checked?: boolean;
  seq: number;
}

export interface RunRow {
  id: string;
  started_at: number;
  finished_at: number | null;
  status: string;
  /** Kept by hand: skipped by Clear all runs and by automatic cleanup. */
  saved: boolean;
  summary: {
    /** `extended` for Extended runs, which have a `verdict` line and no tests; absent otherwise. */
    mode?: string;
    verdict?: string;
    /** The fastest pick; `tied_with` names the next resolver when the run can't tell them apart (older runs were picked with the CDN cost included and have none). */
    best?: { resolver_id: string; label: string; transport: Transport; composite_ms: number; success: number; tied_with?: string | null } | null;
    resolvers?: number;
    targets?: number;
    queries?: number;
    vantage?: string | null;
  };
}

/** Automatic cleanup of unsaved runs; `null` switches a rule off. */
export interface Housekeeping {
  keep_runs: number | null;
  keep_days: number | null;
}

/** The check for a newer release: whether it is on, and the version it found. */
export interface Update {
  on: boolean;
  available: string | null;
}

export interface MonitorConfig {
  enabled: boolean;
  interval_min: number;
  resolvers: string[];
  retention_days: number;
}

/** One history cell: [start, samples, answered, p50 ms, p95 ms, histogram, shared_n, covered, p5 ms, p25 ms, p75 ms]. The histogram is
 *  `[first bin, counts…]` over eighth-of-a-decade log-ms bins, bin 0 starting at 0.32 ms. `shared_n` counts the
 *  samples (all unanswered) from cycles where several independent operators failed at once. `covered` is the
 *  measured ms in the cell, null for data recorded before intervals were stored. The percentiles are exact, from the cell's
 *  sorted latencies, null when nothing answered. */
export type MonitorCell = [number, number, number, number | null, number | null, number[], number?, (number | null)?, (number | null)?, (number | null)?, (number | null)?];

/** `shared` and `unclear` are failed cycles of each cause; the rest were this resolver only. `cut`: checks stopped
 *  (asleep, quit, paused) before the outage was seen to end, so `recovered` is null and it is not ongoing. */
export interface MonitorOutage {
  start: number;
  end: number;
  cycles: number;
  recovered: number | null;
  shared: number;
  unclear: number;
  cut: boolean;
}

/** A stretch with no counted cycle: the machine slept, Recursa stalled, or the machine moved to another network. */
export type MonitorGap = [number, number, 'sleep' | 'stall' | 'network'];

export interface MonitorHist {
  resolver_id: string;
  cycles: number;
  uptime: number | null;
  query_success: number | null;
  /** Cycles with several operators unanswered at once, and cycles of unclear cause. */
  shared: number;
  unclear: number;
  /** 0..1 of the window measured; null when unknown. */
  coverage: number | null;
  /** Answered over samples outside shared cycles. */
  query_success_own: number | null;
  uptime_range: [number, number] | null;
  p50: number | null;
  p95: number | null;
  first: number | null;
  last: number | null;
  buckets: MonitorCell[];
  outages: MonitorOutage[];
}

/** `cell`: one history cell in ms (an hour, or several for long windows). */
export interface MonitorHistory {
  hours: number;
  since: number;
  cell: number;
  resolvers: MonitorHist[];
  gaps: MonitorGap[];
  /** Independent operators monitored now. */
  independent: number;
}

export interface MonitorResp {
  config: MonitorConfig;
  last: number | null;
  history: MonitorHistory;
}

/** What this build can do: one row of `crates/engine/src/caps.rs`, also in `docs/PLATFORMS.md`. */
export interface Caps {
  export: boolean;
  settings_window: boolean;
  native_menus: boolean;
  app_menu: boolean;
  login_item: boolean;
}

export interface Bootstrap {
  caps: Caps;
  env: Env;
  resolvers: Resolver[];
  defaults: RunConfig;
  monitor: MonitorConfig;
  /** The border-link monitor's config, for the sidebar's footer. */
  border_monitor?: BorderMonitorConfig;
  /** The time monitor's config, for the sidebar's footer. */
  ntp_monitor?: NtpMonitorConfig;
  update: Update;
  active_run: string | null;
  runs: RunRow[];
  method: {
    cached_names: string[];
    uncached_zones: string[];
    cdns: { id: string; name: string; role: 'steered' | 'control'; hosts: string[] }[];
  };
}

export interface StatusFeed {
  feed: string;
  name: string;
  page: string;
  ok: boolean;
  /** The operator's state as it applies to where you are (see `locality`). */
  state: string;
  /** The operator's own overall state. */
  global_state?: string;
  /** How the report relates to you: `elsewhere` (only other places, so `state` is operational), `local`
   *  (names your country or region), `global` (names no place), `unknown` (names places, yours isn't known). */
  locality?: 'elsewhere' | 'local' | 'global' | 'unknown';
  /** Where the report applies and reaches you, and where it applies and doesn't. */
  where?: string;
  elsewhere?: string[];
  client?: { code: string; country: string };
  component?: string | null;
  affected?: string[];
  incidents: {
    title: string;
    status: string;
    started: string | null;
    resolved: string | null;
    url: string | null;
    update: string | null;
  }[];
}

export interface CuratedIncident {
  id: string;
  providers: string[];
  date: string;
  start: string | null;
  end: string | null;
  kind: 'outage' | 'routing' | 'degradation' | 'ecosystem' | 'user-reported' | 'change';
  confidence: 'operator' | 'unconfirmed';
  scope: string;
  title: string;
  summary: string;
  cause: string;
  source: string;
}

/** A time server in the NTP catalog: what its operator says, not what was measured. */
export interface NtpEntry {
  id: string;
  name: string;
  operator: string;
  kind: 'service' | 'lab' | 'pool' | 'custom';
  host: string;
  country?: string | null;
  nts?: string | null;
  nts_documented: boolean;
  nts_only: boolean;
  leap?: string | null;
  anycast?: boolean | null;
  policy?: string | null;
  link?: string | null;
  default: boolean;
}

interface NtpAddr {
  ip: string;
  sent: number;
  ok: number;
  kiss?: string | null;
  error?: string | null;
  /** Why it failed, as a short stable name (`timeout`, `kiss`, `unsynchronized`, `bad_reply`, `network`, ...). */
  error_kind?: string | null;
  offset_ms?: number | null;
  delay_min_ms?: number | null;
  delay_ms?: number | null;
  bound_ms?: number | null;
  /** Root distance: the most the offset can be wrong by against UTC itself. */
  distance_ms?: number | null;
  jitter_ms?: number | null;
}

interface NtsKe {
  ok: boolean;
  port: number;
  cookies: number;
  server?: string | null;
  ntp_port?: number | null;
  error?: string | null;
  /** Why the key exchange failed: `timeout`, `network`, `certificate_invalid`, `ke_handshake_failed`, `missing_cookies`, `dns`. */
  error_kind?: string | null;
  /** A time query sealed with the negotiated keys got a reply that verified. Null when none was tried. */
  authenticated?: boolean | null;
  /** What the authenticated queries found; its `error_kind` says why one didn't verify (`aead_failure`, `unauthenticated_response`, ...). */
  timed?: NtpAddr | null;
}

export interface NtpResult {
  id: string;
  host: string;
  addrs: NtpAddr[];
  error?: string | null;
  /** Why nothing was measured, as a short stable name. */
  error_kind?: string | null;
  /** A host you typed: judged against the others, never one of them. */
  custom?: boolean;
  port?: number | null;
  /** The server's headline numbers: the median over its addresses. */
  offset_ms?: number | null;
  delay_min_ms?: number | null;
  delay_ms?: number | null;
  delay_p95_ms?: number | null;
  jitter_ms?: number | null;
  /** The most the offset can be wrong by from path asymmetry alone: half the smallest delay. */
  bound_ms?: number | null;
  /** The most the offset can be wrong by against UTC itself (root distance): the server's own error plus the path bound. */
  distance_ms?: number | null;
  /** How far apart its addresses' offsets are, lowest to highest. */
  addr_spread_ms?: number | null;
  /** Two of its addresses disagree by more than their error bounds allow. */
  addrs_disagree?: boolean;
  stratum?: number | null;
  refid?: string | null;
  root_delay_ms?: number | null;
  root_dispersion_ms?: number | null;
  sent: number;
  ok: number;
  kiss?: string | null;
  deviation_ms?: number | null;
  /** Whether the deviation is within what this server's and the consensus's error bounds allow; null with no consensus. */
  agrees?: boolean | null;
  /** Among the majority whose error intervals overlap, or outside it; absent if it didn't vote or no majority overlapped. */
  selection?: 'truechimer' | 'falseticker' | null;
  nts?: NtsKe | null;
  /** Absent when IPv6 wasn't tried. */
  ipv6?: 'answers' | 'unreachable' | 'no address' | null;
  nts_only: boolean;
}

export interface NtpRun {
  id: string;
  status: 'running' | 'done' | 'cancelled' | 'failed';
  started_at: number;
  finished_at: number | null;
  total: number;
  done: number;
  samples: number;
  nts: boolean;
  results: NtpResult[];
  /** bound_ms: how far the median can be wrong, the surest voter's error ceiling (voters share this computer's path). */
  consensus: {
    median_ms: number;
    spread_ms: number;
    voters: number;
    /** Voters that fail independently: one per operator and per upstream server. The verdict needs three of these. */
    independent: number;
    bound_ms: number;
    /** Up to four servers to configure together, best first; servers to leave out with the first reason found; and qualified servers passed over, with why. */
    advice: { set: string[]; avoid: { id: string; why: string }[]; passed: { id: string; why: string }[] };
  } | null;
  /** Reference servers added because every server in the run was one you typed. */
  added?: string[];
  /** Servers left out because they were asked a few minutes ago, or told us to stop. */
  skipped?: { id: string; host: string; why: 'recent' | 'kiss'; until: number; kiss?: string | null }[];
  spacing_s?: number;
}

/** What the background NTP monitor asks, and how often. */
export interface NtpMonitorConfig {
  enabled: boolean;
  interval_min: number;
  /** Catalogue ids, or hosts you typed. */
  servers: string[];
  retention_days: number;
}

export interface NtpMonitorPoint {
  ts: number;
  offset_ms: number | null;
  lo_ms: number | null;
  hi_ms: number | null;
  delay_ms: number | null;
  sent: number;
  ok: number;
}

interface NtpMonitorStats {
  up_pct: number;
  flaps: number;
  offset_median_ms: number | null;
  offset_spread_ms: number | null;
  delay_median_ms: number | null;
  delay_p95_ms: number | null;
  /** Median delay for each hour of the day (UTC). */
  delay_by_hour: (number | null)[];
  falseticks: number;
  voted: number;
  last_ts: number | null;
  last_ok: boolean | null;
  last_kind: string | null;
}

export interface NtpMonitorServer {
  id: string;
  stats: NtpMonitorStats;
  points: NtpMonitorPoint[];
}

interface NtpMonitorClock {
  points: { ts: number; median_ms: number }[];
  cycles: number;
  median_ms: number | null;
  spread_ms: number | null;
  trend_ms_per_hour: number | null;
}

export interface NtpMonitorResp {
  config: NtpMonitorConfig;
  last: number | null;
  history: { since: number; until: number; cycles: number; servers: NtpMonitorServer[]; clock: NtpMonitorClock };
}

/** The opt-in Check live feeds, and the run's Live threat test: blocking of live malware (URLhaus and ThreatView) hosts. */
export interface LiveCategory extends FilterCategory {
  /** When the feed was downloaded (Unix ms). */
  fetched_at: number | null;
}

export interface LiveBlocking {
  transport: string;
  /** Checks with the same value tested the same hosts. */
  sample_taken_at: number;
  categories: Record<string, LiveCategory>;
  notes: string[];
  duration_ms: number;
}

/** The query sample: 18 fixed queries to one resolver. Only round trips and response fields are measured; the cache findings are inferred. */
export interface DeepDive {
  transport: string;
  name: string;
  queries: number;
  duration_ms: number;
  latency: {
    samples_ms: number[];
    stats: Summary;
    /** At least one reply had no kernel receive stamp, so the times include scheduler wake-up. */
    user_space_timed: boolean;
  };
  cache: {
    cold_ms: number | null;
    cold_samples_ms: number[];
    warm_ms: number | null;
    recursion_cost_ms: number | null;
  };
  ttl: {
    first: number | null;
    last: number | null;
    elapsed_s: number;
    suggests: 'counting_down' | 'unchanged' | 'refreshed' | 'irregular' | 'undetermined';
  };
  response: {
    rcode: number;
    rcode_name: string;
    flags: { qr: boolean; aa: boolean; tc: boolean; rd: boolean; ra: boolean; ad: boolean; cd: boolean };
    answers: number;
    authority: number;
    additional: number;
    size_bytes: number;
    edns: { udp_size: number; version: number; dnssec_ok: boolean } | null;
    ede: { code: number; name: string; text: string }[];
    nsid: string | null;
  } | null;
  /** Every query sent, in order; `ms` is null when nothing usable came back. */
  timeline: { kind: DeepDiveStep; ms: number | null }[];
  aborted: string | null;
}

export type DeepDiveStep = 'popular' | 'random' | 'repeat' | 'last';

/** One ask for the root DNSKEY set (about 1.1 KB signed) in the truncation check. */
export interface SizeStep {
  transport: string;
  /** EDNS buffer offered; null over TCP. */
  buffer: number | null;
  answered: boolean;
  size_bytes: number | null;
  tc: boolean;
  answers: number;
  ad: boolean;
  ms: number | null;
}

interface TtlLimit {
  kind: 'long' | 'short';
  name: string;
  qtype: string;
  authoritative: number | null;
  resolver: number | null;
}

interface NegativeCache {
  name: string;
  rcode: string | null;
  authoritative: number | null;
  first: number | null;
  later: number | null;
  first_ms: number | null;
  later_ms: number | null;
  gap_s: number;
}

export interface DnssecCase {
  name: string;
  label: string;
  /** Whether a validating resolver should accept it; null when either answer is correct. */
  expect_valid: boolean | null;
  rcode: string | null;
  ad: boolean;
  ede: { code: number; name: string; text: string }[];
}

export interface CacheAsk {
  ttl: number | null;
  ms: number | null;
  /** Came back with the full TTL: fetched upstream rather than answered from a cache. */
  fetched: boolean;
}

interface CacheCount {
  rows: { name: string; asks: CacheAsk[] }[];
  /** At least this many caches answer for the address; null when TTLs don't count down. */
  caches: number | null;
  rounds: number;
}

/** The TLS version and key exchange a DoT or DoH handshake settled on; `pq` when the exchange includes ML-KEM. */
export interface TlsInfo {
  version: string;
  kx: string;
  pq: boolean;
}

interface TransportCost {
  transport: string;
  setup_ms: number | null;
  tls?: TlsInfo | null;
  first_ms: number | null;
  reused_ms: number | null;
  answered: number;
  asked: number;
  error: string | null;
}

export interface DeepChecks {
  transport: string | null;
  truncation: SizeStep[];
  ttl: TtlLimit[];
  negative: NegativeCache | null;
  dnssec: DnssecCase[];
  caches: CacheCount | null;
  transports: TransportCost[];
  notes: string[];
  duration_ms: number;
}

/** What a group is to the reader of the network map; the page colours by it. */
export type NetRole = 'home' | 'isp' | 'carrier' | 'exchange' | 'content' | 'unknown' | 'silent';

/** One router address seen at one hop of a map trace. */
interface NetMember {
  ttl: number;
  addr: string;
  best_ms: number | null;
  sent: number;
  recv: number;
  /** The announced prefix that holds the address. */
  prefix: string | null;
  moas: boolean;
  /** The reverse name, only when decoding router names is on. */
  name: string | null;
  hint: string | null;
}

/** A network, exchange or stretch of silence at one place in the map, shared by every trace through it. */
export interface NetGroup {
  id: number;
  role: NetRole;
  label: string;
  asn: number | null;
  holder: string | null;
  /** Who the network's number is registered to, when that is another organisation than the name it goes by. */
  owner: string | null;
  ix_id: number | null;
  ix_name: string | null;
  ttl_from: number;
  ttl_to: number;
  parallel: boolean;
  unnumbered: boolean;
  /** A city the router names point to and the round trips allow: "consistent with", never "in". */
  city_hint: string | null;
  /** Median over the traces of the best round trip to the first router here that answered. */
  rtt_ms: number | null;
  members: NetMember[];
  aliases: string[][];
  /** The ids of the targets whose traces go through here. */
  targets: string[];
}

type NetLinkKind = 'direct' | 'exchange' | 'via_transit' | 'unknown';

export interface NetLink {
  from: number;
  to: number;
  /** Traces that cross it. */
  count: number;
  /** The ids of the targets whose traces cross it. */
  targets: string[];
  rtt_step_ms: number | null;
  kind: NetLinkKind;
  /** What CAIDA's AS relationships say the near network is to the far one; absent when the pair is not listed. */
  rel?: 'transit' | 'peer' | 'customer';
  /** Only on an exchange link. */
  ix_id?: number;
  /** The link that leaves your ISP. */
  handoff: boolean;
  /** The most routers between the two sides that did not answer on one trace; 0 when they met on every trace. */
  silent_hops: number;
}

type NetTier = 'high' | 'medium' | 'low';

export type NetEvidence =
  | { kind: 'observed'; body: string }
  | { kind: 'listed'; body: { source: string; updated: string | null; text: string } }
  | { kind: 'inferred'; body: string };

export interface NetClaim {
  /** The target whose trace this is about. */
  target: string;
  /** The index in the run's links of the hand-off. */
  link: number;
  tier: NetTier;
  text: string;
  evidence: NetEvidence[];
}

export interface NetTarget {
  id: string;
  cdn: string | null;
  name: string;
  host: string;
  addr: string;
  /** The IP version this target is traced over. */
  family: 4 | 6;
  /** The serving site the roll call found, for an edge target. */
  site: string | null;
}

export interface NetDatasets {
  pfx2as: { fetched_at: number | null; source: string | null; source6: string | null };
  asrel: { source: string | null };
  peeringdb: { accepted: boolean; synced_at: number | null };
  rdns: boolean;
  /** Registry (RDAP) lookups for addresses no network announces, and how many blocks are kept. */
  rdap: { accepted: boolean; blocks: number };
}

/** One run of the network map (`GET /api/network/map`): where each trace leaves your ISP and what that rests on. */
export interface MapRun {
  ts: number;
  elapsed_ms: number;
  you: { asn: number | null; holder: string | null; brand?: string | null; owner: string | null; city: string | null };
  /** An IPv6 trace says whether its route crosses the same networks as the IPv4 one; null for IPv4. */
  traces: { target: NetTarget; trace: Trace; same_route: boolean | null }[];
  /** The run traced over IPv6 too. */
  ipv6: boolean;
  groups: NetGroup[];
  edges: NetLink[];
  claims: NetClaim[];
  headline: { text: string; tier: NetTier } | null;
  skipped: { target: string; reason: string }[];
}

interface MapProgress {
  done: number;
  total: number;
  target: string;
  partial: MapRun | null;
}

export interface MapResp {
  last: MapRun | null;
  running: boolean;
  /** The prefix table is being downloaded: by this run, or by a refresh the run waits for. Other downloads don't count. */
  fetching: boolean;
  progress: MapProgress | null;
  error: string | null;
  datasets: NetDatasets;
}

/** What the background border-link monitor does, and how often. */
export interface BorderMonitorConfig {
  enabled: boolean;
  interval_min: number;
  retention_days: number;
}

/** The two routers a CDN target is probed at: the last inside your ISP and the first beyond it. */
interface BorderPair {
  id: number;
  cdn: string;
  target: string;
  near: string;
  near_ttl: number;
  far: string;
  far_ttl: number;
  far_asn: number | null;
  far_holder: string | null;
  /** The network the pair was found on; null for pairs recorded before this was kept. */
  home_asn: number | null;
  home_holder: string | null;
  kind: 'direct' | 'via';
  found_at: number;
  retired_at: number | null;
}

export interface BorderPoint {
  ts: number;
  near_ms: number | null;
  far_ms: number | null;
  delta_ms: number | null;
  n: number;
}

type BorderVerdict =
  | { kind: 'collecting'; hours: number }
  | { kind: 'steady' }
  | { kind: 'interconnect'; adds_ms: number; hours: number[] }
  | { kind: 'own_link'; adds_ms: number };

export interface BorderPairHistory {
  pair: BorderPair;
  points: BorderPoint[];
  verdict: BorderVerdict;
  last: { ts: number; near_ms: number | null; far_ms: number | null } | null;
}

interface BorderHistory {
  hours: number;
  since: number;
  until: number;
  cycles: number;
  home: { asn: number | null; holder: string | null };
  pairs: BorderPairHistory[];
  missing: { cdn: string; target: string; reason: string }[];
}

export interface BorderResp {
  config: BorderMonitorConfig;
  last: number | null;
  cap: 'ok' | 'needs_admin' | 'unsupported';
  history: BorderHistory;
}
