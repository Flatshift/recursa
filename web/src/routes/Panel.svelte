<script lang="ts">
  // The menu-bar panel (macOS) and tray panel (Windows): the three background monitors at a glance, in a small
  // borderless window beside the icon. Every tile opens the full page in the main window.
  import { untrack } from 'svelte';
  import { app } from '../lib/store.svelte';
  import { desktop, loginItem, openSettings, panel } from '../lib/api';
  import { borderMonitor, ntpMonitor, resolverMonitor } from '../lib/monitor.svelte';
  import { bandPath, linePath, lossClass, lossHeight } from '../lib/overtime';
  import { stopped } from '../lib/attribution';
  import { ago, borderHeadline, ms, plural, resolverName, signedMs } from '../lib/format';
  import type { BorderPairHistory, MonitorHist } from '../lib/types';
  import Icon from '../components/Icon.svelte';

  const HOURS = 24;
  const res = resolverMonitor({ query: () => `hours=${HOURS}` });
  const time = ntpMonitor({ query: () => `days=1` });
  const border = borderMonitor({ query: () => `hours=${HOURS}` });
  const all = [res, time, border];

  // Monitoring was changed elsewhere (Settings, the main window): take the saved config as the new baseline. Only a
  // change made since the panel was built counts; the first load already takes the saved config.
  let seen = app.monitorRev;
  $effect(() => {
    if (app.monitorRev === seen) return;
    seen = app.monitorRev;
    untrack(() => all.forEach((m) => m.reset()));
  });

  // The window is hidden and shown, not rebuilt: look again whenever it comes back.
  let tick = $state(0);
  let login = $state(false);
  const refreshLogin = () => loginItem.get().then((v) => (login = v)).catch(() => {});
  function wake() {
    if (document.hidden) return;
    tick++;
    all.forEach((m) => m.load());
    refreshLogin();
  }
  $effect(() => {
    if (app.boot) untrack(refreshLogin);
  });
  async function setLogin(on: boolean) {
    login = await loginItem.set(on).catch(() => !on);
  }

  // The window is as tall as its content, up to what the screen allows.
  let content = $state<HTMLElement>();
  $effect(() => {
    if (!content) return;
    const el = content;
    const watch = new ResizeObserver(() => panel.fit(Math.ceil(el.getBoundingClientRect().height)));
    watch.observe(el);
    return () => watch.disconnect();
  });

  // Resolvers. One chart for all of them, as on Reliability: each median over the last 24 hours on a shared log
  // scale, in its own colour, over its shaded middle half. Under it, one loss strip in the rail's terms: for each hour the worst any resolver did,
  // a low tick where all answered, a taller bar in the severity colour where answers were lost, nothing where no check ran.
  const CELL_W = 4;
  const STRIP_H = 10;
  const CHART_H = 84;
  const PAD = 4;
  const RANK = { up: 0, thin: 0, shared: 1, some: 2, most: 3, down: 4 } as const;
  const rcfg = $derived(res.cfg ?? app.boot?.monitor ?? null);
  const hist = $derived(res.data?.history);
  const slots = $derived(hist ? Math.max(1, Math.round((hist.hours * 3_600_000) / hist.cell)) : 0);
  const rows = $derived.by(() => {
    if (!hist) return [];
    const on = res.data!.config.resolvers;
    return hist.resolvers
      .filter((h) => on.includes(h.resolver_id))
      .map((h: MonitorHist) => {
        const bars = h.buckets.flatMap((b) => {
          const i = Math.round((b[0] - hist.since) / hist.cell);
          if (i < 0 || i >= slots || !b[1]) return [];
          const c = { sent: b[1], lost: b[1] - b[2] };
          const cls = lossClass(c) ?? 'up';
          return [{ i, x: i * CELL_W, h: Math.max(2, lossHeight(c, cls) * STRIP_H), cls }];
        });
        const down = h.outages.some((o) => o.recovered == null && !stopped(o, res.data!.config.interval_min, Date.now()));
        const p50s: (number | null)[] = Array(slots).fill(null);
        const p25s = [...p50s];
        const p75s = [...p50s];
        const pos = (v: number | null | undefined) => (v != null && v > 0 ? v : null);
        for (const b of h.buckets) {
          const i = Math.round((b[0] - hist.since) / hist.cell);
          if (i < 0 || i >= slots || pos(b[3]) == null) continue;
          p50s[i] = b[3];
          p25s[i] = pos(b[9]) ?? b[3];
          p75s[i] = pos(b[10]) ?? b[3];
        }
        return {
          id: h.resolver_id,
          name: resolverName(app.resolvers, h.resolver_id),
          bars,
          p50s,
          p25s,
          p75s,
          p50: h.buckets.reduce<number | null>((v, b) => b[3] ?? v, null),
          state: down ? 'down' : h.cycles > 0 ? 'ok' : 'none',
        };
      });
  });

  // Past six resolvers the colours stop telling them apart, so the lines go neutral, as on Reliability.
  const colour = (n: number) => (rows.length > 6 ? 'var(--ink-2)' : `var(--r-${n + 1})`);
  const chart = $derived.by(() => {
    const vs = rows.flatMap((r) => [...r.p25s, ...r.p50s, ...r.p75s].filter((v): v is number => v != null));
    if (!vs.length) return null;
    let [lo, hi] = [Math.log(Math.min(...vs)), Math.log(Math.max(...vs))];
    if (hi - lo < 0.1) [lo, hi] = [lo - 0.05, hi + 0.05];
    const y = (v: number | null) => (v == null ? null : PAD + (1 - (Math.log(v) - lo) / (hi - lo)) * (CHART_H - 2 * PAD));
    const xs = Array.from({ length: slots }, (_, i) => i * CELL_W + CELL_W / 2);
    return {
      lines: rows.map((r) => linePath(xs, r.p50s.map(y), CELL_W / 2)),
      bands: rows.map((r) => bandPath(xs, r.p75s.map(y), r.p25s.map(y), CELL_W / 2)),
      hi: Math.exp(hi),
      lo: Math.exp(lo),
    };
  });
  // The resolver whose row is pointed at or focused: its line and middle half stand out, the rest fade.
  let hot = $state<string | null>(null);
  // The loss strip: each hour's worst bar across the resolvers.
  const lost = $derived.by(() => {
    const worst = new Map<number, (typeof rows)[number]['bars'][number]>();
    for (const r of rows) for (const b of r.bars) if (!worst.has(b.i) || RANK[b.cls] > RANK[worst.get(b.i)!.cls]) worst.set(b.i, b);
    return [...worst.values()];
  });

  // The verdict: what the record says now, then how fresh it is and what the day held.
  const verdict = $derived.by(() => {
    if (!rcfg || (rcfg.enabled && !hist)) return '';
    if (!rcfg.enabled) return 'Monitoring is off';
    if (!rows.length) return 'No resolvers are being monitored';
    const down = rows.filter((r) => r.state === 'down');
    if (down.length === 1) return `${down[0].name} is not answering`;
    if (down.length === 2) return `${down[0].name} and ${down[1].name} are not answering`;
    if (down.length) return `${down.length} of ${rows.length} resolvers are not answering`;
    if (rows.every((r) => r.state === 'none')) return 'Waiting for the first check';
    return rows.length === 1 ? `${rows[0].name} is answering` : `All ${rows.length} resolvers are answering`;
  });
  const detail = $derived.by(() => {
    tick;
    if (!res.data) return '';
    const last = res.data.last;
    if (last == null) return rcfg?.enabled ? 'Not checked yet' : 'Switch it on to watch your resolvers';
    // Counted as the strips draw it: the hours in which any resolver lost answers.
    const bad = new Set(rows.flatMap((r) => r.bars.filter((b) => b.cls !== 'up').map((b) => b.i))).size;
    return `Checked ${ago(last)} · ${bad ? `answers lost in ${bad} of the last ${slots} h` : `none lost in the last ${slots} h`}`;
  });

  // Time
  const th = $derived(time.data?.history);
  const answering = $derived(th ? th.servers.filter((s) => s.stats.last_ok).length : 0);

  // Peering: the pair that shows a problem, else the first.
  const pair = $derived.by((): BorderPairHistory | null => {
    const ps = border.data?.history.pairs ?? [];
    const adds = (p: BorderPairHistory) => ('adds_ms' in p.verdict ? p.verdict.adds_ms : -1);
    return ps.reduce<BorderPairHistory | null>((best, p) => (!best || adds(p) > adds(best) ? p : best), null);
  });
  const added = $derived(pair?.last && pair.last.far_ms != null && pair.last.near_ms != null ? pair.last.far_ms - pair.last.near_ms : null);
  const cap = $derived(border.data?.cap ?? app.env?.trace ?? 'unsupported');

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') panel.hide();
  }
</script>

<svelte:window onfocus={wake} onkeydown={onKey} />
<svelte:document onvisibilitychange={wake} />

<div class="root">
  <div class="wrap" bind:this={content}>
    <div class="top">
      <label class="pill">
        <input
          type="checkbox"
          checked={rcfg?.enabled ?? false}
          disabled={!res.cfg || res.saving}
          onchange={(e) => res.save({ ...res.cfg!, enabled: e.currentTarget.checked })}
        />
        <span>{rcfg?.enabled ? `Monitoring · every ${rcfg.interval_min} min` : 'Monitoring off'}</span>
      </label>
      <button class="btn sm" onclick={() => panel.openMain()}>Open Recursa</button>
      <button class="btn sm ghost icon" aria-label="Settings" title="Settings" onclick={() => openSettings()}>
        <Icon name="gear" size={15} />
      </button>
    </div>

    <div class="lead">
      <h1>{verdict}</h1>
      <p class="fine">{detail}</p>
    </div>

    {#if rows.length}
      <section class="panel" aria-labelledby="h-res">
        <h2 id="h-res">Resolvers <span>last {HOURS} h</span></h2>
        <button class="chart" aria-label="Response time and lost answers, last {HOURS} hours: open Reliability" onclick={() => panel.openMain('/reliability')}>
          {#if chart}
            <svg class="lines" viewBox="0 0 {slots * CELL_W} {CHART_H}" preserveAspectRatio="none" aria-hidden="true">
              <g class="bands">
                {#each chart.bands as d, n (rows[n].id)}
                  <path class={['band', { hot: hot === rows[n].id, faded: hot != null && hot !== rows[n].id }]} style:--c={colour(n)} {d} />
                {/each}
              </g>
              {#each chart.lines as d, n (rows[n].id)}
                <path class={['ln', { faded: hot != null && hot !== rows[n].id }]} style:--c={colour(n)} {d} />
              {/each}
            </svg>
            <span class="scale hi">{ms(chart.hi)}</span>
            <span class="scale lo">{ms(chart.lo)}</span>
          {/if}
          <svg class="loss" viewBox="0 0 {slots * CELL_W} {STRIP_H}" preserveAspectRatio="none" aria-hidden="true">
            {#each lost as b (b.i)}
              <rect class={b.cls} x={b.x} y={STRIP_H - b.h} width={CELL_W - 1} height={b.h} />
            {/each}
          </svg>
        </button>
        <ul>
          {#each rows as r, n (r.id)}
            <li>
              <button
                class="row key"
                onclick={() => panel.openMain('/reliability')}
                onpointerenter={() => (hot = r.id)}
                onpointerleave={() => (hot = null)}
                onfocus={() => (hot = r.id)}
                onblur={() => (hot = null)}
              >
                <span class="name"><i class="sw-line" style:--c={colour(n)}></i>{r.name}</span>
                <span class={['val', { bad: r.state === 'down' }]}>{r.state === 'down' ? 'no answer' : ms(r.p50)}</span>
              </button>
            </li>
          {/each}
        </ul>
      </section>
    {/if}

    <section class="panel" aria-labelledby="h-also">
      <h2 id="h-also">Also watching</h2>
      <ul>
        <li>
          {#if time.cfg && !time.cfg.enabled}
            <div class="row also">
              <span class="name">Clock</span>
              <span class="note">Off</span>
              <label class="sw">
                <input type="checkbox" checked={false} disabled={time.saving} onchange={() => time.save({ ...time.cfg!, enabled: true })} />
                Turn on
              </label>
            </div>
          {:else}
            <button class="row also" onclick={() => panel.openMain('/time')}>
              <span class="name">Clock</span>
              {#if th && th.clock.median_ms != null}
                <span class="note">{answering} of {plural(th.servers.length, 'server')} answering</span>
                <span class="val">{signedMs(th.clock.median_ms, true)}</span>
              {:else}
                <span class="note">{th ? 'Waiting for a check' : ''}</span>
                <span class="val muted">–</span>
              {/if}
            </button>
          {/if}
        </li>
        <li>
          {#if cap === 'needs_admin' || cap === 'unsupported'}
            <div class="row also">
              <span class="name">Border link</span>
              <span class="note wide">{cap === 'needs_admin' ? 'Needs administrator rights' : 'Not available on this system'}</span>
            </div>
          {:else if border.cfg && !border.cfg.enabled}
            <div class="row also">
              <span class="name">Border link</span>
              <span class="note">Off</span>
              <label class="sw">
                <input type="checkbox" checked={false} disabled={border.saving} onchange={() => border.save({ ...border.cfg!, enabled: true })} />
                Turn on
              </label>
            </div>
          {:else}
            <button class="row also" onclick={() => panel.openMain('/network')}>
              <span class="name">Border link</span>
              {#if pair}
                {const v = $derived(borderHeadline(pair.verdict))}
                <span class={['note', { warn: v.warn }]}>{v.text}</span>
                <span class="val">{added == null ? '–' : signedMs(added, true)}</span>
              {:else}
                <span class="note">{border.data ? 'Waiting for a probe' : ''}</span>
                <span class="val muted">–</span>
              {/if}
            </button>
          {/if}
        </li>
      </ul>
    </section>

    {#if desktop}
      <footer>
        {#if app.boot?.caps.login_item}
          <label class="sw">
            <input type="checkbox" checked={login} onchange={(e) => setLogin(e.currentTarget.checked)} />
            Open at Login
          </label>
        {/if}
        <button class="btn sm ghost" onclick={() => panel.quit()}>Quit Recursa</button>
      </footer>
    {/if}
  </div>
</div>

<style>
  .root {
    height: 100%;
    overflow-y: auto;
    background: var(--bg);
  }
  /* Liquid Glass sits behind the window: it shows around the sheets. */
  :global(html.glass) .root {
    background: transparent;
    --ink-2: var(--ink);
    --ink-3: var(--ink);
    /* Rounder corners that follow the panel's own. */
    --r-md: 9px;
    --r-lg: 12px;
  }
  /* The header and footer sit on the glass: their controls take the translucent fills. */
  :global(html.glass) .top,
  :global(html.glass) footer {
    --surface: var(--glass-chip);
    --surface-2: var(--glass-tint);
    --surface-3: var(--glass-tint-2);
  }
  .wrap {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .pill {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 28px;
    padding: 0 10px;
    border-radius: var(--r-lg);
    background: var(--surface-3);
    font-size: var(--t-xs);
    font-weight: 560;
    white-space: nowrap;
    overflow: hidden;
  }
  .icon {
    width: 28px;
    padding: 0;
    justify-content: center;
  }
  /* The verdict sits on the panel's own plane, as the pages' verdicts do. */
  .lead {
    padding: 4px 4px 0;
  }
  h1 {
    margin: 0 0 2px;
    font-size: var(--t-md);
    font-weight: 600;
    letter-spacing: -0.01em;
    line-height: 1.25;
    min-height: 1.25em;
  }
  .fine {
    margin: 0;
    font-size: var(--t-xs);
    color: var(--ink-3);
    line-height: 1.4;
    min-height: 1.4em;
  }
  .panel {
    padding: 8px 12px 6px;
  }
  h2 {
    display: flex;
    justify-content: space-between;
    margin: 0 0 2px;
    font-size: var(--t-xs);
    font-weight: 560;
    color: var(--ink-2);
  }
  h2 span {
    font-weight: 400;
    color: var(--ink-3);
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li + li {
    border-top: 1px solid var(--rule);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 72px 60px;
    align-items: center;
    gap: 10px;
    width: calc(100% + 8px);
    height: 30px;
    margin: 0 -4px;
    padding: 0 4px;
    border: 0;
    border-radius: var(--r-md);
    background: none;
    text-align: left;
    font-size: var(--t-sm);
  }
  .row.also {
    grid-template-columns: auto minmax(0, 1fr) auto;
  }
  button.row:hover {
    background: var(--surface-2);
  }
  .name,
  .note {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .note {
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .note.warn {
    color: var(--warning);
  }
  .val {
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .val.bad {
    color: var(--critical);
  }
  .muted {
    color: var(--ink-3);
  }
  .chart {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 4px;
    width: calc(100% + 8px);
    margin: 0 -4px 6px;
    padding: 6px 44px 6px 4px;
    border: 0;
    border-radius: var(--r-md);
    background: none;
  }
  .chart:hover {
    background: var(--surface-2);
  }
  /* Rows and the chart answer the pointer the way the sidebar does: a tint over the glass, and a slight give when pressed. */
  button.row,
  .chart {
    transition:
      background-color var(--dur-fast) var(--ease-out),
      scale 160ms var(--ease-out);
  }
  button.row:active,
  .chart:active {
    scale: 0.985;
  }
  :global(html.glass) button.row:hover,
  :global(html.glass) .chart:hover {
    background: var(--glass-tint);
  }
  .chart svg {
    display: block;
    width: 100%;
  }
  .lines {
    height: 84px;
  }
  .loss {
    height: 10px;
  }
  .ln {
    fill: none;
    stroke: var(--c);
    stroke-width: 1.5;
    stroke-linejoin: round;
    stroke-linecap: round;
    vector-effect: non-scaling-stroke;
    transition: opacity 120ms;
  }
  .ln.faded {
    opacity: 0.25;
  }
  /* Each resolver's middle half (p25 to p75), blended as on Reliability so overlaps deepen. */
  .bands {
    isolation: isolate;
  }
  .band {
    fill: var(--c);
    fill-opacity: 0.14;
    mix-blend-mode: multiply;
    transition: fill-opacity 120ms;
  }
  .band.hot {
    fill-opacity: 0.3;
  }
  .band.faded {
    fill-opacity: 0.05;
  }
  :global(:root[data-theme='dark']) .band {
    mix-blend-mode: screen;
  }
  @media (prefers-color-scheme: dark) {
    :global(:root:not([data-theme='light'])) .band {
      mix-blend-mode: screen;
    }
  }
  .scale {
    position: absolute;
    right: 4px;
    font-size: var(--t-xs);
    font-variant-numeric: tabular-nums;
    color: var(--ink-3);
  }
  .scale.hi {
    top: 4px;
  }
  .scale.lo {
    top: 58px;
  }
  .row.key {
    grid-template-columns: minmax(0, 1fr) auto;
  }
  .sw-line {
    display: inline-block;
    width: 12px;
    height: 2px;
    margin: 0 8px 0 0;
    vertical-align: middle;
    border-radius: 1px;
    background: var(--c);
  }
  rect {
    fill: var(--ink-3);
  }
  rect.some {
    fill: var(--warning);
  }
  rect.most {
    fill: var(--serious);
  }
  rect.down {
    fill: var(--critical);
  }
  rect.shared {
    fill: var(--ink-2);
  }
  .sw {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: var(--t-xs);
    color: var(--ink-2);
  }
  footer {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 0 4px;
  }
</style>
