<script lang="ts">
  import { untrack } from 'svelte';
  import { app } from '../lib/store.svelte';
  import { mobile, openSettings } from '../lib/api';
  import { status, stateLabel, stateGlyph, localNote } from '../lib/status.svelte';
  import { RESOLVER_INTERVAL_MIN, RETENTION_DAYS, resolverMonitor } from '../lib/monitor.svelte';
  import type { MonitorHist } from '../lib/types';
  import { cellClass, gapCause, outageEnd, ownSuccess, seenAs, stopped } from '../lib/attribution';
  import type { OverTimeCell, OverTimeGap, OverTimeMark, OverTimeOutage, OverTimeSeries } from '../lib/overtime';
  import { ago, day, documented, list, monitorIds, monitoredCount, ms, pct, plural, resolverName, when } from '../lib/format';
  import Glyph from '../components/Glyph.svelte';
  import Icon from '../components/Icon.svelte';
  import Toolbar from '../components/Toolbar.svelte';
  import Info from '../components/Info.svelte';
  import Picks from '../components/Picks.svelte';
  import ResolverChips from '../components/ResolverChips.svelte';
  import OverTime from '../components/OverTime.svelte';

  const RANGES: [number, string, string][] = [
    [24, '24 h', 'the last 24 hours'],
    [72, '3 d', 'the last 3 days'],
    [168, '7 d', 'the last 7 days'],
    [720, '30 d', 'the last 30 days'],
  ];

  let hours = $state(72);
  let refreshing = $state(false);
  let cursor = $state<number | null>(null);

  const mon = resolverMonitor({
    query: () => `hours=${hours}`,
    saved: (c) => (c.enabled ? `Monitoring every ${c.interval_min} min while Recursa runs.` : 'Monitoring paused.'),
    clearPrompt: 'Delete all monitoring history? This can’t be undone.',
  });
  // Settings is a window on the desktop and a page elsewhere; either way, land on Monitoring, where the resolvers are picked.
  function toSettings(e: MouseEvent) {
    e.preventDefault();
    if (app.boot?.caps.settings_window) openSettings('monitoring');
    else app.navigate('/settings#monitoring');
  }
  // Monitoring was switched from the menu bar: take its config as the new baseline. Only a change made while this page
  // is open counts; the first load already takes the saved config.
  let seen = app.monitorRev;
  $effect(() => {
    if (app.monitorRev === seen) return;
    seen = app.monitorRev;
    untrack(() => mon.reset());
  });
  $effect(() => {
    status.load();
  });

  async function refresh() {
    refreshing = true;
    await status.load(true);
    refreshing = false;
  }
  const resolvers = $derived(app.resolvers);
  const nameOf = (id: string) => resolverName(resolvers, id);
  const feeds = $derived(status.data?.live.feeds ?? []);
  const feedless = $derived(
    [...new Set(resolvers.filter((r) => documented(r) && !r.status_feed).map((r) => r.provider))],
  );

  // What each operator published about a resolver: curated incidents, plus its live feed's.
  function marks(id: string): { t: number; title: string }[] {
    const out = status.incidentsFor(id).map((i) => ({ t: new Date(i.start ?? i.date).getTime(), title: i.title }));
    const feed = resolvers.find((r) => r.id === id)?.status_feed;
    for (const f of feeds)
      if (f.feed === feed) for (const i of f.incidents) if (i.started) out.push({ t: new Date(i.started).getTime(), title: i.title });
    return out;
  }

  // Only the resolvers monitored now: an unchecked one's history stays stored and comes back if it is checked again.
  const watched = $derived.by(() => {
    const ids = mon.data?.config.resolvers ?? [];
    const on = (id: string) => {
      const r = resolvers.find((x) => monitorIds(x).includes(id));
      return r ? monitorIds(r).some((c) => ids.includes(c)) : ids.includes(id);
    };
    return (mon.data?.history.resolvers ?? []).filter((h) => on(h.resolver_id));
  });

  // ---- The record, as the over-time chart takes it: one cell per column of the window, up to now. ----
  const GAP_LABEL = { sleep: 'Computer asleep', stall: 'Recursa stalled', network: 'Network changed' };
  const GAP_MOSTLY = { sleep: 'Computer mostly asleep', stall: 'Recursa mostly stalled', network: 'Network changed' };
  const record = $derived.by(() => {
    const h = mon.data?.history;
    if (!h || !watched.length) return null;
    const now = Date.now();
    const cellH = h.cell / 3_600_000;
    const slots = Math.min(Math.ceil(h.hours / cellH), Math.ceil((now - h.since) / h.cell));
    const startOf = (i: number) => h.since + i * h.cell;
    const outLabel = (r: MonitorHist) => {
      const own = r.outages.filter((o) => o.shared < o.cycles).length;
      return own ? plural(own, 'outage') : 'No outages';
    };
    const series: OverTimeSeries[] = watched.map((r) => {
      const by = new Map(r.buckets.map((c) => [Math.round((c[0] - h.since) / h.cell), c]));
      const cells = Array.from({ length: slots }, (_, i): OverTimeCell | null => {
        const c = by.get(i);
        if (!c || c[1] === 0) return null;
        const cls = cellClass(c, h.cell, r.first ?? -Infinity, now);
        // Why a thin cell is thin is the column's to say: it is named as a gap below.
        const note = c[6] ? `${c[6]} not counted: several operators unanswered at once` : '';
        return { t0: startOf(i), t1: startOf(i) + h.cell, p5: c[8] ?? null, p25: c[9] ?? null, p50: c[3], p75: c[10] ?? null, p95: c[4], sent: c[1] - (c[6] ?? 0), lost: Math.max(0, c[1] - (c[6] ?? 0) - c[2]), cls: cls === 'none' ? undefined : cls, note: note || undefined };
      });
      const own = ownSuccess(r);
      const sub = [
        `${pct(own)} answered`,
        `median ${ms(r.p50)}`,
        `p95 ${ms(r.p95)}`,
        outLabel(r),
        r.uptime_range && pct(r.uptime_range[0]) !== pct(r.uptime_range[1]) ? `answered in ${pct(r.uptime_range[0])} to ${pct(r.uptime_range[1])} of checks` : '',
        r.query_success != null && pct(r.query_success) !== pct(own) ? `raw ${pct(r.query_success)}` : '',
        r.coverage != null && r.coverage < 0.995 ? `measured ${Math.round(r.coverage * 100)}% of the time` : '',
      ]
        .filter(Boolean)
        .join(' · ');
      return { id: r.resolver_id, name: nameOf(r.resolver_id), sub, cells };
    });
    // Columns where no resolver has a check, or that were mostly asleep or stalled (a brief wake checks one resolver
    // and leaves the rest blank): named for what the machine was doing.
    const gaps: OverTimeGap[] = [];
    for (let i = 0; i < slots; i++) {
      const cause = gapCause(h.gaps, startOf(i), Math.min(now, startOf(i) + h.cell));
      const checked = series.some((s) => s.cells[i]);
      if (!cause && checked) continue;
      const label = cause ? (checked ? GAP_MOSTLY : GAP_LABEL)[cause] : 'No checks';
      const last = gaps[gaps.length - 1];
      if (last && last.t1 === startOf(i) && last.label === label) last.t1 = startOf(i + 1);
      else gaps.push({ t0: startOf(i), t1: startOf(i + 1), kind: cause ?? 'none', label });
    }
    // Gaps that touch and share a cause (a night of "asleep" and "mostly asleep" hours) stay separate boxes, named once
    // at the first: with the plain cause when their labels differ.
    for (let i = 0; i < gaps.length; ) {
      let j = i + 1;
      while (j < gaps.length && gaps[j].t0 === gaps[j - 1].t1 && gaps[j].kind === gaps[i].kind) j++;
      const run = gaps.slice(i, j);
      const cause = gaps[i].kind as keyof typeof GAP_LABEL;
      run.forEach((g, k) => (g.name = k ? '' : run.every((r) => r.label === g.label) ? g.label : GAP_LABEL[cause]));
      i = j;
    }
    const outs: OverTimeOutage[] = watched.flatMap((r) =>
      r.outages.map((o) => {
        const until = outageEnd(o, interval, now);
        return { id: r.resolver_id, t0: o.start, t1: Math.max(o.start, until), shared: o.shared === o.cycles, label: `down from ${when(o.start)}, ${plural(o.cycles, 'missed cycle')}` };
      }),
    );
    const flags: OverTimeMark[] = watched.flatMap((r) => marks(r.resolver_id).map((m) => ({ id: r.resolver_id, ...m })));
    return { series, gaps, outs, flags, totals: watched.map((r) => r.p50), unit: cellH === 1 ? 'hour' : `${cellH}-hour block` };
  });

  // ---- The verdict: what the record says, in one sentence, then the evidence. ----
  const interval = $derived(mon.cfg?.interval_min ?? mon.data?.config.interval_min ?? 5);
  const rangeText = $derived(RANGES.find((r) => r[0] === hours)?.[2] ?? `the last ${hours} hours`);
  const recorded = $derived(watched.filter((h) => h.cycles > 0));
  // A bound, so round up: "up to 32 min", not "31 m 37 s".
  const mins = (t: number) => (t < 90 * 60_000 ? `${Math.ceil(t / 60_000)} min` : `${Math.ceil(t / 3_600_000)} h`);
  const times = (n: number) => (n === 1 ? 'once' : n === 2 ? 'twice' : `${n} times`);

  const verdict = $derived.by(() => {
    if (!recorded.length) return null;
    // An outage seen across several operators at once is not the resolver's.
    const own = (h: MonitorHist) => h.outages.filter((o) => o.shared < o.cycles);
    const down = recorded.filter((h) => own(h).length);
    const rest = recorded.length - down.length;
    let sentence: string;
    if (!down.length && recorded.some((h) => h.outages.length)) sentence = `No resolver you monitor failed on its own in ${rangeText}.`;
    else if (!down.length)
      // "Throughout" only when the checks covered the stretch; a check counts as answered if any of its queries did.
      sentence = recorded.every((h) => h.coverage == null || h.coverage >= 0.9)
        ? recorded.length === 1 ? `${nameOf(recorded[0].resolver_id)} answered every check in ${rangeText}.` : `Every resolver you monitor answered every check in ${rangeText}.`
        : recorded.length === 1 ? `${nameOf(recorded[0].resolver_id)} answered every check it got in ${rangeText}, but checks covered only part of it.` : `Every resolver you monitor answered every check it got in ${rangeText}, but checks covered only part of it.`;
    else if (down.length === 1)
      sentence = `${nameOf(down[0].resolver_id)} stopped answering ${times(own(down[0]).length)} in ${rangeText}${rest ? `; ${rest === 1 ? 'the other' : 'the others'} never did` : ''}.`;
    else
      sentence = `${down.length === recorded.length ? 'Every resolver you monitor' : list(down.map((h) => nameOf(h.resolver_id)))} stopped answering at some point in ${rangeText}${rest ? `; ${rest === 1 ? 'the other' : 'the others'} never did` : ''}.`;

    // Cells with no checks before now: the computer was asleep, or Recursa wasn't running (or monitoring was off).
    const h = mon.data!.history;
    const elapsed = Math.min(Math.ceil(h.hours / (h.cell / 3_600_000)), Math.ceil((Date.now() - h.since) / h.cell));
    const seen = new Set(recorded.flatMap((r) => r.buckets.filter((c) => c[1] > 0).map((c) => Math.round((c[0] - h.since) / h.cell))));
    // A cell mostly slept through counts too, though a brief wake left a check or two in it.
    const why = Array.from({ length: elapsed }, (_, i) => gapCause(h.gaps, h.since + i * h.cell, Math.min(Date.now(), h.since + (i + 1) * h.cell)) ?? (seen.has(i) ? null : 'off'));
    const hoursOf = (cause: string) => Math.round((why.filter((w) => w === cause).length * h.cell) / 3_600_000);
    const [asleepH, stalledH, movedH, offH] = [hoursOf('sleep'), hoursOf('stall'), hoursOf('network'), hoursOf('off')];
    const blankH = asleepH + stalledH + movedH + offH;
    const reasons = [
      asleepH ? ['this computer was asleep', asleepH] as const : null,
      stalledH ? ['Recursa was stalled', stalledH] as const : null,
      movedH ? ['this computer was between networks', movedH] as const : null,
      offH ? ["Recursa wasn't running", offH] as const : null,
    ].filter((r) => r != null);
    const blankWhy = reasons.length === 1 ? reasons[0][0] : list(reasons.map(([what, n]) => `${what} for about ${plural(n, 'hour')}`));
    const cycles = Math.max(...recorded.map((r) => r.cycles));
    const lossy = recorded.filter((r) => (ownSuccess(r) ?? 1) < 0.99 && !own(r).length);
    const detail = [
      `${plural(recorded.length, 'resolver')} checked from this network in ${plural(cycles, 'cycle')}, now every ${interval} min. A resolver is down for a cycle only when none of its servers answers anything.`,
      lossy.length ? `${list(lossy.map((r) => nameOf(r.resolver_id)))} never went down but dropped more than 1% of queries.` : '',
      recorded.some((r) => own(r).length < r.outages.length) ? 'When several operators stopped answering at once, it is not counted against any of them.' : '',
      blankH > 0 ? `About ${plural(blankH, 'hour')} ${blankH === 1 ? 'has' : 'have'} few or no checks: ${blankWhy}.` : '',
    ]
      .filter(Boolean)
      .join(' ');

    const best = <T,>(xs: T[], f: (x: T) => number | null) => xs.filter((x) => f(x) != null).sort((a, b) => f(a)! - f(b)!)[0];
    const picks: { goal: string; name: string; ev: string }[] = [];
    if (recorded.length > 1) {
      const a = best(recorded, (r) => { const q = ownSuccess(r); return q == null ? null : -q; });
      if (a) picks.push({ goal: 'Most answered', name: nameOf(a.resolver_id), ev: `${pct(ownSuccess(a))} of queries` });
      const q = best(recorded, (r) => r.p50);
      if (q) picks.push({ goal: 'Quickest typical answer', name: nameOf(q.resolver_id), ev: `median ${ms(q.p50)}` });
      const s = best(recorded, (r) => (r.p50 && r.p95 ? r.p95 / r.p50 : null));
      if (s) picks.push({ goal: 'Steadiest', name: nameOf(s.resolver_id), ev: `95% within ${ms(s.p95)}, median ${ms(s.p50)}` });
      const longest = outages.find((o) => !o.sharedAll);
      picks.push(
        longest
          ? { goal: 'Longest outage', name: longest.name, ev: `${longest.ongoing ? 'ongoing, ' : ''}up to ${mins(longest.upTo)} from ${when(longest.start)}` }
          : { goal: 'Outages', name: outages.length ? 'None of its own' : 'None', ev: `in ${plural(cycles, 'cycle')}` },
      );
    }
    return { sentence, detail, picks };
  });

  // ---- Outages, longest first. A cycle only sees the moments it checks, so a span is bounded: from just after the
  // last answered check to the first one answered again. ----
  const outages = $derived.by(() => {
    if (!mon.data) return [];
    const now = Date.now();
    return watched
      .flatMap((h: MonitorHist) =>
        h.outages.map((o) => {
          const cut = stopped(o, interval, now);
          return {
          id: h.resolver_id,
          name: nameOf(h.resolver_id),
          start: o.start,
          cycles: o.cycles,
          ongoing: o.recovered == null && !cut,
          cut,
          seen: seenAs(o),
          sharedAll: o.shared === o.cycles,
          upTo: outageEnd(o, interval, now) - o.start + (cut ? 0 : interval * 60_000),
          cell: Math.floor((o.start - mon.data!.history.since) / mon.data!.history.cell),
          };
        }),
      )
      .sort((a, b) => b.upTo - a.upTo);
  });

  // ---- Incident history: curated plus live feed incidents, newest first. ----
  let provFilter = $state<string>('all');
  const timeline = $derived.by(() => {
    const items: { date: string; provider: string; kind: string; title: string; summary: string; scope?: string; cause?: string; source: string | null; confidence?: string; live?: boolean }[] = [];
    for (const i of status.data?.history ?? []) {
      const p = i.providers[0] === '*' ? 'All validating resolvers' : resolvers.find((r) => r.id === i.providers[0])?.provider ?? i.providers[0];
      items.push({ date: i.start ?? i.date, provider: p, kind: i.kind, title: i.title, summary: i.summary, scope: i.scope, cause: i.cause, source: i.source, confidence: i.confidence });
    }
    for (const f of feeds) {
      for (const i of f.incidents) {
        if (!i.started) continue;
        items.push({
          date: i.started,
          provider: f.name,
          kind: i.status === 'resolved' ? 'resolved' : 'ongoing',
          title: i.title,
          summary: i.update ?? '',
          source: i.url,
          live: true,
        });
      }
    }
    return items.sort((a, b) => new Date(b.date).getTime() - new Date(a.date).getTime());
  });
  const providers = $derived(['all', ...new Set(timeline.map((t) => t.provider))]);
  const shown = $derived(provFilter === 'all' ? timeline : timeline.filter((t) => t.provider === provFilter));
</script>

<div class="view-root">
  <Toolbar title="Reliability" subtitle="What Recursa measured from your network, kept apart from what operators publish">
    {#snippet center()}
      <!-- Phone: with nothing recorded there is nothing to range over. -->
      {#if !mobile || verdict}
        <div class="segmented" role="group" aria-label="Time range">
          {#each RANGES as [h, label]}
            <button aria-pressed={hours === h} onclick={() => (hours = h)}>{label}</button>
          {/each}
        </div>
      {/if}
    {/snippet}
  </Toolbar>
  <div class="view-body">
    <div class="content scroll wrap">
      <section class="verdict" aria-labelledby="rv-h">
        <div class="lead">
          <h2 id="rv-h" class={{ long: (verdict?.sentence.length ?? 0) > 72 }}>{verdict?.sentence ?? (mon.data ? 'No record from this network yet.' : '')}</h2>
          {#if verdict}
            <p class="detail">{verdict.detail}</p>
          {:else if mon.data}
            <p class="detail">
              Turn on background monitoring and leave Recursa running. Every few minutes it checks each resolver from this network
              and records whether it answered and how fast. Over days that becomes an uptime record no status page can give you.
            </p>
          {/if}
        </div>
        {#if verdict?.picks.length}
          <Picks picks={verdict.picks} rows />
        {/if}
      </section>

      {#if mon.cfg}
        <div class="mcfg">
          <label class="toggle">
            <input type="checkbox" checked={mon.cfg.enabled} disabled={mon.saving} onchange={(e) => mon.save({ ...mon.cfg!, enabled: (e.currentTarget as HTMLInputElement).checked })} />
            <span>Monitor in the background while Recursa runs</span>
          </label>
          <label class="inline">
            every
            <select
              value={mon.cfg.interval_min}
              disabled={mon.saving}
              onchange={async (e) => {
                const el = e.currentTarget as HTMLSelectElement;
                await mon.save({ ...mon.cfg!, interval_min: Number(el.value) });
                // A failed save leaves the stored value; show it again.
                el.value = String(mon.cfg!.interval_min);
              }}
            >
              {#each RESOLVER_INTERVAL_MIN as m}<option value={m}>{m} min</option>{/each}
            </select>
          </label>
          <label class="inline">
            keep
            <select
              value={mon.cfg.retention_days}
              disabled={mon.saving}
              onchange={async (e) => {
                const el = e.currentTarget as HTMLSelectElement;
                await mon.save({ ...mon.cfg!, retention_days: Number(el.value) });
                // A failed save leaves the stored value; show it again.
                el.value = String(mon.cfg!.retention_days);
              }}
            >
              {#each RETENTION_DAYS as d}<option value={d}>{d} days</option>{/each}
            </select>
          </label>
          <details class="pickers">
            <summary><Icon name="chevron-right" size={12} />{plural(monitoredCount(resolvers, mon.cfg.resolvers), 'resolver')} {mon.cfg.enabled ? 'monitored' : 'selected'}</summary>
            <ResolverChips cfg={mon.cfg} {resolvers} disabled={mon.saving} save={mon.save} />
          </details>
          <a class="change" href="/settings#monitoring" onclick={toSettings}><Icon name="gear" size={12} />Change in Settings</a>
          {#if mon.data?.last}<span class="last">Last check {ago(mon.data.last)}</span>{/if}
        </div>
      {/if}

      {#if mon.data && watched.length}
        <section class="sheet" aria-labelledby="rec-h">
          <div class="bh">
            <div class="ht">
              <h2 id="rec-h" class="section-title">Your network's record</h2>
              <Info label="How monitoring works">
                <p>
                  Resolvers are checked one at a time, spread evenly through the interval. Each cycle sends one cached, one uncached
                  and one TLD query to both of a resolver's servers, primary and secondary, and weighs them together: half of a cycle
                  goes if one server stops answering. When a resolver answers nothing, every resolver is checked at once, and the cycle
                  counts as down only if it answers nothing then either. While one stays down, all are checked together once per
                  interval. Monitoring pauses during manual runs.
                </p>
                <p>
                  Each column is {mon.data.history.cell === 3_600_000 ? 'an hour' : `${mon.data.history.cell / 3_600_000} hours`}. The top chart
                  draws every resolver's median on one log scale, each in its own colour. Show each resolver opens a panel per resolver
                  with its median and its variation: the darker band holds half its answers and the lighter nine in ten; the bars beneath are the
                  share left unanswered.
                </p>
                {#if app.env?.interception?.verdict === 'intercepted'}<p>While port 53 is intercepted on this network, resolvers that offer DoT or DoH are monitored over encrypted DNS instead, which has one endpoint.</p>{/if}
              </Info>
            </div>
            <button class="btn ghost sm" onclick={mon.clearHistory}><Icon name="trash" size={13} />Clear history</button>
          </div>
          {#if record}
            <OverTime series={record.series} gaps={record.gaps} marks={record.flags} outages={record.outs} unit={record.unit} formatTime={when} bind:cursor totals={record.totals} totalsLabel={rangeText[0].toUpperCase() + rangeText.slice(1)} />
          {/if}
          <p class="legend" aria-hidden="true">
            <span><i class="sw-med"></i>Median</span>
            <span><i class="sw-band"></i>Variation: half, nine in ten</span>
            <span><i class="sw-loss"><b class="w"></b><b class="s"></b><b class="c"></b></i>Unanswered: some, most, all</span>
            <span><i class="sw-out"></i>Down</span>
            <span><i class="sw-gap"></i>No checks, asleep, stalled or network changed</span>
            <span><i class="sw-gap brief"></i>The same, briefly</span>
            <span><i class="sw-shared"></i>Not counted: several operators failed at once</span>
            <span><i class="sw-thin"></i>Mostly unmeasured</span>
            <span><i class="sw-mark"></i>Operator reported an incident</span>
          </p>
          {#if mon.data.history.independent < 2}
            <p class="hint">Monitor resolvers from two or more operators to tell a resolver problem from a network problem.</p>
          {/if}
        </section>

        {#if outages.length}
          <section class="block" aria-labelledby="out-h">
            <h2 id="out-h" class="section-title out-h">Outages</h2>
            <table class="outs">
              <thead>
                <tr><th>Resolver</th><th>Began</th><th>Seen as</th><th class="r">Lasted up to</th><th class="r">Missed cycles</th></tr>
              </thead>
              <tbody>
                {#each outages as o}
                  <tr onpointerenter={() => (cursor = o.cell)} onpointerleave={() => (cursor = null)}>
                    <td><Glyph status={o.sharedAll ? 'unknown' : 'fail'} size={12} />{o.name}</td>
                    <td>{when(o.start)}</td>
                    <td>{o.seen}</td>
                    <td class="r">{o.ongoing ? 'ongoing' : o.cut ? `at least ${mins(o.upTo)}, checks stopped` : mins(o.upTo)}</td>
                    <td class="r">{o.cycles}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </section>
        {/if}
      {/if}

      <section class="block" aria-labelledby="ops-h">
        <div class="bh">
          <div class="ht">
            <h2 id="ops-h" class="section-title">What operators publish</h2>
            <Info label="About operator status">
              <p>Each operator's own status page, read where it publishes a machine-readable feed. It describes their service as a whole, not what reaches your network.</p>
            </Info>
          </div>
          <button class="btn ghost sm" onclick={refresh} disabled={refreshing || status.data?.measuring} aria-label={refreshing ? 'Refreshing' : 'Refresh'}>
            <Icon name="refresh" size={13} /><span class="lbl">{refreshing ? 'Refreshing…' : 'Refresh'}</span>
          </button>
        </div>
        {#if status.data?.measuring}<p class="hint">Paused while a benchmark is measuring, so status checks don't add network noise.</p>{/if}
        {#if status.error}<p class="hint err">{status.error}</p>{/if}
        <ul class="ops">
          {#each feeds as f (f.feed)}
            <li>
              <div class="op-name">
                <span class="nm">{f.name}</span>
                {#if f.locality || f.affected?.length || f.component}
                  <span class="sub">{f.locality ? localNote(f) : f.affected?.length ? `Affected: ${f.affected.join(', ')}` : `Component: ${f.component}`}</span>
                {/if}
              </div>
              <span class="op-state"><Glyph status={f.ok ? stateGlyph(f.state) : 'unknown'} size={13} />{f.ok ? stateLabel(f) : 'Feed unreachable'}</span>
              <span class="op-inc">
                {#if f.incidents[0]}<span class="muted">{day(f.incidents[0].started)}</span> {f.incidents[0].title}{:else if f.ok}<span class="muted">No recent DNS incidents</span>{/if}
              </span>
              <a class="op-link" href={f.page} target="_blank" rel="noreferrer">Status page <Icon name="external" size={11} /></a>
            </li>
          {/each}
          {#if !feeds.length && status.loading}<li class="muted">Checking status pages…</li>{/if}
        </ul>
        {#if feedless.length}
          <p class="feedless">
            <Icon name="info" size={13} />
            <span>
              No machine-readable status feed from <b>{feedless.join(', ')}</b>. That is no record, not a clean one: for those, your
              own monitoring above is the only reliability evidence.
            </span>
          </p>
        {/if}
        {#if status.data?.live.fetched_at}<p class="hint">Checked {ago(status.data.live.fetched_at)}. Status is cached for 10 minutes.</p>{/if}
      </section>

      <section class="block" aria-labelledby="tl-h">
        <div class="bh">
          <div class="ht">
            <h2 id="tl-h" class="section-title">Incident history</h2>
            <Info label="About incident history">
              <p>
                Curated, sourced incidents plus recent entries from live status feeds. Unconfirmed reports are labeled as such. A longer
                list means an operator publishes more, not that it fails more, and a resolver with no entries may simply publish nothing.
              </p>
            </Info>
          </div>
          <label>
            <span class="visually-hidden">Provider</span>
            <select bind:value={provFilter}>
              {#each providers as p}<option value={p}>{p === 'all' ? 'All providers' : p}</option>{/each}
            </select>
          </label>
        </div>
        <ol class="tl">
          {#each shown as i}
            <li>
              <span class="tdate">{day(i.date)}</span>
              <div class="tbody">
                <p class="tt">
                  <span class="tprov">{i.provider}</span>
                  <span class="kind {i.kind}">{i.kind.replace('-', ' ')}</span>
                  {#if i.confidence === 'unconfirmed'}<span class="kind unconfirmed">unconfirmed</span>{/if}
                  {#if i.live}<span class="kind live">live feed</span>{/if}
                </p>
                <p class="ttitle">{i.title}</p>
                {#if i.summary}<p class="tsum">{i.summary}</p>{/if}
                {#if i.scope || i.cause}<p class="tmeta">{[i.scope && `Scope: ${i.scope}`, i.cause && `Cause: ${i.cause}`].filter(Boolean).join(' · ')}</p>{/if}
                {#if i.source}<a href={i.source} target="_blank" rel="noreferrer">Source <Icon name="external" size={11} /></a>{/if}
              </div>
            </li>
          {/each}
        </ol>
      </section>
    </div>
  </div>
</div>

<style>
  .wrap > :global(*) {
    max-width: 1180px;
  }
  /* The verdict sits on the page plane, as on Latency; the record below is the one raised sheet. */
  .verdict {
    container: rverdict / inline-size;
    padding: 10px 4px 0;
    display: grid;
    gap: 22px;
  }
  h2#rv-h {
    font-size: var(--t-2xl);
    font-weight: 600;
    letter-spacing: -0.02em;
    line-height: 1.14;
    max-width: 32ch;
    text-wrap: balance;
    min-height: 1.14em;
  }
  h2#rv-h.long {
    font-size: var(--t-xl);
    max-width: 44ch;
  }
  .detail {
    margin-top: 10px;
    color: var(--ink-2);
    max-width: 62ch;
  }
  @container rverdict (min-width: 1060px) {
    .lead {
      display: grid;
      grid-template-columns: minmax(0, 1.15fr) minmax(0, 0.85fr);
      column-gap: 48px;
      align-items: start;
    }
    .detail {
      margin-top: 3px;
    }
  }

  .mcfg {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 22px;
    align-items: center;
    margin: 26px 4px 0;
    font-size: var(--t-sm);
  }
  .toggle {
    display: flex;
    gap: 8px;
    align-items: center;
    cursor: default;
  }
  .inline {
    display: inline-flex;
    gap: 7px;
    align-items: center;
    color: var(--ink-2);
  }
  .pickers {
    display: contents;
  }
  .pickers summary {
    display: inline-flex;
    gap: 4px;
    align-items: center;
    cursor: default;
    color: var(--ink-2);
    list-style: none;
  }
  .pickers summary::-webkit-details-marker {
    display: none;
  }
  .pickers[open] summary :global(svg) {
    transform: rotate(90deg);
  }
  .change {
    display: inline-flex;
    gap: 5px;
    align-items: center;
    color: var(--ink-2);
  }
  .change:hover {
    color: var(--ink);
  }
  .last {
    margin-left: auto;
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .pickers :global(.chips) {
    order: 10;
    flex-basis: 100%;
  }

  .sheet {
    margin-top: 18px;
    padding: 14px 20px 14px;
    background: var(--surface);
    border: 1px solid var(--rule);
    border-radius: var(--r-lg);
  }
  .block {
    margin-top: 40px;
  }
  .ht {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .bh {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    margin-bottom: 10px;
  }
  /* Phone: Refresh is icon-only so the heading keeps one line. */
  :global(html.mobile) .bh .lbl {
    display: none;
  }
  .hint {
    font-size: var(--t-xs);
    color: var(--ink-3);
    margin-top: 8px;
    max-width: 80ch;
  }
  .err {
    color: var(--critical);
  }

  .legend {
    display: flex;
    gap: 6px 16px;
    flex-wrap: wrap;
    margin-top: 12px;
    font-size: var(--t-2xs);
    color: var(--ink-3);
  }
  .legend span {
    display: inline-flex;
    gap: 6px;
    align-items: center;
  }
  .legend i {
    display: inline-block;
    width: 14px;
    height: 10px;
  }
  .sw-band {
    background: linear-gradient(
      to bottom,
      color-mix(in oklch, var(--ink) 13%, transparent) 0 25%,
      color-mix(in oklch, var(--ink) 26%, transparent) 25% 75%,
      color-mix(in oklch, var(--ink) 13%, transparent) 75%
    );
  }
  .sw-med {
    height: 1.5px !important;
    background: var(--ink);
  }
  .sw-loss {
    display: inline-flex !important;
    gap: 1px;
    align-items: end;
  }
  .sw-loss b {
    flex: 1;
  }
  .sw-loss .w {
    height: 50%;
    background: var(--warning);
  }
  .sw-loss .s {
    height: 75%;
    background: var(--serious);
  }
  .sw-loss .c {
    height: 100%;
    background: var(--critical);
  }
  .sw-out {
    background: color-mix(in oklch, var(--critical) 16%, transparent);
    box-shadow: inset 1.5px 0 0 var(--critical);
  }
  .sw-gap {
    background: repeating-linear-gradient(135deg, var(--ink-3) 0 1px, transparent 1px 4px), var(--surface-2);
    outline: 1px solid var(--rule);
    outline-offset: -1px;
  }
  .sw-gap.brief {
    height: 6px !important;
    align-self: start;
    outline-color: var(--ink-3);
  }
  .sw-shared {
    background: var(--ink-3);
    height: 4px !important;
    align-self: end;
  }
  .sw-thin {
    background: repeating-linear-gradient(135deg, var(--ink-3) 0 1px, transparent 1px 4px), var(--surface-2);
    outline: 1px solid var(--rule);
    outline-offset: -1px;
  }
  .sw-mark {
    width: 7px !important;
    height: 7px !important;
    border: 1.5px solid var(--ink-2);
    border-radius: 50%;
  }

  .out-h {
    margin-bottom: 10px;
  }
  table.outs {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--t-sm);
  }
  .outs th {
    font-size: var(--t-xs);
    font-weight: 500;
    color: var(--ink-3);
    text-align: left;
    padding: 0 0 6px;
    border-bottom: 1px solid var(--rule);
  }
  /* The rule is the row's: the first cell is a flex box, shorter than a row whose other cells wrap. */
  .outs tbody tr {
    border-bottom: 1px solid var(--rule);
  }
  .outs td {
    padding: 7px 0;
    font-variant-numeric: tabular-nums;
  }
  .outs td:first-child {
    display: flex;
    gap: 7px;
    align-items: center;
    font-weight: 560;
  }
  .outs tbody tr:hover {
    background: var(--sel);
  }
  .outs .r {
    text-align: right;
  }

  .ops {
    list-style: none;
    margin: 0;
    padding: 0;
    border-top: 1px solid var(--rule);
  }
  .ops li {
    display: grid;
    grid-template-columns: minmax(150px, 0.8fr) 150px minmax(0, 2fr) auto;
    gap: 6px 18px;
    align-items: baseline;
    padding: 9px 0;
    border-bottom: 1px solid var(--rule);
    font-size: var(--t-sm);
  }
  .op-name {
    display: grid;
    gap: 1px;
    min-width: 0;
  }
  .nm {
    font-weight: 600;
  }
  .sub {
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .op-state {
    display: inline-flex;
    gap: 6px;
    align-items: center;
  }
  .op-inc {
    color: var(--ink-2);
    min-width: 0;
  }
  .op-link {
    font-size: var(--t-xs);
    display: inline-flex;
    gap: 3px;
    align-items: center;
    white-space: nowrap;
  }
  .feedless {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin-top: 12px;
    font-size: var(--t-sm);
    color: var(--ink-2);
    max-width: 80ch;
  }
  .feedless :global(svg) {
    flex: none;
    margin-top: 3px;
  }

  .tl {
    list-style: none;
    margin: 16px 0 0;
    padding: 0;
    border-left: 1px solid var(--rule-2);
  }
  .tl li {
    display: grid;
    grid-template-columns: 120px minmax(0, 1fr);
    gap: 16px;
    padding: 0 0 22px 18px;
    position: relative;
  }
  .tl li::before {
    content: '';
    position: absolute;
    left: -4.5px;
    top: 6px;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--bg);
    border: 1.5px solid var(--ink-2);
  }
  .tdate {
    font-size: var(--t-xs);
    color: var(--ink-3);
    padding-top: 2px;
    font-variant-numeric: tabular-nums;
  }
  .tbody {
    display: grid;
    gap: 4px;
    max-width: 80ch;
  }
  .tt {
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
    font-size: var(--t-xs);
  }
  .tprov {
    font-weight: 620;
  }
  .kind {
    padding: 0 7px;
    border-radius: 9px;
    border: 1px solid var(--rule-2);
    color: var(--ink-2);
    font-size: var(--t-2xs);
    line-height: 17px;
  }
  .kind.outage,
  .kind.ongoing {
    border-color: color-mix(in oklch, var(--critical) 55%, var(--rule));
  }
  .kind.routing,
  .kind.degradation {
    border-color: color-mix(in oklch, var(--warning) 60%, var(--rule));
  }
  .kind.unconfirmed {
    border-style: dashed;
  }
  .ttitle {
    font-weight: 600;
  }
  .tsum {
    font-size: var(--t-sm);
    color: var(--ink-2);
  }
  .tmeta {
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .tbody a {
    font-size: var(--t-xs);
    display: inline-flex;
    gap: 3px;
    align-items: center;
  }
  @media (max-width: 900px) {
    .verdict {
      padding: 4px 0 0;
    }
    .sheet {
      padding: 12px 14px;
    }
  }
  @media (max-width: 720px) {
    .ops li {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .op-inc {
      grid-column: 1 / -1;
    }
    .tl li {
      grid-template-columns: 1fr;
      gap: 4px;
    }
    .last {
      margin-left: 0;
    }
    .outs {
      font-size: var(--t-xs);
    }
    .outs td + td,
    .outs th + th {
      padding-left: 8px;
    }
  }
  :global(html.mobile) h2#rv-h {
    font-size: var(--t-xl);
  }
  /* Outages: the missed-cycle count is the same fact as the duration, so the phone drops it. */
  :global(html.mobile) .outs th:nth-child(5),
  :global(html.mobile) .outs td:nth-child(5) {
    display: none;
  }
  :global(html.mobile) .outs td {
    padding: 10px 0;
  }
  :global(html.mobile) .outs td + td,
  :global(html.mobile) .outs th + th {
    padding-left: 10px;
  }
  :global(html.mobile) .mcfg {
    gap: 10px 14px;
  }
  :global(html.mobile) .pickers summary {
    min-height: 44px;
  }
</style>
