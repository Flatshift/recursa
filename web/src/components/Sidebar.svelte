<script lang="ts">
  // Source list: the app's places, then its runs, newest first.
  import { fromAction } from 'svelte/attachments';
  import { app, RELEASES } from '../lib/store.svelte';
  import { mac, mobile, openSettings, SEPARATOR, shell } from '../lib/api';
  import { shortcut } from '../lib/keys';
  import { dragRegion } from '../lib/drag';
  import { menu } from '../lib/menu.svelte';
  import { ms, shortWhen } from '../lib/format';
  import type { RunRow } from '../lib/types';
  import Icon from './Icon.svelte';
  import Mark from './Mark.svelte';

  const places = [
    { href: '/', label: 'Benchmark', icon: 'play', match: 'bench', key: '1' },
    { href: '/resolvers', label: 'Resolvers', icon: 'list', match: 'resolvers', key: '2' },
    { href: '/reliability', label: 'Reliability', icon: 'pulse', match: 'reliability', key: '3' },
    { href: '/time', label: 'Time', icon: 'clock', match: 'time', key: '5' },
    { href: '/network', label: 'Peering', icon: 'network', match: 'network', key: '6' },
    { href: '/method', label: 'Method', icon: 'book', match: 'method', key: '4' },
    { href: '/settings', label: 'Settings', icon: 'gear', match: 'settings', key: ',' },
  ] as const;

  const stored = $derived(app.boot?.runs ?? []);
  const listed = $derived(app.live && !stored.some((r) => r.id === app.live!.id) ? [app.live, ...stored] : stored);
  const runs = $derived(listed.map((r) => (app.revised.has(r.id) ? { ...r, summary: { ...r.summary, best: app.revised.get(r.id) } } : r)));
  $effect(() => app.reviseOldRuns(stored));
  const liveId = $derived(app.liveId);
  const current = $derived(app.route.name === 'run' ? app.route.id : null);
  const monitoring = $derived(app.boot?.monitor ?? null);
  const border = $derived(app.boot?.border_monitor ?? null);
  const clock = $derived(app.boot?.ntp_monitor ?? null);

  function go(e: MouseEvent, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    app.navigate(href);
  }

  const done = (r: RunRow) => r.status !== 'running' && r.id !== liveId;

  // One menu for a run, from its "…" button or a right-click: the same actions either way.
  function runMenu(e: MouseEvent, r: RunRow, anchor?: HTMLElement) {
    const ok = done(r);
    menu.show(
      e,
      [
        { id: 'open', label: 'Open' },
        SEPARATOR,
        ...(app.boot?.caps.export
          ? [{ id: 'csv', label: 'Export Samples as CSV…', enabled: ok }, { id: 'json', label: 'Export Run as JSON…', enabled: ok }, SEPARATOR]
          : []),
        { id: 'save', label: r.saved ? 'Unsave Run' : 'Save Run', enabled: ok },
        { id: 'delete', label: 'Delete Run…', enabled: ok },
      ],
      (id) => {
        if (id === 'delete') app.deleteRun(r.id);
        else if (id === 'save') app.setSaved(r.id, !r.saved);
        else if (id === 'csv' || id === 'json') app.exportRun(id, r.id);
        else if (current !== r.id) app.navigate(`/run/${r.id}`);
      },
      anchor,
    );
  }

  // The list's own menu, next to its heading.
  function runsMenu(e: MouseEvent) {
    menu.show(
      e,
      [
        { id: 'clear', label: 'Clear All Runs…', enabled: runs.length > 0 },
        SEPARATOR,
        { id: 'keep', label: 'Run History Settings…' },
      ],
      (id) => {
        if (id === 'clear') app.clearRuns();
        else settings(e, 'history');
      },
      e.currentTarget as HTMLElement,
    );
  }

  // Delete or Backspace on a focused run, as in a file list.
  function runKey(e: KeyboardEvent, r: RunRow) {
    if (e.repeat || e.metaKey || e.ctrlKey || e.altKey) return;
    const to = { ArrowDown: 1, ArrowUp: -1, Home: 0, End: 0 }[e.key];
    if (to != null) {
      const items = [...(e.currentTarget as HTMLElement).closest('ol')!.querySelectorAll<HTMLElement>('a.run')];
      const i = items.indexOf(e.currentTarget as HTMLElement);
      items[e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : Math.min(items.length - 1, Math.max(0, i + to))]?.focus();
      e.preventDefault();
      return;
    }
    if ((e.key === 'Delete' || e.key === 'Backspace') && done(r)) {
      e.preventDefault();
      app.deleteRun(r.id);
    }
  }

  function settings(e: MouseEvent, section?: string) {
    if (app.boot?.caps.settings_window) return openSettings(section);
    go(e, section ? `/settings#${section}` : '/settings');
  }

  // The selection among the places is one pill that slides to the current place. Its spot is measured from that
  // place and handed to CSS; a run being the selection leaves no place picked, and the pill goes.
  let placesEl = $state<HTMLElement>();
  $effect(() => {
    // The Settings row turns from a link into a button once the app knows it has a Settings window.
    void [app.route.name, app.boot];
    if (!placesEl || mobile) return;
    const on = placesEl.querySelector<HTMLElement>('.item.on');
    if (on) {
      placesEl.style.setProperty('--sel-y', `${on.offsetTop}px`);
      placesEl.style.setProperty('--sel-h', `${on.offsetHeight}px`);
    }
    placesEl.classList.toggle('sel', !!on);
  });
</script>

<nav class="side chrome" aria-label="Sidebar">
  <div class="top" {@attach fromAction(dragRegion)}>
    {#snippet mark()}
      <Mark size={mac ? 16 : 20} />
      <span>Recursa</span>
    {/snippet}
    <!-- In the Mac app the brand sits beside the traffic lights; the rest of the row is the window's drag handle. -->
    <a class="brand" href="/" onclick={(e) => go(e, '/')} aria-label="Recursa">{@render mark()}</a>
  </div>

  <ul class="places" bind:this={placesEl}>
    <li class="pill" aria-hidden="true"></li>
    {#each places as p}
      {const on = $derived(app.route.name === p.match)}
      <li>
        {#if p.match === 'settings' && app.boot?.caps.settings_window}
          <!-- On the desktop Settings opens its own window, so it is a button rather than a link to a place: set a step
               apart, with the ellipsis a menu gives a command that opens a window. -->
          <button type="button" class="item util" onclick={() => openSettings()} title={`${p.label}… (${shortcut(`cmd+${p.key}`)})`}>
            <span class="ic"><Icon name={p.icon} size={16} /></span>
            <span>{p.label}…</span>
          </button>
        {:else}
          <a
            href={p.href}
            class={['item', { on }]}
            aria-current={on ? 'page' : undefined}
            onclick={(e) => go(e, p.href)}
            title={shell ? `${p.label} (${shortcut(`cmd+${p.key}`)})` : undefined}
          >
            <span class="ic"><Icon name={p.icon} size={mobile ? 20 : 16} /></span>
            <span>{p.label}</span>
          </a>
        {/if}
      </li>
    {/each}
  </ul>

  <div class="runs-h">
    <span>Runs</span>
    {#if runs.length}<span class="num count">{runs.length}</span>{/if}
    <button class="act h" aria-label="Run history actions" title="Clear runs, run history settings" onclick={runsMenu}><Icon name="more" size={mobile ? 18 : 13} /></button>
  </div>
  <ol class="runs scroll" aria-label="Runs">
    {#each runs as r (r.id)}
      {const live = $derived(r.id === liveId)}
      {const on = $derived(r.id === current)}
      <li class={['row', { on, saved: r.saved }]}>
        <a
          href="/run/{r.id}"
          class={['item run', { on }]}
          aria-current={on ? 'page' : undefined}
          onclick={(e) => go(e, `/run/${r.id}`)}
          oncontextmenu={(e) => runMenu(e, r)}
          onkeydown={(e) => runKey(e, r)}
        >
          <span class="rt">
            {#if live}<span class="dot" aria-hidden="true"></span>{/if}
            <span>{shortWhen(r.started_at)}</span>
            {#if mobile && !live && r.summary.best && r.summary.mode !== 'extended'}<span class="num score chip" title="Speed score">{ms(r.summary.best.composite_ms)}</span>{/if}
          </span>
          <span class="rb">
            {#if live}
              <span class="live">Measuring…</span>
            {:else if r.summary.mode === 'extended'}
              <span class="who" title={r.summary.verdict}>Extended · {r.summary.best ? r.summary.best.label + (r.summary.best.tied_with ? ` or ${r.summary.best.tied_with}` : '') : r.status === 'cancelled' ? 'Stopped' : (r.summary.verdict?.split(':')[0] ?? 'No verdict')}</span>
            {:else if r.summary.best?.tied_with}
              <span class="who" title="Tied for fastest: too close for this run to call">{r.summary.best.label} or {r.summary.best.tied_with}</span>
            {:else if r.summary.best}
              <span class="who">{r.summary.best.label}</span>{#if !mobile}
                <span class="num chip" title="Speed score">{ms(r.summary.best.composite_ms)}</span>{/if}
            {:else}
              <span class="faint">{r.status === 'cancelled' ? 'Stopped' : 'No reliable pick'}</span>
            {/if}
          </span>
        </a>
        <!-- The row's actions, shown on hover, focus and selection; the saved mark stays. -->
        {#if done(r)}
          <span class="acts">
            <button
              class={['act save', { on: r.saved }]}
              aria-pressed={r.saved}
              aria-label={r.saved ? 'Unsave run' : 'Save run'}
              title={r.saved ? 'Saved: kept when runs are cleared. Click to unsave.' : 'Save run: keep it when runs are cleared or cleaned up'}
              onclick={() => app.setSaved(r.id, !r.saved)}><Icon name="bookmark" size={mobile ? 17 : 12} /></button
            >
            <button class="act" aria-label="Run actions" title="Export, save or delete" onclick={(e) => runMenu(e, r, e.currentTarget as HTMLElement)}
              ><Icon name="more" size={mobile ? 18 : 13} /></button
            >
          </span>
        {/if}
      </li>
    {:else}
      <li class="empty">Finished benchmarks appear here.</li>
    {/each}
  </ol>

  <div class="foot">
    <div class="mons">
    {#if app.update?.available}
      <a class="update" href={RELEASES} target="_blank" rel="noreferrer">Recursa {app.update.available} is available <Icon name="external" size={12} /></a>
    {/if}
    <span class="mons-h">Monitoring</span>
    <a
      class={['mon', { on: monitoring?.enabled }]}
      href="/reliability"
      onclick={(e) => go(e, '/reliability')}
      title={monitoring?.enabled ? `Background monitoring runs every ${monitoring.interval_min} min. Open Reliability.` : 'Background monitoring is off. Open Reliability to switch it on.'}
    >
      <span class="dot" aria-hidden="true"></span>
      <span class="ml">
        <span class="mt">Resolver</span>
        <span class="sub">{#if monitoring?.enabled}Every {monitoring.interval_min} min{:else}Off{/if}</span>
      </span>
      <Icon name="pulse" size={mobile ? 18 : 14} />
      <Icon name="chevron-right" size={mobile ? 16 : 12} />
    </a>
    {#if clock}
      <a
        class={['mon', { on: clock.enabled }]}
        href="/time/monitor"
        onclick={(e) => go(e, '/time/monitor')}
        title={clock.enabled ? `Time servers are checked every ${clock.interval_min} min. Open Time.` : 'Time monitoring is off. Open Time to switch it on.'}
      >
        <span class="dot" aria-hidden="true"></span>
        <span class="ml">
          <span class="mt">Time</span>
          <span class="sub">{#if clock.enabled}Every {clock.interval_min} min{:else}Off{/if}</span>
        </span>
        <Icon name="clock" size={mobile ? 18 : 14} />
        <Icon name="chevron-right" size={mobile ? 16 : 12} />
      </a>
    {/if}
    {#if border}
      <a
        class={['mon', { on: border.enabled }]}
        href="/network/monitor"
        onclick={(e) => go(e, '/network/monitor')}
        title={border.enabled ? `Border links are probed every ${border.interval_min} min. Open Peering.` : 'Border probing is off. Open Peering to switch it on.'}
      >
        <span class="dot" aria-hidden="true"></span>
        <span class="ml">
          <span class="mt">Peering</span>
          <span class="sub">{#if border.enabled}Every {border.interval_min} min{:else}Off{/if}</span>
        </span>
        <Icon name="network" size={mobile ? 18 : 14} />
        <Icon name="chevron-right" size={mobile ? 16 : 12} />
      </a>
    {/if}
    </div>
  </div>
</nav>

<style>
  .side {
    display: grid;
    grid-template-rows: var(--bar-h) auto auto minmax(0, 1fr) auto;
    /* minmax(0, …): the footer's label must not widen the column past the slot. */
    grid-template-columns: minmax(0, 1fr);
    height: 100%;
    min-height: 0;
    background: var(--side);
    border-right: 1px solid var(--rule);
    font-size: var(--t-sm);
  }
  .top {
    display: flex;
    align-items: center;
    padding: 0 16px;
  }
  .brand {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: var(--ink);
    font-size: var(--t-base);
    font-weight: 680;
    text-decoration: none;
  }
  /* Mac app: beside the traffic lights, which the app measures (--lights, 0 in full screen), and a size down. */
  :global(html.mac) .top {
    padding-left: max(16px, calc(var(--lights, 70px) + 14px));
  }
  :global(html.mac) .brand {
    gap: 7px;
    font-size: var(--t-sm);
    font-weight: 650;
  }
  ul,
  ol {
    list-style: none;
    margin: 0;
    padding: 0 8px;
  }
  .places {
    padding: 4px 8px 6px;
  }
  .item {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 32px;
    padding: 0 10px;
    border-radius: var(--r-md);
    color: var(--ink);
    text-decoration: none;
    cursor: default;
  }
  .item :global(svg) {
    color: var(--ink-3);
    flex: none;
  }
  .item:hover {
    background: color-mix(in oklch, var(--side-sel) 45%, transparent);
  }
  .item.on {
    background: var(--side-sel);
  }
  .item.on :global(svg) {
    color: var(--accent-text);
  }
  .places {
    position: relative;
  }
  .pill {
    position: absolute;
    left: 8px;
    right: 8px;
    top: 0;
    height: var(--sel-h, 32px);
    translate: 0 var(--sel-y, 0);
    border-radius: var(--r-md);
    background: var(--side-sel);
    opacity: 0;
    pointer-events: none;
    transition:
      translate 360ms var(--spring),
      opacity var(--dur-fast) var(--ease-out);
  }
  .places:global(.sel) .pill {
    opacity: 1;
  }
  .places:global(.sel) .item {
    position: relative;
  }
  .places:global(.sel) .item.on {
    background: transparent;
  }
  @media (prefers-reduced-motion: reduce) {
    .pill {
      transition: none;
    }
  }
  /* Each place has a line glyph in one fixed box, so the labels start on one line. No hue: the sidebar is chrome. */
  .ic {
    display: grid;
    place-items: center;
    flex: none;
    width: 16px;
    height: 16px;
  }
  /* The Settings button: a step of air above it. */
  button.item {
    width: 100%;
    border: 0;
    background: none;
  }
  .util {
    margin-top: 6px;
  }
  .places .item.on > span:not(.ic) {
    font-weight: 600;
  }
  .runs-h {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 14px 12px 6px 18px;
    font-size: var(--t-xs);
    font-weight: 620;
    color: var(--ink-2);
  }
  .count {
    flex: 1;
    font-weight: 500;
  }
  /* Small quiet buttons: the list's menu by its heading, and each row's save and "…". */
  .act {
    display: grid;
    place-items: center;
    width: 22px;
    height: 20px;
    border: 0;
    border-radius: var(--r-sm);
    background: transparent;
    color: var(--ink-3);
    cursor: default;
  }
  .act:hover {
    background: color-mix(in oklch, var(--ink) 9%, transparent);
    color: var(--ink);
  }
  .act:active {
    background: color-mix(in oklch, var(--ink) 15%, transparent);
  }
  .act.h {
    margin-left: auto;
  }
  .row {
    position: relative;
  }
  .acts {
    position: absolute;
    top: 4px;
    right: 10px;
    display: flex;
    gap: 1px;
    opacity: 0;
    transition: opacity 160ms var(--ease-out);
  }
  .row:hover .acts,
  .row:focus-within .acts,
  .row.on .acts,
  .acts:has(.act:focus-visible) {
    opacity: 1;
  }
  /* A saved run always shows its mark, filled. */
  .row.saved .acts {
    opacity: 1;
  }
  /* Hover-only: on touch, a tap that reveals content is spent on hover and never clicks. */
  @media (hover: hover) {
    .row.saved:not(:hover):not(:focus-within):not(.on) .act:not(.save) {
      opacity: 0;
    }
  }
  .act.save.on :global(svg) {
    fill: currentColor;
  }
  .row.on .act {
    color: var(--ink-2);
  }
  .row.on .act:hover {
    color: var(--ink);
  }
  @media (hover: none) {
    .acts {
      opacity: 1;
    }
  }
  /* The phone drawer: the same list at finger size. Rows 48/56 pt, 44 pt buttons always showing. */
  :global(html.mobile) .side {
    grid-template-rows: auto auto auto minmax(0, 1fr) auto;
    padding-left: env(safe-area-inset-left);
    font-size: var(--t-base);
  }
  :global(html.mobile) .top {
    padding: calc(env(safe-area-inset-top) + 14px) 20px 8px;
  }
  :global(html.mobile) .brand {
    font-size: var(--t-md);
  }
  :global(html.mobile) ul,
  :global(html.mobile) ol {
    padding: 0 10px;
  }
  :global(html.mobile) .item {
    min-height: 48px;
    gap: 14px;
    padding: 0 12px;
    border-radius: var(--r-lg);
  }
  :global(html.mobile) .item:hover {
    background: none;
  }
  :global(html.mobile) .item.on {
    background: var(--side-sel);
  }
  :global(html.mobile) .ic {
    width: 20px;
    height: 20px;
  }
  :global(html.mobile) .item:active {
    background: var(--side-sel);
  }
  :global(html.mobile) .runs-h {
    padding: 18px 10px 4px 22px;
    font-size: var(--t-sm);
  }
  :global(html.mobile) .act {
    width: 44px;
    height: 44px;
    opacity: 1;
    border-radius: var(--r-md);
  }
  :global(html.mobile) .act:hover {
    background: none;
    color: var(--ink-3);
  }
  :global(html.mobile) .runs {
    max-height: calc(100% - 12px);
    margin: 0 10px 12px;
    padding: 4px;
  }
  :global(html.mobile) .run {
    min-height: 56px;
    gap: 2px;
    padding: 8px 100px 8px 8px;
  }
  :global(html.mobile) .run.on,
  :global(html.mobile) .run:active {
    background: var(--sel);
  }
  :global(html.mobile) .rt {
    font-size: var(--t-sm);
  }
  :global(html.mobile) .rb {
    font-size: var(--t-base);
  }
  :global(html.mobile) .acts {
    top: 50%;
    right: 8px;
    gap: 0;
    transform: translateY(-50%);
  }
  :global(html.mobile) .empty {
    padding: 8px 12px;
    font-size: var(--t-sm);
  }
  :global(html.mobile) .foot {
    padding: 10px 12px calc(10px + env(safe-area-inset-bottom));
  }
  :global(html.mobile) .mon {
    height: 56px;
    padding: 0 12px 0 14px;
    border-radius: var(--r-lg);
    font-size: var(--t-sm);
  }
  @media (prefers-reduced-motion: reduce) {
    .acts {
      transition: none;
    }
  }
  /* Runs sit in a tray one surface step up, ringed by a hairline. It hugs its rows and scrolls only when it must. */
  .runs {
    align-self: start;
    max-height: calc(100% - 10px);
    margin: 0 8px 10px;
    padding: 4px;
    background: var(--surface);
    border: 1px solid var(--rule);
    border-radius: var(--r-lg);
  }
  .run {
    display: grid;
    gap: 0;
    padding: 4px 6px;
    line-height: 1.3;
  }
  /* On the tray's surface the selection is the on-surface step, not the sidebar's. */
  .run:hover {
    background: color-mix(in oklch, var(--sel) 60%, transparent);
  }
  .run.on {
    background: var(--sel);
  }
  .rt {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .rb {
    font-size: var(--t-xs);
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  /* Phone: the score rides on the date line, and the winner (or a tie, "A or B") wraps to two lines before it is cut. */
  :global(html.mobile) .rb {
    white-space: normal;
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    line-height: 1.25;
  }
  :global(html.mobile) .rt .score {
    margin-left: auto;
  }
  /* The speed score as a quiet neutral chip; a live run is marked by its dot. */
  .chip {
    padding: 0 4px;
    border-radius: var(--r-sm);
    background: color-mix(in oklch, var(--ink) 7%, transparent);
    color: var(--ink-2);
    font-size: var(--t-2xs);
    line-height: 16px;
  }
  .live {
    color: var(--ink);
    font-weight: 560;
  }
  .faint {
    color: var(--ink-3);
  }
  .item.on .rt {
    color: var(--ink-2);
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--s-uncached);
    position: relative;
    isolation: isolate;
  }
  /* The ring behind the dot grows by transform and fades, so the pulse never repaints. */
  .dot::after {
    content: '';
    position: absolute;
    inset: 0;
    z-index: -1;
    border-radius: 50%;
    background: var(--s-uncached);
    opacity: 0;
    animation: pulse 1.4s var(--ease-out) infinite;
  }
  @keyframes pulse {
    0% {
      transform: scale(1);
      opacity: 0.55;
    }
    100% {
      transform: scale(2.5);
      opacity: 0;
    }
  }
  .empty {
    padding: 6px 8px;
    font-size: var(--t-xs);
    color: var(--ink-3);
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 10px 10px 12px;
    border-top: 1px solid var(--rule);
  }
  /* A button, not a caption: a raised surface with a hairline, a status dot and a chevron that says it goes somewhere. */
  .mons {
    flex: 1;
    min-width: 0;
    display: grid;
    gap: 6px;
  }
  .update {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 8px 4px;
    font-size: var(--t-xs);
  }
  /* Same voice as the Runs heading, on the same left edge. */
  .mons-h {
    padding: 0 8px 2px;
    font-size: var(--t-xs);
    font-weight: 620;
    color: var(--ink-2);
  }
  :global(html.mobile) .mons-h {
    padding: 0 10px 2px;
    font-size: var(--t-sm);
  }
  .mon {
    display: flex;
    flex: 1;
    align-items: center;
    gap: 8px;
    min-width: 0;
    height: 38px;
    padding: 0 8px 0 10px;
    border: 1px solid var(--rule);
    border-radius: var(--r-md);
    background: var(--surface);
    font-size: var(--t-xs);
    color: var(--ink);
    text-decoration: none;
    cursor: default;
    transition: background-color var(--dur-fast) var(--ease-out), border-color var(--dur-fast) var(--ease-out);
  }
  .mon:hover {
    background: var(--surface-2);
    border-color: color-mix(in oklch, var(--ink-3) 45%, var(--rule));
    text-decoration: none;
  }
  .mon:active {
    background: var(--surface-3);
  }
  .mon :global(svg) {
    flex: none;
    color: var(--ink-3);
  }
  .mon:hover :global(svg) {
    color: var(--ink);
  }
  .ml {
    flex: 1;
    min-width: 0;
    display: grid;
    line-height: 1.2;
  }
  .mt {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .sub {
    font-size: var(--t-2xs);
    font-weight: 400;
    color: var(--ink-2);
  }
  /* A short window: one-line buttons, so the run list keeps its room. */
  @media (max-height: 680px) {
    :global(html:not(.mobile)) .foot {
      padding-block: 8px;
    }
    :global(html:not(.mobile)) .mons {
      gap: 4px;
    }
    :global(html:not(.mobile)) .mon {
      height: 26px;
    }
    :global(html:not(.mobile)) .ml {
      display: flex;
      align-items: baseline;
      justify-content: space-between;
      gap: 8px;
    }
  }
  .mon .dot {
    flex: none;
    background: transparent;
    box-shadow: inset 0 0 0 1.5px var(--ink-3);
  }
  .mon .dot::after {
    display: none;
  }
  .mon.on .dot {
    background: var(--good);
    box-shadow: none;
  }
  @media (prefers-reduced-motion: reduce) {
    .mon {
      transition: none;
    }
    .dot::after {
      animation: none;
    }
  }
</style>
