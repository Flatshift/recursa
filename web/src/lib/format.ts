import type { BorderPairHistory, Resolver, Transport, TestKind } from './types';
import { checksOf } from './phases';

export const TEST_HINT: Record<TestKind, string> = {
  cached: 'Popular names the resolver already holds: network round trip plus front-end time.',
  uncached: 'Random names under wildcard zones: forces the resolver to ask the authoritative servers.',
  tld: 'Random names under .com, .org and .uk that cannot exist: the resolver must ask that TLD’s servers.',
};

export const TRANSPORT_LABEL: Record<Transport, string> = { udp: 'UDP', tcp: 'TCP', dot: 'DoT', doh: 'DoH' };

/** Milliseconds with precision that matches magnitude: 0.42 · 3.18 · 17.9 · 214 */
export function ms(v: number | null | undefined, unit = true): string {
  if (v == null || !Number.isFinite(v)) return '—';
  const s = v < 10 ? v.toFixed(2) : v < 100 ? v.toFixed(1) : Math.round(v).toString();
  return unit ? `${s} ms` : s;
}

export function us(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return '—';
  return v < 100 ? `${v.toFixed(1)} µs` : `${Math.round(v)} µs`;
}

export function pct(v: number | null | undefined, digits = 1): string {
  if (v == null || !Number.isFinite(v)) return '—';
  const p = v * 100;
  if (p === 100) return '100%';
  return `${p.toFixed(p > 99 ? 2 : digits)}%`;
}

export function signedMs(v: number | null | undefined, unit = false): string {
  if (v == null || !Number.isFinite(v)) return '—';
  if (Math.abs(v) < 0.05) return unit ? '±0 ms' : '±0';
  return `${v > 0 ? '+' : '−'}${ms(Math.abs(v), unit)}`;
}

export function when(ts: number | string | null | undefined): string {
  if (ts == null) return '—';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return '—';
  return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
}

export function day(ts: number | string | null | undefined): string {
  if (ts == null) return '—';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return String(ts);
  return d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}

export function ago(ts: number | string | null | undefined): string {
  if (ts == null) return 'never';
  const t = typeof ts === 'number' ? ts : new Date(ts).getTime();
  const s = Math.max(0, (Date.now() - t) / 1000);
  if (s < 45) return 'just now';
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} d ago`;
}

export function duration(msTotal: number): string {
  const s = Math.round(msTotal / 1000);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  const r = s % 60;
  return r ? `${m} m ${r} s` : `${m} m`;
}

/** The Extended test's paces: one lookup to each resolver every `ms`. */
export const PACES = [
  { v: 'fast', label: 'Fast', ms: 75 },
  { v: 'standard', label: 'Standard', ms: 300 },
  { v: 'thorough', label: 'Thorough', ms: 600 },
] as const;
export type Pace = (typeof PACES)[number]['v'];
/** The slot of a pace in ms; a run from before there were paces ran at Standard. */
export const gapOf = (pace: string | undefined): number => PACES.find((p) => p.v === pace)?.ms ?? 300;

/** How long a run should take: the Setup estimate, and the yardstick for time left while one runs. */
export function runEstimateMs(
  targets: number,
  resolvers: number,
  c: { tests: unknown[]; samples: number; pace?: string; mode: 'accurate' | 'quick' | 'extended'; probes: boolean; cdn: boolean; live: boolean },
): number {
  // Extended asks 50 names per resolver in every bin of 50 slots, so the length follows the count of bins.
  if (c.mode === 'extended') return Math.ceil(c.samples / 50) * 50 * gapOf(c.pace) + 5000;
  // Connecting and warming up, then what each round of each test takes: the times are medians of real runs.
  const quick = c.mode === 'quick';
  const conc = Math.min(8, Math.max(1, targets));
  const round = (test: unknown) => {
    // TLD names go to one resolver at most every 100 ms, so its transports take turns.
    if (test === 'tld') return Math.max(targets * 4, Math.ceil(targets / Math.max(1, resolvers)) * 100 + 60);
    if (quick) return (targets * 35) / conc;
    // Sends are 4 ms apart across resolvers, and each round also waits for its slowest answer.
    return Math.max(targets * 4, test === 'uncached' ? 70 : 43);
  };
  const msTotal = 4000 + targets * 11 * (quick ? 35 / conc : 4) + c.samples * c.tests.reduce((sum: number, t) => sum + round(t), 0);
  return msTotal + Object.values(checkMs(resolvers, c)).reduce((a, b) => a + b, 0);
}

/** How long each check after the latency rounds should take, in run order: the yardstick once the checks begin. */
export function checkMs(resolvers: number, c: { probes: boolean; cdn: boolean; live: boolean }): Record<string, number> {
  const each: Record<string, number> = {
    path: 3000,
    probes: Math.ceil(resolvers / 8) * 2500 + 6000,
    cdn: 5000 + resolvers * 300,
    // Mostly the wait for the route-filtering test.
    intel: 20000,
    // The feeds and the sample of hosts that still resolve, then each resolver's lookups, eight at a time.
    live: 15000 + Math.ceil(resolvers / 8) * 3500,
  };
  return Object.fromEntries(checksOf(c).map((id) => [id, each[id]]));
}

/** How many distinct resolvers a run's targets cover (a resolver may have several transports). */
export const resolverCount = (targets: { resolver_id: string }[]): number => new Set(targets.map((t) => t.resolver_id)).size;

/** Resolvers the catalog documents, so published claims apply. */
export const documented = (r: Resolver) => r.group === 'public' || r.group === 'legacy';

export function label(provider: string, variant: string): string {
  return variant ? `${provider} ${variant}` : provider;
}

/** Resolvers that have left the list, so a record made with one still reads by name. */
const RETIRED: Record<string, string> = {
  adguard: 'AdGuard Default',
  'adguard-unfiltered': 'AdGuard Unfiltered',
  'adguard-family': 'AdGuard Family',
  'cleanbrowsing-security': 'CleanBrowsing Security',
  'cleanbrowsing-family': 'CleanBrowsing Family',
  mullvad: 'Mullvad Unfiltered',
  'mullvad-base': 'Mullvad Ads + trackers + malware',
};

/** A resolver's name from its id, in the given list; the id itself if the list doesn't have it. */
export function resolverName(resolvers: Resolver[], id: string): string {
  const r = resolvers.find((x) => x.id === id);
  return r ? label(r.provider, r.variant) : (RETIRED[id] ?? id);
}

/** The ids a monitor's list can hold for this resolver: its own and those of the custom entries folded into it. */
export function monitorIds(r: Resolver): string[] {
  return [r.id, r.custom_id, ...(r.aliases ?? [])].filter((c): c is string => !!c);
}

/** How many of these resolvers a monitor's id list covers, a folded custom entry counting as its row. Ids the list no longer has don't count. */
export function monitoredCount(resolvers: Resolver[], ids: string[]): number {
  return resolvers.filter((r) => monitorIds(r).some((c) => ids.includes(c))).length;
}

/** Scores and short latencies: one decimal under 10, whole numbers above. */
export function score(v: number): string {
  return v < 10 ? v.toFixed(1) : Math.round(v).toString();
}

/** "a", "a and b", "a, b and c". */
export function list(xs: string[]): string {
  return xs.length < 3 ? xs.join(' and ') : `${xs.slice(0, -1).join(', ')} and ${xs.at(-1)}`;
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n.toLocaleString()} ${n === 1 ? one : many}`;
}

/** A border link's verdict in a few words, for places too small for the Peering page's sentences. */
export function borderHeadline(v: BorderPairHistory['verdict']): { text: string; warn: boolean } {
  switch (v.kind) {
    case 'collecting':
      return { text: `Collecting, ${v.hours} of 24 h`, warn: false };
    case 'steady':
      return { text: 'Steady', warn: false };
    case 'interconnect':
      return { text: `Link adds ${ms(v.adds_ms)} at peak`, warn: true };
    case 'own_link':
      return { text: `Your own link adds ${ms(v.adds_ms)} at peak`, warn: true };
  }
}

/** Strip RIPE holder prefixes like "CLOUDFLARENET - Cloudflare, Inc." → "Cloudflare, Inc." */
export function holder(h: string | null | undefined): string {
  if (!h) return '';
  const i = h.indexOf(' - ');
  return i > 0 ? h.slice(i + 3) : h;
}

/** A network by the name it goes by: PeeringDB's when there is one, else the registry's without its prefix. */
export function netName(n: { brand?: string | null; holder?: string | null } | null | undefined): string {
  return n?.brand || holder(n?.holder);
}

/** The time of day: "9:48 PM". */
export const timeOfDay = (ts: number) => new Date(ts).toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });

/** Compact timestamp for lists: "Today 9:48 PM", "Yesterday 3:10 PM", "Oct 6, 9:48 PM". */
export function shortWhen(ts: number | null | undefined): string {
  if (ts == null) return '—';
  const time = timeOfDay(ts);
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ts).setHours(0, 0, 0, 0)) / 86_400_000);
  if (days === 0) return `Today ${time}`;
  if (days === 1) return `Yesterday ${time}`;
  return when(ts);
}

/** A private, loopback, link-local or carrier-NAT address: on this network, not across the internet. */
export const isPrivate = (ip: string) =>
  /^(10\.|127\.|169\.254\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.)/.test(ip) ||
  /^(fe[89ab]|fc|fd|::1$)/i.test(ip);
