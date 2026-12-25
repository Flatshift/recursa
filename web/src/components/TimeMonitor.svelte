<script lang="ts">
  // The Time page's "Over time" view: a light background check of a few time servers, kept for weeks, so what one run
  // can't show comes through: how steady each server is, whether it drops out, and whether this computer's clock wanders.
  import { untrack } from 'svelte';
  import { app } from '../lib/store.svelte';
  import { NTP_INTERVAL_MIN, W, line, ntpMonitor } from '../lib/monitor.svelte';
  import type { NtpEntry, NtpMonitorPoint, NtpMonitorServer } from '../lib/types';
  import { ago, ms, signedMs, when } from '../lib/format';
  import { answeredCells, cut, idMap, nameOf, type TimeSeries } from '../lib/ntp';
  import Icon from './Icon.svelte';
  import NtpServerChips from './NtpServerChips.svelte';
  import TimeChart from './TimeChart.svelte';
  import MonitorPanel from './MonitorPanel.svelte';

  let { catalog }: { catalog: NtpEntry[] } = $props();

  let days = $state(7);

  const mon = ntpMonitor({
    query: () => `days=${days}`,
    saved: (c) => (c.enabled ? `Checking ${c.servers.length} time servers every ${c.interval_min} min while Recursa runs.` : 'Time monitoring paused.'),
    clearPrompt: 'Delete all time monitoring history? This can’t be undone.',
  });
  // The monitor was changed in Settings: take its config as the new baseline. Only a change made while this is shown
  // counts; the first load already takes the saved config.
  let seen = app.monitorRev;
  $effect(() => {
    if (app.monitorRev === seen) return;
    seen = app.monitorRev;
    untrack(() => mon.reset());
  });

  const byId = $derived(idMap(catalog));

  const upClass = (p: number) => (p >= 99 ? '' : p >= 90 ? 'some' : 'bad');
  const why = (k: string | null) =>
    ({ dns: 'its name didn’t resolve', no_address: 'no address', timeout: 'no answer', kiss: 'asked us to stop', unsynchronized: 'not synchronised', bad_reply: 'a reply that didn’t check out', network: 'the network refused' } as Record<string, string>)[k ?? ''] ??
    'no answer';

  function band(pts: NtpMonitorPoint[], since: number, until: number, lo: number, hi: number, h: number) {
    const span = Math.max(1, until - since);
    const y = (v: number) => (hi === lo ? h / 2 : h - 2 - ((v - lo) / (hi - lo)) * (h - 4));
    return pts
      .filter((p) => p.lo_ms != null && p.hi_ms != null)
      .map((p) => {
        const x = ((p.ts - since) / span) * W;
        return `M${x.toFixed(1)} ${y(p.hi_ms!).toFixed(1)}V${y(p.lo_ms!).toFixed(1)}`;
      })
      .join('');
  }
  const fails = (pts: NtpMonitorPoint[], since: number, until: number) => {
    const span = Math.max(1, until - since);
    return pts.filter((p) => p.ok < p.sent).map((p) => ((p.ts - since) / span) * W);
  };
  const range = (vals: (number | null | undefined)[]) => {
    const v = vals.filter((x): x is number => x != null);
    return v.length ? ([Math.min(...v), Math.max(...v)] as const) : ([0, 0] as const);
  };
  function charts(s: NtpMonitorServer, since: number, until: number) {
    const [olo, ohi] = range(s.points.flatMap((p) => [p.lo_ms, p.hi_ms, p.offset_ms]));
    const [dlo, dhi] = range(s.points.map((p) => p.delay_ms));
    return {
      offLine: line(s.points, (p) => p.offset_ms, since, until, olo, ohi, 36),
      offBand: band(s.points, since, until, olo, ohi, 36),
      olo,
      ohi,
      delLine: line(s.points, (p) => p.delay_ms, since, until, Math.min(dlo, 0), dhi, 36),
      dhi,
      fails: fails(s.points, since, until),
    };
  }
  const hourMax = (s: NtpMonitorServer) => Math.max(1, ...s.stats.delay_by_hour.map((d) => d ?? 0));

  const h = $derived(mon.data?.history);
  const clock = $derived(h?.clock);
  const windowDays = $derived(h ? Math.max(1, Math.round((h.until - h.since) / 86_400_000)) : days);
  const clockSeries = $derived<TimeSeries[]>(clock ? [{ name: 'Median offset', color: 'var(--ink)', pts: clock.points.map((p) => ({ ts: p.ts, v: p.median_ms })) }] : []);
  // Series colours are the app's six data hues; a seventh and eighth server repeat them dashed.
  const serverSeries = $derived<TimeSeries[]>(
    (h?.servers ?? []).map((s, i) => ({
      name: nameOf(byId, s.id),
      color: `var(--r-${(i % 6) + 1})`,
      dash: i >= 6 ? '4 3' : undefined,
      pts: s.points.map((p) => ({ ts: p.ts, v: p.offset_ms })),
    })),
  );
  const stamp = (t: number, hourly: boolean) =>
    new Date(t).toLocaleString(undefined, hourly ? { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', timeZone: 'UTC' } : { month: 'short', day: 'numeric', timeZone: 'UTC' });
  const cellTitle = (c: { start: number; sent: number; ok: number }, hourly: boolean) =>
    `${stamp(c.start, hourly)}${hourly ? ' UTC' : ''}: ${c.sent ? `${cut((c.ok / c.sent) * 100, c.ok === c.sent ? 0 : 2)}% answered (${c.ok} of ${c.sent})` : 'no checks'}`;
</script>

<div class="content scroll wrap">
  <MonitorPanel
    {mon}
    bind:days
    windows={[1, 7, 30]}
    intervals={NTP_INTERVAL_MIN}
    toggleLabel="Watch these time servers in the background"
    toggleName="Watch in the background"
  >
    {#snippet extra()}
      {#if mon.cfg}
        <details class="pickers">
          <summary>{mon.cfg.servers.length} server{mon.cfg.servers.length === 1 ? '' : 's'} watched</summary>
          <NtpServerChips cfg={mon.cfg} {catalog} disabled={mon.saving} save={mon.save} />
        </details>
      {/if}
    {/snippet}
    {#snippet hint()}
      Each check sends one packet to each address of each server, never more often than every 15 minutes, through the same
      record of who was asked as a run: a server that asked us to stop is left alone here too. It pauses during manual runs{mon.data?.last ? `; last check ${ago(mon.data.last)}` : ''}.
    {/snippet}
    {#snippet nothing()}
      {#if mon.cfg?.enabled}The first check runs within a few seconds of the interval; this page updates when it has.{:else}Switch on “Watch in the background” above. Recursa checks while it is open, so a long record needs it left running.{/if}
    {/snippet}

    {#if h && clock}
      <section class="panel clock">
        <h3>This computer’s clock</h3>
        {#if clock.points.length >= 2}
          <p class="fine cap">Offset of the servers’ median, in ms. Line is the median of the servers that could vote in each check.</p>
          <TimeChart series={clockSeries} since={h.since} until={h.until} height={140} legend={false} label="The median offset of the servers over the window" />
        {/if}
        <dl class="kv">
          <div><dt>Typical offset</dt><dd class="num">{signedMs(clock.median_ms, true)}</dd></div>
          <div><dt>Wanders by</dt><dd class="num" title="Its variation: the range that holds half the checks.">{ms(clock.spread_ms)}</dd></div>
          <div>
            <dt>Trend</dt>
            <dd class="num" title="Least-squares slope of the checks' medians; needs six hours and eight checks.">
              {clock.trend_ms_per_hour == null ? 'not enough record' : `${signedMs(clock.trend_ms_per_hour, true)} per hour`}
            </dd>
          </div>
          <div><dt>Checks</dt><dd class="num">{clock.cycles}</dd></div>
        </dl>
        <p class="fine">
          One line for every check: the median of the servers that could vote. A steady line near zero means the clock keeps time; a
          slope means it drifts between corrections. A check with fewer than three independent servers gives no point.
        </p>
      </section>

      {#if serverSeries.some((s) => s.pts.length)}
        <section class="panel clock">
          <h3>Servers compared</h3>
          <p class="fine cap">Each server’s offset on one scale. Above zero, the server’s clock is ahead of this computer’s; below, behind.</p>
          <TimeChart series={serverSeries} since={h.since} until={h.until} height={200} label="Offset of each watched server over the window, in milliseconds" />
        </section>
      {/if}

      <div class="hist panel">
        <p class="fine cell-key" aria-hidden="true">
          Answered, one cell per {windowDays <= 1 ? 'hour' : 'day'} (UTC):
          <span class="lg"><i class="cell good"></i>99.9% or more</span>
          <span class="lg"><i class="cell fair"></i>99% or more</span>
          <span class="lg"><i class="cell poor"></i>under 99%</span>
          <span class="lg"><i class="cell none"></i>no checks</span>
        </p>
        <div class="hrow hhead" aria-hidden="true">
          <span>Server</span><span title="Share of checks answered">Answered</span><span title="Median offset, and its variation: the range that holds half the checks">Offset</span><span title="Median round trip, and the 95th percentile">Delay</span>
          <span class="charts">Offset · delay, oldest left</span>
        </div>
        {#each h.servers as s (s.id)}
          {const c = $derived(charts(s, h.since, h.until))}
          <div class="hrow">
            <span class="hn">
              {nameOf(byId, s.id)}
              {#if s.stats.falseticks}<span class="tag" title="Checks in which its interval fell outside the majority's.">off {s.stats.falseticks} of {s.stats.voted}</span>{/if}
            </span>
            <span class="num {upClass(s.stats.up_pct)}">{cut(s.stats.up_pct, s.stats.up_pct === 100 ? 0 : 1)}%</span>
            <span class="num">{signedMs(s.stats.offset_median_ms, true)}{#if s.stats.offset_spread_ms != null}<small>±{ms(s.stats.offset_spread_ms / 2, false)}</small>{/if}</span>
            <span class="num">{ms(s.stats.delay_median_ms, false)}{#if s.stats.delay_p95_ms != null}<small>/ {ms(s.stats.delay_p95_ms, false)}</small>{/if}</span>
            <span class="charts">
              <svg viewBox="0 0 {W} 36" preserveAspectRatio="none" role="img" aria-label="{nameOf(byId, s.id)} offset over the window, {signedMs(c.olo, true)} to {signedMs(c.ohi, true)}">
                <path d={c.offBand} stroke="color-mix(in oklch, var(--ink) 14%, transparent)" stroke-width="3" fill="none" vector-effect="non-scaling-stroke" />
                <path d={c.offLine} fill="none" stroke="var(--ink)" stroke-width="1.25" vector-effect="non-scaling-stroke" />
                {#each c.fails as x}<path d="M{x.toFixed(1)} 30V36" stroke="var(--critical)" stroke-width="2" vector-effect="non-scaling-stroke" />{/each}
              </svg>
              <svg viewBox="0 0 {W} 36" preserveAspectRatio="none" role="img" aria-label="{nameOf(byId, s.id)} delay over the window, up to {ms(c.dhi)}">
                <path d={c.delLine} fill="none" stroke="var(--ink-2)" stroke-width="1.25" vector-effect="non-scaling-stroke" />
              </svg>
            </span>
          </div>
          <div class="strip" role="img" aria-label="{nameOf(byId, s.id)} answered share, one cell per {windowDays <= 1 ? 'hour' : 'day'}, oldest left">
            {#each answeredCells(s.points, h.until, windowDays) as c (c.start)}
              <i class="cell {c.state}" title={cellTitle(c, windowDays <= 1)}></i>
            {/each}
          </div>
          {#if s.stats.last_ok === false}
            <p class="note"><Icon name="warn" size={12} /> Last check {when(s.stats.last_ts)}: {why(s.stats.last_kind)}.{s.stats.flaps > 1 ? ` It has gone quiet or come back ${s.stats.flaps} times in this window.` : ''}</p>
          {:else if s.stats.flaps > 1}
            <p class="note"><Icon name="warn" size={12} /> Went quiet or came back {s.stats.flaps} times in this window.</p>
          {/if}
          <details class="byhour">
            <summary>Delay by time of day</summary>
            <div class="hours" role="img" aria-label="Median delay for each hour of the day, UTC">
              {#each s.stats.delay_by_hour as d, i}
                <span class="hb" title="{String(i).padStart(2, '0')}:00 UTC · {d == null ? 'no answers' : ms(d)}"><i style:height="{d == null ? 0 : Math.max(4, (d / hourMax(s)) * 100)}%"></i></span>
              {/each}
            </div>
            <p class="fine">Hours are UTC, so the shape moves with your own busy hours. A delay that climbs every evening is the path getting busy, not the server.</p>
          </details>
        {/each}
      </div>
    {/if}
  </MonitorPanel>
</div>

<style>
  .wrap > :global(*) {
    max-width: 1280px;
  }
  .pickers {
    flex-basis: 100%;
    font-size: var(--t-sm);
  }
  .pickers summary {
    cursor: default;
    color: var(--ink-2);
  }
  .pickers[open] summary {
    margin-bottom: 10px;
  }
  .fine {
    color: var(--ink-3);
    font-size: var(--t-xs);
    line-height: 1.5;
    max-width: 76ch;
  }
  .clock {
    padding: 12px 16px 14px;
    margin-bottom: 14px;
  }
  .clock h3 {
    margin: 0 0 8px;
    font-size: var(--t-md);
  }
  .cap {
    margin: 0 0 8px;
  }
  .cell-key {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 14px;
    margin: 4px 0 6px;
  }
  .lg {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .cell {
    display: block;
    width: 100%;
    height: 12px;
    border-radius: 2px;
    background: var(--surface-2);
    box-shadow: inset 0 0 0 1px var(--rule-2);
  }
  .cell-key .cell {
    width: 12px;
  }
  .cell.good {
    background: var(--good);
    box-shadow: none;
  }
  .cell.fair {
    background: var(--warning);
    box-shadow: none;
  }
  .cell.poor {
    background: var(--critical);
    box-shadow: none;
  }
  .strip {
    display: grid;
    grid-auto-flow: column;
    grid-auto-columns: minmax(0, 1fr);
    gap: 2px;
    margin: -2px 0 8px;
  }
  .kv {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 28px;
    margin: 10px 0 6px;
  }
  .kv dt {
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .kv dd {
    margin: 0;
    font-size: var(--t-md);
  }
  .hist {
    padding: 8px 16px 12px;
  }
  .hrow {
    display: grid;
    grid-template-columns: 200px 72px 110px 100px minmax(0, 1fr);
    gap: 12px;
    align-items: center;
    padding: 8px 0;
    border-top: 1px solid var(--rule);
    font-size: var(--t-sm);
  }
  .hhead {
    border-top: 0;
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .hrow small {
    color: var(--ink-3);
    margin-left: 4px;
  }
  .hn {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tag {
    margin-left: 6px;
    padding: 0 6px;
    border-radius: 8px;
    background: var(--warn-soft);
    font-size: var(--t-xs);
  }
  .some {
    color: var(--warning);
  }
  .bad {
    color: var(--critical);
  }
  .charts {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
    min-width: 0;
  }
  .hhead .charts {
    display: block;
  }
  .charts svg {
    width: 100%;
    height: 36px;
    background: var(--surface-2);
    border-radius: var(--r-sm);
  }
  .note {
    display: flex;
    gap: 6px;
    align-items: center;
    margin: 0 0 6px;
    font-size: var(--t-xs);
    color: var(--ink-2);
  }
  .byhour {
    font-size: var(--t-xs);
    color: var(--ink-3);
    padding-bottom: 4px;
  }
  .byhour summary {
    cursor: default;
  }
  .hours {
    display: grid;
    grid-template-columns: repeat(24, 1fr);
    gap: 2px;
    height: 44px;
    margin: 8px 0 4px;
    align-items: end;
  }
  .hb {
    display: flex;
    align-items: flex-end;
    height: 100%;
    background: var(--surface-2);
  }
  .hb i {
    display: block;
    width: 100%;
    background: var(--ink-3);
  }
  @media (max-width: 900px) {
    .hrow {
      grid-template-columns: 1fr 64px 96px 90px;
    }
    .hrow .charts,
    .hhead .charts {
      grid-column: 1 / -1;
    }
  }
</style>
