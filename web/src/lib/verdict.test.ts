// The UI's scoring functions mirror bench.rs; these port the engine's tests step for step, with the same numbers.

import { describe, it, expect } from 'vitest';
import { CONNECTION_SHARE, CDN_ROUND_TRIPS, HIT_SHARE, PART_WEIGHTS, TESTS, TIMEOUT_COST_MS, WEIGHTS, buildRows, blipNeed, compositeOf, excused, failureCost, listBest, perLookupOf, rank, tiedWith, verdict, winsorMean, type Dist } from './verdict';
import { ms } from './format';
import type { Outcome, RunState, TestKind } from './types';

type Entry = { id: string; provider: string; ms: Partial<Record<TestKind, number[]>>; timeouts?: number; hits?: number | null; cdn?: number | null };

/** A finished run with one UDP target per entry. `ms` is the answered round trips per test (missing test = not run);
 *  `timeouts` adds that many timed-out samples per test; `hits` sets Target.cache_hits; `cdn` sets the resolver's
 *  penalty_ms (undefined = unmapped, and run.cdn stays null when no entry has one). */
function fakeRun(entries: Entry[]): RunState {
  const samples = entries.flatMap((e, t) =>
    TESTS.flatMap((k) => {
      const v = e.ms[k];
      if (!v) return [];
      const ok = v.map((x, i) => ({ t, k, i, us: x * 1000, o: 'ok', at: 0, h: 0 }));
      const to = Array.from({ length: e.timeouts ?? 0 }, (_, j) => ({ t, k, i: v.length + j, us: 0, o: 'timeout', at: 0, h: 0 }));
      return [...ok, ...to];
    }),
  );
  const mapped = entries.filter((e) => e.cdn != null);
  return {
    id: 't',
    config: { tests: TESTS.filter((k) => entries.some((e) => e.ms[k])), transports: ['udp'] },
    resolvers: entries.map((e) => ({ id: e.id, provider: e.provider, variant: '', group: 'public' })),
    targets: entries.map((e, idx) => ({ idx, resolver_id: e.id, provider: e.provider, variant: '', transport: 'udp', intercepted: false, cache_hits: e.hits })),
    samples,
    cdn: mapped.length ? { resolvers: Object.fromEntries(mapped.map((e) => [e.id, { penalty_ms: e.cdn }])) } : null,
    probes: {},
    intel: {},
    notes: [],
    paths: {},
  } as unknown as RunState;
}

/** A Dist as the engine tests set it: only what the scores read. */
function dist(wmean: number | null, o: Partial<Dist> = {}): Dist {
  return { n: 0, sent: 0, timeouts: 0, errors: 0, failures: 0, values: [], p25: null, p50: wmean, p75: null, p95: wmean, sd: 0, min: null, max: null, wmean, jitter: null, limited: false, ...o };
}
const all = (w: number): Record<TestKind, Dist> => ({ cached: dist(w), uncached: dist(w), tld: dist(w) });
const flat = (c: number, u: number, t: number, sent = 0): Record<TestKind, Dist> => ({ cached: dist(c, { sent }), uncached: dist(u, { sent }), tld: dist(t, { sent }) });
const same = (n: number, v: number) => Array.from({ length: n }, () => v);

describe('compositeOf', () => {
  it('mirrors cost_is_the_winsorised_mean_and_cached_weighs_most', () => {
    const score = (d: Record<TestKind, Dist>) => compositeOf(d, TESTS)!;
    expect(Object.values(WEIGHTS).reduce((a, w) => a + w, 0)).toBeCloseTo(1, 9);
    // 29 answers near 15 ms and one of 1830 ms: the straggler counts as four medians, moving the score by under 2 ms.
    const v = [...Array.from({ length: 29 }, (_, i) => 14 + i / 14), 1830];
    const w = winsorMean(v)!;
    expect(w).toBeGreaterThan(14);
    expect(Math.abs(w - 15)).toBeLessThan(2);
    expect(score({ cached: dist(w), uncached: dist(w), tld: dist(w) })).toBeCloseTo(w, 9);
    // Cached answers weigh most, then uncached, then TLD.
    const cachedSlow = score({ ...all(10), cached: dist(20) });
    const uncachedSlow = score({ ...all(10), uncached: dist(20) });
    const tldSlow = score({ ...all(10), tld: dist(20) });
    expect(cachedSlow).toBeGreaterThan(uncachedSlow);
    expect(uncachedSlow).toBeGreaterThan(tldSlow);
    expect(cachedSlow).toBeCloseTo(15, 9);
    expect(uncachedSlow).toBeCloseTo(14, 9);
    expect(tldSlow).toBeCloseTo(11, 9);
    // A test with no answers is left out rather than counted as zero.
    expect(score({ ...all(12), tld: dist(null) })).toBeCloseTo(12, 9);
  });

  it('winsorMean matches the engine', () => {
    const v = [...Array.from({ length: 29 }, (_, i) => i + 1), 1000];
    expect(winsorMean(v)).toBeCloseTo((435 + 62) / 30, 9);
    expect(winsorMean(v)).toBeCloseTo(16.57, 2);
    // Mirrors one_more_slow_answer_moves_the_capped_mean_a_little.
    const at = (slow: number) => winsorMean(Array.from({ length: 30 }, (_, i) => (i < slow ? 200 : 20)).sort((a, b) => a - b))!;
    expect(at(3)).toBeCloseTo(26, 9);
    expect(at(4)).toBeCloseTo(28, 9);
    expect(winsorMean([])).toBeNull();
  });

  it('leaves a limited test out of the score, the timeouts and the answered share', () => {
    const d = { cached: dist(10, { sent: 30, n: 30 }), uncached: dist(10, { sent: 30, n: 30 }), tld: dist(500, { sent: 30, n: 10, timeouts: 20, limited: true }) };
    expect(compositeOf(d, TESTS)).toBeCloseTo(10, 9);
    const run = fakeRun([{ id: 'a', provider: 'A', ms: { cached: same(30, 10), uncached: same(30, 10), tld: same(10, 10) }, timeouts: 0 }]);
    const [open] = buildRows(run);
    expect(open.sent).toBe(70);
    (run.targets[0] as unknown as { stats: unknown }).stats = { tld: { limited: true } };
    const [lim] = buildRows(run);
    expect(lim.dist.tld.limited).toBe(true);
    expect(lim.success).toBe(1);
    expect(lim.sent).toBe(60);
    expect(lim.composite).toBeCloseTo(10, 9);
    const timed = { ...d, tld: { ...d.tld, timeouts: 20 } };
    expect(failureCost({ dist: timed, sent: 60 } as never)).toBe(0);
  });

  it('mirrors timeouts_cost_a_retry_in_the_composite', () => {
    const d = { cached: dist(10, { sent: 100 }), uncached: dist(10, { sent: 100 }), tld: dist(10, { sent: 100 }) };
    expect(compositeOf(d, TESTS)).toBeCloseTo(10, 9);
    // 3 uncached timeouts in 100: 30 ms on each uncached lookup, which is 40% of the mix: 12 ms on average.
    d.uncached.timeouts = 3;
    expect(compositeOf(d, TESTS)).toBeCloseTo(22, 9);
    // The same three on the TLD test, 10% of the mix, cost a quarter as much.
    d.uncached.timeouts = 0;
    d.tld.timeouts = 3;
    expect(compositeOf(d, TESTS)).toBeCloseTo(13, 9);
    // The same through buildRows: one timeout per test among 101 queries.
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: { cached: same(100, 10), uncached: same(100, 10), tld: same(100, 10) }, timeouts: 1 },
      { id: 'b', provider: 'B', ms: { cached: same(100, 10), uncached: same(100, 10), tld: same(100, 10) } },
    ]);
    const [a, b] = buildRows(run);
    // One timeout in each test's 101 queries: the weights sum to 1, so the cost is one in 101 of a second.
    expect(failureCost(a)).toBeCloseTo(TIMEOUT_COST_MS / 101, 9);
    expect(a.composite).toBeCloseTo(10 + failureCost(a), 9);
    expect(failureCost(b)).toBe(0);
  });
});

describe('compositeOf parts', () => {
  const cache = (d: Record<TestKind, Dist>, tests: TestKind[] = TESTS) => compositeOf(d, tests, PART_WEIGHTS.cache)!;
  const fresh = (d: Record<TestKind, Dist>, tests: TestKind[] = TESTS) => compositeOf(d, tests, PART_WEIGHTS.fresh)!;

  it('splits the speed score into a cache half and a fresh half whose mean is the full score', () => {
    const d = flat(10, 20, 30);
    expect(cache(d)).toBeCloseTo(10, 9);
    expect(fresh(d)).toBeCloseTo(22, 9);
    expect(compositeOf(d, TESTS)).toBeCloseTo(16, 9);
    expect(compositeOf(d, TESTS)).toBeCloseTo((cache(d) + fresh(d)) / 2, 9);
  });

  it('charges each part only the failures of its own tests', () => {
    const d = flat(10, 20, 30, 10);
    d.cached.timeouts = 1;
    expect(cache(d)).toBeCloseTo(10 + 100, 9);
    expect(fresh(d)).toBeCloseTo(22, 9);
    // One cached timeout in 10 is 100 ms on each cached lookup, half the mix: 50 ms.
    expect(compositeOf(d, TESTS)).toBeCloseTo(16 + 50, 9);
    // A limited TLD leaves the fresh part as the uncached figure alone.
    d.tld.limited = true;
    expect(fresh(d)).toBeCloseTo(20, 9);
  });

  it('leaves a part out when none of its tests ran', () => {
    expect(fresh(flat(10, 20, 30), ['cached'])).toBeNull();
    expect(cache(flat(10, 20, 30), ['uncached'])).toBeNull();
  });
});

/** A finished run from raw samples: one UDP target per entry of `ids` (repeat an id for more transports of one resolver). */
function sampleRun(ids: string[], samples: { t: number; i: number; o: Outcome; at: number; us?: number }[]): RunState {
  return {
    id: 't',
    config: { tests: ['cached'], transports: ['udp'] },
    resolvers: [...new Set(ids)].map((id) => ({ id, provider: id, variant: '', group: 'public' })),
    targets: ids.map((id, idx) => ({ idx, resolver_id: id, provider: id, variant: '', transport: 'udp', intercepted: false })),
    samples: samples.map((x) => ({ k: 'cached', us: x.o === 'ok' ? 10_000 : 0, h: 0, ...x })),
    cdn: null,
    probes: {},
    intel: {},
    notes: [],
    paths: {},
  } as unknown as RunState;
}
/** 29 answers then one timeout at `at`, for target `t`. */
const blipped = (t: number, at: number) => [
  ...Array.from({ length: 29 }, (_, i) => ({ t, i, o: 'ok' as Outcome, at: i * 10 })),
  { t, i: 29, o: 'timeout' as Outcome, at },
];

describe('failed answers and blips', () => {
  it('mirrors failed_answers_cost_like_timeouts', () => {
    const build = (bad: Outcome) =>
      buildRows(sampleRun(['a'], Array.from({ length: 30 }, (_, i) => ({ t: 0, i, o: i < 27 ? ('ok' as Outcome) : bad, at: i * 20 }))))[0];
    const refused = build('refused');
    expect(refused.dist.cached.failures).toBe(3);
    expect(refused.composite).toBeCloseTo(refused.dist.cached.wmean! + 100, 0);
    const blocked = build('blocked');
    expect(blocked.dist.cached.failures).toBe(0);
    expect(blocked.dist.cached.errors).toBe(3);
    expect(blocked.composite).toBeCloseTo(blocked.dist.cached.wmean!, 0);
    expect(blocked.success).toBeCloseTo(0.9, 9);
  });

  it('mirrors a_blip_across_resolvers_is_excused', () => {
    const three = sampleRun(['a', 'b', 'c'], [...blipped(0, 5000), ...blipped(1, 5300), ...blipped(2, 5900)]);
    const ex = excused(three);
    expect([...ex].sort((x, y) => x - y)).toEqual([29, 59, 89]);
    for (const row of buildRows(three)) {
      expect(row.dist.cached.sent).toBe(29);
      expect(row.dist.cached.timeouts).toBe(0);
      expect(failureCost(row)).toBe(0);
    }
    // Two resolvers in the bucket and the third elsewhere: nothing excused.
    expect(excused(sampleRun(['a', 'b', 'c'], [...blipped(0, 5000), ...blipped(1, 5300), ...blipped(2, 9000)])).size).toBe(0);
    // Four transports of one resolver failing together are one resolver's limit, not a blip.
    const four = sampleRun(['a', 'a', 'a', 'a'], [0, 1, 2, 3].flatMap((t) => blipped(t, 5000 + t * 100)));
    expect(excused(four).size).toBe(0);
  });

  it('mirrors the_blip_bar_scales_with_the_resolvers_measuring', () => {
    // `n` resolvers each answer 5 queries; the first `failing` of them also time out inside one bucket.
    const count = (n: number, failing: number) => {
      const samples = Array.from({ length: n }, (_, t) => [
        ...Array.from({ length: 5 }, (_, i) => ({ t, i, o: 'ok' as Outcome, at: i * 10 })),
        ...(t < failing ? [{ t, i: 5, o: 'timeout' as Outcome, at: 5000 + t * 100 }] : []),
      ]).flat();
      return excused(sampleRun(Array.from({ length: n }, (_, i) => `r${i}`), samples)).size;
    };
    expect([4, 6, 7, 12].map(blipNeed)).toEqual([3, 3, 4, 6]);
    expect(count(4, 3)).toBe(3);
    expect(count(6, 3)).toBe(3);
    expect(count(12, 3)).toBe(0);
    expect(count(12, 5)).toBe(0);
    expect(count(12, 6)).toBe(6);
  });

  it('mirrors a_neterr_streak_is_a_tld_stall', () => {
    // The engine marks it limited; here the flag arrives on the dist, and the score leaves the test out.
    const d = { cached: dist(15, { sent: 30 }), uncached: dist(15, { sent: 30 }), tld: dist(15, { sent: 30, n: 10, errors: 20, failures: 20, limited: true }) };
    expect(compositeOf(d, TESTS)).toBeCloseTo(15, 9);
    expect(failureCost({ dist: d, sent: 90 } as never)).toBe(0);
  });
});

describe('perLookupOf', () => {
  const lab = HIT_SHARE.lab;
  const per = (d: Record<TestKind, Dist>, hits: number | null, cdn: number | null, share: number, tests: TestKind[] = TESTS) => perLookupOf(d, tests, hits, cdn, share)!;

  it('follows the mix, the hit rate and the CDN', () => {
    const base = flat(15, 25, 35);
    const miss = (0.4 * 25 + 0.1 * 35) / 0.5;
    // 1. The Lab mix is the speed score.
    expect(per(base, null, null, lab)).toBeCloseTo(compositeOf(base, TESTS)!, 9);
    // 2. A home network answers more from cache, and cached is the fastest.
    const home = per(base, null, null, HIT_SHARE.home);
    expect(home).toBeCloseTo(0.8 * 15 + 0.2 * miss, 9);
    expect(home).toBeLessThan(per(base, null, null, lab));
    // 3. Cache-hit correction.
    expect(per(flat(20, 25, 25), 0.6, null, 1)).toBeCloseTo((20 - 0.4 * 25) / 0.6, 6);
    expect(per(flat(20, 10, 10), 0.6, null, 1)).toBeCloseTo(20, 9);
    for (const r of [0, 1]) expect(per(flat(20, 25, 25), r, null, 1)).toBeCloseTo(20, 9);
    // 4. The CDN term.
    expect(per(base, null, 8, lab) - per(base, null, null, lab)).toBeCloseTo(CDN_ROUND_TRIPS * 8 * CONNECTION_SHARE, 9);
    expect(CDN_ROUND_TRIPS * 8 * CONNECTION_SHARE).toBeCloseTo(12, 9);
    // 5. Timeouts, weighted as their lookups are at the mix: 3 TLD timeouts in 30 are 100 ms on each TLD lookup, 10% of the Lab mix.
    const slow = flat(15, 25, 35, 30);
    slow.tld.timeouts = 3;
    expect(per(slow, null, null, lab)).toBeCloseTo(per(flat(15, 25, 35, 30), null, null, lab) + (0.1 * TIMEOUT_COST_MS * 3) / 30, 9);
    // 6. Missing tests.
    expect(per({ cached: dist(null), uncached: dist(null), tld: dist(35) }, null, null, lab)).toBeCloseTo(35, 9);
    expect(perLookupOf(all(NaN), [], null, null, lab)).toBeNull();
    expect(perLookupOf({ cached: dist(null), uncached: dist(null), tld: dist(null) }, TESTS, null, null, lab)).toBeNull();
    // 7. Cached only, with a hit rate: nothing to correct it with.
    const cachedOnly = { cached: dist(20), uncached: dist(null), tld: dist(null) };
    expect(per(cachedOnly, 0.6, null, lab)).toBeCloseTo(20, 9);
    // 8. A test in the dist but not in the config is ignored.
    const withTld = flat(15, 25, 99);
    expect(per(withTld, 0.6, 2, HIT_SHARE.home, ['cached', 'uncached'])).toBeCloseTo(per(flat(15, 25, 35), 0.6, 2, HIT_SHARE.home, ['cached', 'uncached']), 9);
    expect(per(withTld, 0.6, 2, HIT_SHARE.home, ['cached', 'uncached'])).not.toBeCloseTo(per(withTld, 0.6, 2, HIT_SHARE.home), 3);
  });
});

describe('buildRows', () => {
  it('fills perLookup and cdnTerm', () => {
    const v = { cached: same(30, 15), uncached: same(30, 25), tld: same(30, 35) };
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: v, hits: 0.6, cdn: 8 },
      { id: 'b', provider: 'B', ms: v },
    ]);
    const rows = buildRows(run);
    expect(rows.map((r) => r.cdnTerm)).toEqual([12, null]);
    expect(rows[0].perLookup).toBe(perLookupOf(rows[0].dist, TESTS, 0.6, 8, HIT_SHARE.home));
    expect(rows[1].perLookup).toBe(perLookupOf(rows[1].dist, TESTS, null, null, HIT_SHARE.home));
    // At the Lab mix with no hit rate and no CDN, per lookup is the speed score.
    for (const r of buildRows(fakeRun([{ id: 'b', provider: 'B', ms: v, timeouts: 2 }]), [], HIT_SHARE.lab)) {
      expect(r.perLookup).toBeCloseTo(r.composite!, 9);
    }
  });

  it('measures uncached jitter within each zone', () => {
    // Two zones 40 ms apart, each varying by the same 2 ms: rounds alternate between them.
    const uncached = Array.from({ length: 20 }, (_, i) => (i % 2 ? 60 : 20) + (i >> 1) % 3);
    const run = fakeRun([{ id: 'a', provider: 'A', ms: { cached: [10, 11, 12, 13, 14], uncached } }]);
    const pooled = buildRows(run)[0].dist;
    expect(pooled.uncached.jitter).toBeGreaterThan(30);
    expect(pooled.cached.jitter).toBe(2);
    const zoned = buildRows({ ...run, zones: ['a.example', 'b.example'] })[0].dist;
    expect(zoned.uncached.jitter).toBeCloseTo(1.75, 9);
    expect(zoned.cached.jitter).toBe(2);
  });
});

describe('tiedWith', () => {
  // Round trips that wander by a few ms around a centre, the same pattern for each target, a few rounds apart.
  const wobble = [0.0, 3.1, -2.4, 5.6, -1.2, 0.8, 7.9, -3.3, 2.2, -0.6];
  const around = (centre: number, t = 0) => Array.from({ length: 60 }, (_, i) => centre + wobble[(i + 3 * t) % 10]);
  const pair = (a: number[], b: number[]) => {
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: { cached: a } },
      { id: 'b', provider: 'B', ms: { cached: b } },
    ]);
    return { run, rows: buildRows(run) };
  };
  const perLookup = (d: Record<TestKind, Dist>, tests: TestKind[], row: { target: { cache_hits?: number | null }; cdn: number | null }) =>
    perLookupOf(d, tests, row.target.cache_hits ?? null, row.cdn, HIT_SHARE.home);

  it('mirrors close_scores_are_tied_and_clear_gaps_are_not, for both scorers', () => {
    for (const score of [undefined, perLookup]) {
      const close = pair(around(20), around(20.4, 1));
      expect(tiedWith(close.run, close.rows[0], close.rows[1], score)).toBe(true);
      const far = pair(around(20), around(30, 1));
      expect(tiedWith(far.run, far.rows[0], far.rows[1], score)).toBe(false);
      // Nothing to redraw is no tie either.
      const none = pair([], []);
      expect(tiedWith(none.run, none.rows[0], none.rows[1], score)).toBe(false);
    }
  });
});

describe('tiedWith: paired rounds, every runner-up, engine cross-check', () => {
  const wobble = [0.0, 3.1, -2.4, 5.6, -1.2, 0.8, 7.9, -3.3, 2.2, -0.6];
  const around = (centre: number, t: number) => Array.from({ length: 60 }, (_, i) => centre + wobble[(i + 3 * t) % 10]);
  const run3 = (centres: number[]) => {
    const run = fakeRun(centres.map((c, t) => ({ id: 'abc'[t], provider: 'ABC'[t], ms: { cached: around(c, t) } })));
    return { run, rows: buildRows(run) };
  };

  it('mirrors tied_is_judged_on_the_same_rounds', () => {
    // A shared wobble of 0 or 40 ms swamps B's constant 1 ms lag. Drawn on their own, A and B would look tied;
    // drawn from the same rounds, B is behind in every round, so it is not tied.
    const at = (t: number) => Array.from({ length: 60 }, (_, i) => 20 + (i % 2 === 0 ? 0 : 40) + t);
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: { cached: at(0) } },
      { id: 'b', provider: 'B', ms: { cached: at(1) } },
    ]);
    const rows = buildRows(run);
    expect(tiedWith(run, rows[0], rows[1])).toBe(false);
  });

  it('mirrors every_close_runner_up_is_named: three within noise are all named', () => {
    const { run, rows } = run3([20, 20.4, 20.8]);
    expect(tiedWith(run, rows[0], rows[1])).toBe(true);
    expect(tiedWith(run, rows[0], rows[2])).toBe(true);
    const v = verdict(run, rows);
    expect(v.sentence).toBe('A, B and C are tied for fastest from this network.');
    expect(v.picks[0].evidence).toContain(', tied with B and C: ');
  });

  it('names two when the third is clearly slower', () => {
    const { run, rows } = run3([20, 20.4, 30]);
    const v = verdict(run, rows);
    expect(v.sentence).toBe('A and B are tied for fastest from this network.');
    expect(v.picks[0].evidence).toContain(', tied with B: ');
    expect(v.picks[0].evidence).not.toContain('C');
  });

  it('names nobody when the runner-up is clearly behind', () => {
    const { run, rows } = run3([20, 30, 40]);
    const v = verdict(run, rows);
    expect(v.sentence).toBe('A answers fastest from this network.');
  });

  it('mirrors tied_answers_match_the_ui_for_the_same_run', () => {
    const answers = [0.4, 0.8, 1.2, 1.6, 2.0, 3.0].map((gap) => {
      const run = fakeRun([
        { id: 'a', provider: 'A', ms: { cached: around(20, 0) } },
        { id: 'b', provider: 'B', ms: { cached: around(20 + gap, 1) } },
      ]);
      const rows = buildRows(run);
      return tiedWith(run, rows[0], rows[1]);
    });
    expect(answers).toEqual([true, true, false, false, false, false]);
  });
});

describe('tiedWith: fresh part', () => {
  const wobble = [0.0, 3.1, -2.4, 5.6, -1.2, 0.8, 7.9, -3.3, 2.2, -0.6];
  const around = (centre: number, t = 0) => Array.from({ length: 60 }, (_, i) => centre + wobble[(i + 3 * t) % 10]);
  const pair = (a: number[], b: number[]) => {
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: { uncached: a, tld: a } },
      { id: 'b', provider: 'B', ms: { uncached: b, tld: b } },
    ]);
    return { run, rows: buildRows(run) };
  };
  const fresh = (d: Record<TestKind, Dist>, tests: TestKind[]) => compositeOf(d, tests, PART_WEIGHTS.fresh);

  it('ties close scores and not clear gaps', () => {
    const close = pair(around(20), around(20.4, 1));
    expect(tiedWith(close.run, close.rows[0], close.rows[1], fresh)).toBe(true);
    const far = pair(around(20), around(30, 1));
    expect(tiedWith(far.run, far.rows[0], far.rows[1], fresh)).toBe(false);
  });
});

describe('verdict: cache and fresh-lookup picks', () => {
  const entries = () => [
    { id: 'a', provider: 'A', ms: { cached: same(30, 5), uncached: same(30, 40), tld: same(30, 40) } },
    { id: 'b', provider: 'B', ms: { cached: same(30, 20), uncached: same(30, 15), tld: same(30, 15) } },
  ];
  const run = () => fakeRun(entries());

  it('names the cache leader and the fresh-lookup leader right after Fastest answers', () => {
    const r = run();
    const v = verdict(r, buildRows(r));
    expect(v.picks.slice(0, 3).map((p) => p.goal)).toEqual(['Fastest answers', 'Fastest cache', 'Fastest fresh lookups']);
    const [, cache, fresh] = v.picks;
    expect(cache.name).toBe('A');
    expect(cache.evidence).toBe(`${ms(5)} on cached answers, ${ms(15)} ahead of B`);
    expect(fresh.name).toBe('B');
    expect(fresh.evidence).toBe(`${ms(15)} on fresh lookups (uncached and TLD), ${ms(25)} ahead of A`);
  });

  it('never picks a forwarder, however fast its cache', () => {
    const r = fakeRun([
      { id: 'f', provider: 'F', ms: { cached: same(30, 1), uncached: same(30, 60), tld: same(30, 60) } },
      ...run().resolvers.map((x, i) => ({ id: x.id, provider: x.provider, ms: i ? { cached: same(30, 20), uncached: same(30, 15), tld: same(30, 15) } : { cached: same(30, 5), uncached: same(30, 40), tld: same(30, 40) } })),
    ]);
    Object.assign(r.resolvers[0], { group: 'system', forwarder: 'dnsmasq' });
    const v = verdict(r, buildRows(r));
    expect(v.picks.find((p) => p.goal === 'Fastest cache')!.name).toBe('A');
  });

  it('holds a forwarder you added by hand to the same rule', () => {
    const r = fakeRun([{ id: 'f', provider: 'F', ms: { cached: same(30, 1), uncached: same(30, 20), tld: same(30, 20) } }, ...entries()]);
    Object.assign(r.resolvers[0], { group: 'custom', forwarder: 'your default gateway' });
    const rows = buildRows(r);
    expect(rows.find((x) => x.target.resolver_id === 'f')!.baseline).toBe(true);
    expect(verdict(r, rows).best!.target.resolver_id).toBe('b');
  });
});

describe('verdict: the resolver you already use', () => {
  const others = [
    { id: 'a', provider: 'A', ms: { cached: same(30, 5), uncached: same(30, 40), tld: same(30, 40) } },
    { id: 'b', provider: 'B', ms: { cached: same(30, 20), uncached: same(30, 15), tld: same(30, 15) } },
  ];
  const withOwn = (cached: number, fresh: number, forwarder?: string) => {
    const r = fakeRun([{ id: 's', provider: 'S', ms: { cached: same(30, cached), uncached: same(30, fresh), tld: same(30, fresh) } }, ...others]);
    Object.assign(r.resolvers[0], { group: 'system', forwarder });
    return verdict(r, buildRows(r));
  };

  it('names the system resolver the winner and says nothing needs changing', () => {
    const v = withOwn(2, 4);
    expect(v.best!.target.resolver_id).toBe('s');
    expect(v.sentence).toBe('S answers fastest from this network, and you already use it: nothing to change.');
    for (const p of v.picks.slice(0, 3)) {
      expect(p.name).toBe('S');
      expect(p.note.startsWith('already yours, ')).toBe(true);
      expect(p.evidence.startsWith('already your resolver, no change needed; ')).toBe(true);
    }
    expect(v.caveats).toEqual([]);
  });

  it('says there is nothing to gain when the system resolver is level with the fastest', () => {
    const v = withOwn(20, 15);
    expect(v.sentence).toBe('S and B are tied for fastest from this network.');
    expect(v.detail).toContain('S is the resolver you already use, so there is nothing to gain by changing.');
  });

  it('judges a saved run by the forwarders it recorded, not by what that address is today', () => {
    const r = fakeRun([{ id: 's', provider: 'S', ms: { cached: same(30, 2), uncached: same(30, 4), tld: same(30, 4) } }, ...others]);
    Object.assign(r.resolvers[0], { group: 'system', ipv4: ['192.168.1.1'], ipv6: [] });
    Object.assign(r.targets[0], { ip: '192.168.1.1' });
    const today = [{ ...r.resolvers[0], forwarder: 'dnsmasq' }];
    expect(verdict(r, buildRows(r, today)).best!.target.resolver_id).toBe('b');
    r.forwarders_checked = true;
    expect(verdict(r, buildRows(r, today)).best!.target.resolver_id).toBe('s');
  });

  it('treats a hand-added gateway in a run made before detection as the forwarder it is today', () => {
    const r = fakeRun([{ id: 's', provider: 'S', ms: { cached: same(30, 2), uncached: same(30, 4), tld: same(30, 4) } }, ...others]);
    Object.assign(r.resolvers[0], { group: 'custom', ipv4: ['192.168.1.1'], ipv6: [] });
    Object.assign(r.targets[0], { ip: '192.168.1.1' });
    expect(verdict(r, buildRows(r, [])).best!.target.resolver_id).toBe('s');
    const today = [{ ...r.resolvers[0], forwarder: 'your default gateway' }];
    expect(verdict(r, buildRows(r, today)).best!.target.resolver_id).toBe('b');
  });

  it('gives the run list the pick the run’s own verdict names', () => {
    const r = fakeRun([{ id: 's', provider: 'S', ms: { cached: same(30, 2), uncached: same(30, 4), tld: same(30, 4) } }, ...others]);
    Object.assign(r.resolvers[0], { group: 'custom', ipv4: ['192.168.1.1'], ipv6: [] });
    Object.assign(r.targets[0], { ip: '192.168.1.1' });
    const today = [{ ...r.resolvers[0], forwarder: 'your default gateway' }];
    const best = listBest(r, today)!;
    const v = verdict(r, buildRows(r, today));
    expect(best.resolver_id).toBe('b');
    expect(best.composite_ms).toBe(v.best!.composite);
    expect(best.tied_with).toBe(v.tied.length ? v.tied.map((t) => t.target.provider).join(' or ') : null);
  });

  it('leaves the wording alone when another resolver is faster', () => {
    const v = withOwn(30, 50);
    expect(v.sentence).toBe('B answers fastest from this network.');
    expect(v.picks[0].note.startsWith('already yours')).toBe(false);
  });

  it('says a forwarder’s upstream is ahead when it beats every pick on fresh lookups, and still names the picks', () => {
    const v = withOwn(1, 10, 'dnsmasq');
    expect(v.best!.target.resolver_id).toBe('b');
    expect(v.picks[0].name).toBe('B');
    expect(v.sentence).toBe('S’s upstream answers fresh lookups faster than any resolver tested. B is the fastest alternative.');
    expect(v.caveats).toHaveLength(1);
    expect(v.caveats[0]).toContain(`scored ${ms(10)} through it and ${ms(15)} straight from B`);
  });

  it('keeps a forwarder a plain reference line when its fresh lookups are no faster', () => {
    const v = withOwn(1, 16, 'dnsmasq');
    expect(v.sentence).toBe('B answers fastest from this network.');
    expect(v.caveats).toHaveLength(1);
    expect(v.caveats[0]).toContain('S scores faster than B, but it is a forwarder on your network (dnsmasq)');
  });
});

describe('verdict: Best from here', () => {
  const all30 = (x: number) => ({ cached: same(30, x), uncached: same(30, x), tld: same(30, x) });
  const abc = (cdnA: number | undefined, cdnB?: number, cdnC?: number) =>
    fakeRun([
      { id: 'a', provider: 'A', ms: all30(15), cdn: cdnA },
      { id: 'b', provider: 'B', ms: all30(18), cdn: cdnB },
      { id: 'c', provider: 'C', ms: all30(40), cdn: cdnC },
    ]);
  const from = (run: RunState, share = HIT_SHARE.home) => {
    const v = verdict(run, buildRows(run, [], share), share);
    return { v, pick: v.picks[v.picks.length - 1] };
  };

  it('weighs the CDN term, so the fastest answers are not always the best from here', () => {
    const run = abc(10, 1, 0);
    const rows = buildRows(run);
    const { v, pick } = from(run);
    expect(v.best!.target.provider).toBe('A');
    expect(pick.goal).toBe('Best from here');
    expect(pick.name).toBe('B');
    expect(pick.verified).toBe(true);
    expect(rows[0].perLookup).toBeCloseTo(30, 9);
    expect(rows[1].perLookup).toBeCloseTo(19.5, 9);
    expect(pick.evidence.startsWith(ms(rows[1].perLookup))).toBe(true);
    expect(pick.evidence).toContain('per lookup at the Home mix');
    expect(pick.evidence).toContain('ahead of A');
    expect(pick.evidence).not.toContain('no CDN term');
    expect(pick.parts).toEqual([
      ['Cache hit', '18.0 ms'],
      ['Fresh lookup', '18.0 ms'],
      ['Mix', '80% cached'],
      ['CDN edges', '+1.50 ms'],
    ]);
  });

  it('says level when the figures differ by less than 0.05 ms', () => {
    expect(from(abc(3, 1, 0)).pick.evidence).toContain('level with');
  });

  it('says so when no resolver has a CDN term', () => {
    const run = abc(undefined);
    expect(run.cdn).toBeNull();
    expect(buildRows(run).every((r) => r.cdnTerm == null)).toBe(true);
    expect(from(run).pick.evidence.endsWith('(no CDN term)')).toBe(true);
  });

  it('names the next provider, not another resolver of the same one', () => {
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: all30(15) },
      { id: 'a2', provider: 'A', ms: all30(16) },
      { id: 'b', provider: 'B', ms: all30(18) },
    ]);
    const { pick } = from(run);
    expect(pick.name).toBe('A');
    expect(pick.evidence).toContain('ahead of B');
  });

  it('follows the chosen mix without moving the fastest pick', () => {
    const run = abc(10, 1, 0);
    const home = from(run);
    const lab = from(run, HIT_SHARE.lab);
    expect(lab.pick.evidence).toContain('Lab mix');
    expect(lab.v.best!.target.idx).toBe(home.v.best!.target.idx);
    expect(lab.v.sentence).toBe(home.v.sentence);
  });
});

describe('verdict: Best protection', () => {
  const all30 = (x: number) => ({ cached: same(30, x), uncached: same(30, x), tld: same(30, x) });
  const entries = [
    { id: 'a', provider: 'A', ms: all30(15) },
    { id: 'b', provider: 'B', ms: all30(18) },
    { id: 'c', provider: 'C', ms: all30(20) },
  ];
  /** Probe results as the engine reports them: a pass or fail per check, DNSSEC and rebinding as presence. */
  type Held = { malware?: boolean; phishing?: boolean; dnssec?: boolean; rebind?: boolean };
  const probe = (h: Held) => ({
    checks: [
      ...(h.malware == null ? [] : [{ key: 'filter_malware', status: h.malware ? 'pass' : 'fail', value: '', present: h.malware }]),
      ...(h.phishing == null ? [] : [{ key: 'filter_phishing', status: h.phishing ? 'pass' : 'fail', value: '', present: h.phishing }]),
      ...(h.dnssec == null ? [] : [{ key: 'dnssec', status: h.dnssec ? 'pass' : 'fail', value: '', present: h.dnssec }]),
      ...(h.rebind == null ? [] : [{ key: 'rebind', status: 'info', value: '', present: h.rebind }]),
    ],
    filtering: h.malware ? { malware: { samples: [{ domain: 'malware.wicar.org', blocked: true }] } } : {},
  });
  const cat = (blocked: number, tested: number) => ({ blocked, tested, samples: [], source: '' });
  const live = (m: [number, number], p: [number, number]) => ({ categories: { malware: cat(...m), phishing: cat(...p) } });
  const withProbes = (probes: Record<string, Held>, liveByResolver?: Record<string, ReturnType<typeof live>>, own?: string) => {
    const run = fakeRun(entries);
    run.probes = Object.fromEntries(Object.entries(probes).map(([id, h]) => [id, probe(h)])) as unknown as RunState['probes'];
    if (liveByResolver) run.live = liveByResolver as unknown as RunState['live'];
    if (own) run.resolvers.find((r) => r.id === own)!.group = 'system';
    return run;
  };
  const pick = (run: RunState) => verdict(run, buildRows(run, [], HIT_SHARE.home), HIT_SHARE.home).picks.find((p) => p.goal === 'Best protection');

  describe('with the live threat test', () => {
    it('picks the resolver that blocked the larger share, and draws the share strip winner first', () => {
      const run = withProbes(
        { a: { dnssec: true }, b: { dnssec: true }, c: { dnssec: true } },
        { a: live([10, 20], [5, 20]), b: live([18, 20], [15, 20]), c: live([2, 20], [0, 20]) },
      );
      const p = pick(run)!;
      expect(p.resolverId).toBe('b');
      expect(p.figure).toBe('blocked 33 of 40');
      expect(p.note).toBe('live malware 18 of 20, phishing 15 of 20, DNSSEC');
      expect(p.evidence).toContain("today's URLhaus and ThreatView feeds; next best A 15 of 40");
      expect(p.graph).toEqual({
        kind: 'share',
        cands: [
          { name: 'B', blocked: 33, tested: 40 },
          { name: 'A', blocked: 15, tested: 40 },
          { name: 'C', blocked: 2, tested: 40 },
        ],
      });
    });

    it('ranks on live results even when test names would say otherwise', () => {
      const run = withProbes(
        { a: { malware: true, phishing: true, dnssec: true, rebind: true }, b: { malware: false, dnssec: true } },
        { a: live([1, 20], [0, 20]), b: live([15, 20], [10, 20]) },
      );
      expect(pick(run)!.resolverId).toBe('b');
    });

    it('names no pick when nothing blocked a live threat', () => {
      const run = withProbes({ a: { dnssec: true }, b: { dnssec: true } }, { a: live([0, 20], [0, 20]), b: live([0, 20], [0, 20]) });
      expect(pick(run)).toBeUndefined();
    });

    it('leaves out a resolver that fails DNSSEC', () => {
      const run = withProbes(
        { a: { dnssec: false }, b: { dnssec: true } },
        { a: live([20, 20], [20, 20]), b: live([10, 20], [10, 20]) },
      );
      const p = pick(run)!;
      expect(p.resolverId).toBe('b');
      expect((p.graph as { cands: unknown[] }).cands).toHaveLength(1);
    });

    it('gives a tie to the faster cached answers, even over your own resolver', () => {
      const tie = { a: live([10, 20], [10, 20]), b: live([10, 20], [10, 20]) };
      expect(pick(withProbes({ a: { dnssec: true }, b: { dnssec: true } }, tie, 'b'))!.resolverId).toBe('a');
      const p = pick(withProbes({ a: { dnssec: true }, b: { dnssec: true } }, tie, 'a'))!;
      expect(p.resolverId).toBe('a');
      expect(p.evidence).toContain('already your resolver, no change needed');
    });
  });

  describe('without live data', () => {
    it('picks the resolver holding the most protections, and draws the protections grid', () => {
      const run = withProbes({
        a: { malware: true, phishing: false, dnssec: true, rebind: false },
        b: { malware: true, phishing: true, dnssec: true, rebind: true },
        c: { malware: false, dnssec: true },
      });
      const p = pick(run)!;
      expect(p.resolverId).toBe('b');
      expect(p.figure).toBe('4 of 4 held');
      expect(p.note).toBe('DNSSEC, rebinding protection; test names');
      expect(p.evidence).toContain('Test names show blocking is on, not how much it catches');
      expect(p.graph).toEqual({
        kind: 'checks',
        rows: ['Malware', 'Phishing', 'DNSSEC', 'Rebinding'],
        cols: [
          { name: 'B', on: [true, true, true, true], win: true },
          { name: 'A', on: [true, false, true, false], win: false },
          { name: 'C', on: [false, false, true, false], win: false },
        ],
      });
    });

    it('lets a resolver holding more beat a faster one, and the faster cached answers win a tie', () => {
      const probes = {
        a: { malware: true, phishing: false, dnssec: true },
        b: { malware: true, phishing: true, dnssec: true },
      };
      expect(pick(withProbes(probes, undefined, 'a'))!.resolverId).toBe('b');
      expect(pick(withProbes({ ...probes, b: probes.a }, undefined, 'b'))!.resolverId).toBe('a');
    });

    it('needs malware blocking and DNSSEC to name a pick', () => {
      const run = withProbes({ a: { malware: true, dnssec: false }, b: { malware: false, dnssec: true } });
      expect(pick(run)).toBeUndefined();
    });

    it('counts the protections the pick holds', () => {
      expect(pick(withProbes({ a: { malware: true, phishing: false, dnssec: true } }))!.figure).toBe('2 of 4 held');
    });
  });
});

describe('verdict: nothing to recommend', () => {
  const run = fakeRun([
    { id: 'a', provider: 'A', ms: { cached: same(20, 1) } },
    { id: 'b', provider: 'B', ms: { cached: [] }, timeouts: 20 },
  ]);

  it('blames the resolvers when one of them failed by itself', () => {
    run.targets[0].intercepted = true;
    run.targets[1].intercepted = false;
    const v = verdict(run, buildRows(run));
    expect(v.sentence).toBe('No resolver answered reliably enough to recommend.');
    expect(v.detail).toContain('or was intercepted');
  });

  it('blames the network when it answered for every one', () => {
    for (const t of run.targets) t.intercepted = true;
    expect(verdict(run, buildRows(run)).sentence).toBe('Your network answered for every resolver, so there is none to recommend.');
  });
});

describe('rank: tiers mirror ranked() in bench.rs', () => {
  it('sorts an all-timeout row below an intercepted one, and a dropped target with the unreliable', () => {
    const run = fakeRun([
      { id: 'a', provider: 'A', ms: { cached: same(20, 10) } },
      { id: 'b', provider: 'B', ms: { cached: same(20, 5) } },
      { id: 'c', provider: 'C', ms: { cached: same(20, 6) } },
      { id: 'd', provider: 'D', ms: { cached: [] }, timeouts: 20 },
    ]);
    run.targets[1].intercepted = true;
    run.targets[2].state = 'dropped';
    const rows = buildRows(run);
    expect(rows[3].measured && rows[3].composite == null).toBe(true);
    expect(rows[2].eligible).toBe(false);
    expect(rank(rows).map((r) => r.target.resolver_id)).toEqual(['a', 'c', 'b', 'd']);
  });
});

describe('verdict: Steadiest', () => {
  it('takes the least spread among reliable resolvers, not the most answered', () => {
    const swing = Array.from({ length: 100 }, (_, i) => (i % 2 ? 10 : 40));
    const r = fakeRun([
      { id: 'a', provider: 'A', ms: { cached: swing, uncached: swing, tld: swing } },
      { id: 'b', provider: 'B', ms: { cached: same(100, 20), uncached: same(100, 20), tld: same(100, 20) }, timeouts: 1 },
    ]);
    const steady = verdict(r, buildRows(r)).picks.find((p) => p.goal === 'Steadiest')!;
    expect(steady.name).toBe('B');
  });
});

describe('verdict: one resolver', () => {
  it('says there is nothing to compare rather than calling it fastest', () => {
    const r = fakeRun([{ id: 'a', provider: 'A', ms: { cached: same(30, 10), uncached: same(30, 20), tld: same(30, 20) } }]);
    expect(verdict(r, buildRows(r)).sentence).toBe('A is the only resolver that answered reliably, so there is nothing to compare it with.');
  });
});
