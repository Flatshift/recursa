<script lang="ts">
  // The window's toolbar, which is also its title bar in the desktop app: a title on the
  // left, the page's view switcher in the middle, its actions on the right.
  import type { Snippet } from 'svelte';
  import { app } from '../lib/store.svelte';
  import { shortcut } from '../lib/keys';
  import { mobile } from '../lib/api';
  import Icon from './Icon.svelte';

  let {
    title,
    subtitle = '',
    center,
    actions,
  }: { title: string; subtitle?: string; center?: Snippet; actions?: Snippet } = $props();

  // On the phone a pushed page (a run, settings) gets a Back chevron instead of
  // the drawer button; the drawer is still a swipe away.
  const parent: Record<string, string> = { run: '/', settings: '/' };
  const back = $derived(mobile ? parent[app.route.name] : undefined);
  function goBack() {
    if (history.length > 1) history.back();
    else app.navigate(back!);
  }

  // A view switcher in the bar gets one bubble that slides to the picked tab, in place of a fill on each tab. Its
  // place is measured from the picked button and handed to CSS, again whenever the pick or the layout changes.
  // Over Liquid Glass the bubble is a lens: it carries a copy of the tabs, held in register with the real ones, which
  // CSS enlarges while the bubble is lifted, so what passes under it is magnified.
  let bar = $state<HTMLElement>();
  $effect(() => {
    if (!bar) return;
    const el = bar;
    const glass = document.documentElement.classList.contains('glass');
    const timers = new WeakMap<HTMLElement, ReturnType<typeof setTimeout>>();
    const copied = new WeakMap<HTMLElement, string>();
    const lens = (seg: HTMLElement) => {
      const tabs = [...seg.children].filter((c) => c.tagName === 'BUTTON');
      const sig = tabs.map((t) => t.outerHTML).join('');
      if (copied.get(seg) === sig && seg.querySelector(':scope > .lens')) return;
      copied.set(seg, sig);
      let inner = seg.querySelector<HTMLElement>(':scope > .lens > .lens-in');
      if (!inner) {
        const l = document.createElement('span');
        l.className = 'lens';
        l.inert = true;
        l.setAttribute('aria-hidden', 'true');
        inner = document.createElement('span');
        inner.className = 'lens-in';
        l.append(inner);
        seg.append(l);
      }
      inner.replaceChildren(...tabs.map((t) => t.cloneNode(true)));
    };
    const place = () => {
      for (const seg of el.querySelectorAll<HTMLElement>('.segmented')) {
        const on = seg.querySelector<HTMLElement>(":scope > button:is(.on, [aria-selected='true'], [aria-pressed='true'])");
        if (on) {
          const [a, b] = [seg.getBoundingClientRect(), on.getBoundingClientRect()];
          const x = `${b.left - a.left}px`;
          // On its way to another tab the bubble is lifted, as it is while pressed.
          if (seg.classList.contains('thumb') && seg.style.getPropertyValue('--thumb-x') !== x) {
            seg.classList.add('moving');
            clearTimeout(timers.get(seg));
            timers.set(seg, setTimeout(() => seg.classList.remove('moving'), 110));
          }
          seg.style.setProperty('--thumb-x', x);
          seg.style.setProperty('--thumb-w', `${b.width}px`);
          if (glass) lens(seg);
        }
        seg.classList.toggle('thumb', !!on);
      }
    };
    // The lens is ours: changes inside it, or its own arrival, are not a reason to measure again.
    const picks = new MutationObserver((recs) => {
      const ours = (n: Node) => n instanceof Element && !!n.closest('.lens');
      if (recs.some((r) => !ours(r.target) && ![...r.addedNodes, ...r.removedNodes].some(ours))) place();
    });
    picks.observe(el, { subtree: true, childList: true, attributes: true, attributeFilter: ['class', 'aria-selected', 'aria-pressed'] });
    const sizes = new ResizeObserver(place);
    sizes.observe(el);
    place();
    return () => {
      picks.disconnect();
      sizes.disconnect();
    };
  });
</script>

<header class="toolbar chrome" class:bare={!app.sidebar} data-tauri-drag-region="deep" bind:this={bar}>
  {#if back}
    <button class="tb-icon" aria-label="Back" onclick={goBack}><Icon name="chevron-left" size={22} /></button>
  {:else}
    <button
      class="tb-icon"
      aria-label={app.sidebar ? 'Hide sidebar' : 'Show sidebar'}
      aria-pressed={app.sidebar}
      title={mobile ? undefined : `${app.sidebar ? 'Hide' : 'Show'} sidebar (${shortcut('ctrl+cmd+S')})`}
      onclick={() => app.setSidebar(!app.sidebar, !mobile)}><Icon name={mobile ? 'menu' : 'sidebar'} size={mobile ? 20 : 16} /></button
    >
  {/if}
  <div class="title">
    <h1>{title}</h1>
    {#if subtitle}<p>{subtitle}</p>{/if}
  </div>
  {#if center}<div class="center">{@render center()}</div>{/if}
  {#if actions}<div class="actions">{@render actions()}</div>{/if}
</header>

<style>
  /* Damped springs: the slide, and a looser one for the lens settling back to rest. */
  .toolbar {
    --spring: linear(0, 0.043, 0.148, 0.284, 0.429, 0.567, 0.691, 0.796, 0.879, 0.942, 0.988, 1.018, 1.035, 1.044, 1.046, 1.044, 1.038, 1.032, 1.025, 1.019, 1.014, 1.009, 1.005, 1.002, 1, 0.999, 0.998, 0.998, 1);
    --spring-soft: linear(0, 0.071, 0.244, 0.462, 0.682, 0.874, 1.021, 1.118, 1.167, 1.179, 1.163, 1.13, 1.09, 1.051, 1.018, 0.993, 0.977, 0.969, 0.968, 0.972, 0.978, 0.985, 0.992, 0.998, 1.002, 1.004, 1.006, 1.006, 1.005, 1.004, 1.003, 1.001, 1);
  }
  .toolbar {
    container: toolbar / inline-size;
    display: flex;
    align-items: center;
    gap: 14px;
    height: var(--bar-h);
    padding: 0 14px 0 10px;
    border-bottom: 1px solid var(--rule);
    background: var(--bg);
    min-width: 0;
  }
  /* The view switcher's bubble: one raised chip that slides to the picked tab with a little overshoot, and swells
     while the control is pressed. */
  .toolbar :global(.segmented.thumb) {
    position: relative;
  }
  .toolbar :global(.segmented.thumb::before) {
    content: '';
    position: absolute;
    inset: 2px auto 2px 0;
    width: var(--thumb-w);
    translate: var(--thumb-x);
    border-radius: var(--r-sm);
    background: var(--surface);
    box-shadow: 0 0 0 0.5px color-mix(in oklch, var(--ink) 14%, transparent);
    transition:
      translate 360ms var(--spring),
      width 360ms var(--spring),
      scale 160ms var(--ease-out);
  }
  .toolbar :global(.segmented.thumb:active::before),
  .toolbar :global(.segmented.thumb.moving::before) {
    scale: 1.06 1.14;
  }
  .toolbar :global(.segmented.thumb button) {
    position: relative;
    background: transparent;
    box-shadow: none;
  }
  @media (prefers-reduced-motion: reduce) {
    .toolbar :global(.segmented.thumb::before) {
      transition: none;
    }
  }
  /* Over Liquid Glass the bubble is a lens (the `.lens` the script adds; the drawn bubble steps aside). At rest it is
     a flat chip. Lifted, while it travels or is pressed, it grows, clears and gains a bevelled rim, and the copy of
     the tabs inside it grows with it, so what it passes over is magnified. It is drawn, not refracted: a page can't
     warp what is under it. */
  .toolbar :global(.lens) {
    display: none;
  }
  :global(html.glass) .toolbar {
    --lens-hi: oklch(1 0 0 / 0.85);
    --lens-shade: oklch(0 0 0 / 0.16);
    --lens-edge: oklch(0 0 0 / 0.2);
    --lens-clear: color-mix(in oklch, var(--bg) 86%, transparent);
    --lens-cool: oklch(0.8 0.14 225 / 0.3);
    --lens-warm: oklch(0.8 0.14 15 / 0.28);
  }
  :global(html.glass[data-theme='dark']) .toolbar {
    --lens-hi: oklch(1 0 0 / 0.36);
    --lens-shade: oklch(0 0 0 / 0.45);
    --lens-edge: oklch(1 0 0 / 0.16);
  }
  @media (prefers-color-scheme: dark) {
    :global(html.glass:not([data-theme='light'])) .toolbar {
      --lens-hi: oklch(1 0 0 / 0.36);
      --lens-shade: oklch(0 0 0 / 0.45);
      --lens-edge: oklch(1 0 0 / 0.16);
    }
  }
  :global(html.glass) .toolbar :global(.segmented.thumb::before) {
    content: none;
  }
  :global(html.glass) .toolbar :global(.segmented.thumb),
  :global(html.glass) .toolbar :global(.segmented.thumb button),
  :global(html.glass) .toolbar :global(.lens) {
    border-radius: 999px;
  }
  :global(html.glass) .toolbar :global(.segmented.thumb > .lens) {
    display: block;
    position: absolute;
    inset: 2px auto 2px 0;
    width: var(--thumb-w);
    translate: var(--thumb-x);
    overflow: hidden;
    pointer-events: none;
    background: var(--glass-chip);
    box-shadow: 0 0 0 0.5px color-mix(in oklch, var(--ink) 14%, transparent);
    transition:
      translate 360ms var(--spring),
      width 360ms var(--spring),
      scale 420ms var(--spring-soft),
      background-color 320ms cubic-bezier(0.3, 0, 0.2, 1),
      box-shadow 320ms cubic-bezier(0.3, 0, 0.2, 1);
  }
  /* The copy sits where the real tabs are, whatever the lens's own offset: it moves against the lens in step. */
  :global(html.glass) .toolbar :global(.lens-in) {
    position: absolute;
    top: -2px;
    left: 0;
    display: inline-flex;
    width: max-content;
    gap: 1px;
    padding: 2px;
    translate: calc(-1 * var(--thumb-x));
    transition: translate 360ms var(--spring);
  }
  :global(html.glass) .toolbar :global(.lens button) {
    color: var(--ink);
  }
  :global(html.glass) .toolbar :global(.segmented.thumb:active > .lens),
  :global(html.glass) .toolbar :global(.segmented.thumb.moving > .lens) {
    scale: 1.2;
    background: var(--lens-clear);
    box-shadow:
      inset 1.5px 0 1.5px -1px var(--lens-cool),
      inset -1.5px 0 1.5px -1px var(--lens-warm),
      inset 0 0 0 1px var(--lens-hi),
      inset 0 1.5px 1px -0.5px var(--lens-hi),
      inset 0 -2px 2px -1px var(--lens-shade),
      0 0 0 0.5px var(--lens-edge),
      0 4px 12px -2px var(--lens-shade);
    transition-duration: 360ms, 360ms, 140ms, 140ms, 140ms;
    transition-timing-function: var(--spring), var(--spring), var(--ease-out), ease-out, ease-out;
  }
  @media (prefers-reduced-motion: reduce) {
    :global(html.glass) .toolbar :global(.lens),
    :global(html.glass) .toolbar :global(.lens-in) {
      transition: none !important;
    }
  }
  /* On glass the bar is clear and its controls take the translucent fills. */
  :global(html.glass) .toolbar {
    background: transparent;
    --surface: var(--glass-chip);
    --surface-2: var(--glass-tint);
    --surface-3: var(--glass-tint-2);
  }
  /* Mac app with the sidebar hidden: the traffic lights now sit over the toolbar. The app
     measures where they end (--lights), and they're gone in full screen. */
  :global(html.mac) .toolbar.bare {
    padding-left: calc(var(--lights, 78px) + 10px);
  }
  :global(html.mobile) .toolbar {
    box-sizing: content-box;
    padding-top: env(safe-area-inset-top);
    padding-left: calc(10px + env(safe-area-inset-left));
    padding-right: calc(14px + env(safe-area-inset-right));
    gap: 6px;
  }
  :global(html.mobile) .toolbar :global(.tb-icon) {
    width: 44px;
    height: 44px;
    margin-left: -8px;
    color: var(--ink);
  }
  :global(html.mobile) h1 {
    font-size: var(--t-md);
  }
  :global(html.mobile) .title p {
    display: none;
  }
  /* Touch has no hover: the button tints only while pressed. */
  :global(html.mobile) .toolbar :global(.tb-icon:hover) {
    background: transparent;
  }
  :global(html.mobile) .toolbar :global(.tb-icon:active) {
    background: var(--surface-2);
  }
  /* A page with its own view switcher gives it the room; the chevron already says where we are. */
  :global(html.mobile) .toolbar:has(:global(.center > *)) .title {
    display: none;
  }
  /* Full screen: the title bar slides down over the window's top edge when the pointer
     reaches it, and the toolbar rides down with it, as a native one does. The app reports
     where the toolbar should end up (--reveal) as the title bar starts to move, and the
     toolbar eases there on AppKit's timing. */
  :global(html.fullscreen) .toolbar {
    position: relative;
    z-index: var(--z-sticky);
    transform: translateY(var(--reveal, 0px));
    transition:
      transform 260ms cubic-bezier(0.25, 0.1, 0.25, 1),
      box-shadow var(--dur-fast) var(--ease-out);
  }
  :global(html.revealed) .toolbar {
    box-shadow: var(--shadow-pop);
  }
  @media (prefers-reduced-motion: reduce) {
    :global(html.fullscreen) .toolbar {
      transition: none;
    }
  }
  .title {
    min-width: 0;
    flex: 0 1 auto;
  }
  h1 {
    font-size: 1.125rem;
    font-weight: 660;
    letter-spacing: -0.01em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .title p {
    font-variant-numeric: tabular-nums;
    font-size: var(--t-xs);
    color: var(--ink-3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    line-height: 1.3;
  }
  .center {
    flex: 1 1 auto;
    display: flex;
    justify-content: center;
    min-width: 0;
  }
  .actions {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: 6px;
    flex: none;
  }
  .center + .actions {
    margin-left: 0;
  }
  .toolbar :global(.tb-icon) {
    display: grid;
    place-items: center;
    flex: none;
    width: 30px;
    height: 28px;
    border: 0;
    border-radius: var(--r-md);
    background: transparent;
    color: var(--ink-2);
  }
  .toolbar :global(.tb-icon:hover) {
    background: var(--surface-2);
    color: var(--ink);
  }
  .toolbar :global(.tb-icon[aria-pressed='true']) {
    color: var(--ink);
  }
  .toolbar :global(.tb-icon:disabled) {
    opacity: 0.4;
    background: transparent;
  }
  .toolbar :global(.btn) {
    height: 28px;
    padding: 0 12px;
    font-size: var(--t-xs);
  }
  /* Tight windows: the subtitle goes first; pages swap wide controls for compact ones. */
  @container toolbar (max-width: 1000px) {
    .title p {
      display: none;
    }
  }
  @container toolbar (max-width: 560px) {
    .title {
      display: none;
    }
    /* The phone's navigation bar keeps its title; the page's own controls make room. */
    :global(html.mobile) .title {
      display: block;
    }
  }
</style>
