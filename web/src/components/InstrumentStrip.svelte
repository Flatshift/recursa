<script lang="ts" module>
  const CONDITIONS = 'conditions';
  /** Open the measurement conditions from elsewhere: on a phone the strip only shows when something is wrong. */
  export function showConditions() {
    document.getElementById(CONDITIONS)?.showPopover();
  }
</script>

<script lang="ts">
  // The instrument describing itself: where it measures from and how precisely. The bar says only
  // what changes the reading of a result and grows louder when something is wrong; a click opens the
  // full conditions.
  import type { Env, LeakTest, LinkCause, LinkStats, LinkUnavailable } from '../lib/types';
  import { holder, netName, score, us } from '../lib/format';
  import { isMac } from '../lib/keys';
  import { api, mobile } from '../lib/api';
  import { app } from '../lib/store.svelte';
  import Icon from './Icon.svelte';

  let {
    env,
    now = null,
    link,
    frozen = false,
  }: { env: Env | null; now?: Env | null; link?: LinkStats | LinkUnavailable; frozen?: boolean } = $props();
  const v = $derived(env?.vantage ?? null);
  const cal = $derived(env?.calibration ?? null);
  const icpt = $derived(env?.interception ?? null);
  const iface = $derived(icpt?.link ?? null);
  const gw = $derived(link && !('state' in link) ? link : null);
  const unchecked = $derived(link && 'state' in link ? link : null);
  // Noisy when stalls pass 2% of the echoes or the p95 passes 20 ms. Mirrors LinkSummary::noisy in crates/engine/src/link.rs.
  const noisy = $derived(!!gw && (gw.stalls > 0.02 * gw.sent || gw.p95 > 20));
  const caught = $derived(icpt?.verdict === 'intercepted' || icpt?.verdict === 'partial');
  // What this machine can say about the stalls (crates/engine/src/link.rs classifies them).
  const machine = mobile ? 'iPhone' : isMac ? 'Mac' : 'computer';
  const causes: Record<LinkCause, string> = {
    busy: `Likely cause: this ${machine} was busy.`,
    traffic: `Likely cause: other traffic on this ${machine}.`,
    awdl: 'Likely cause: AirDrop or another Apple device feature using the Wi-Fi radio.',
    driver: 'Likely cause: the network driver reported errors or dropped packets.',
    unknown: `Nothing else on this ${machine} explains the stalls: the Wi-Fi link itself.`
  };
  const cause = $derived(gw?.host?.cause ? causes[gw.host.cause] : null);
  // The DNS leak test: the engine runs it in the background with the other checks and each run records it;
  // the conditions can run it again.
  let tested = $state<LeakTest | null>(null);
  let leakError = $state('');
  let leakBusy = $state(false);
  const testLeak = async () => {
    leakBusy = true;
    leakError = '';
    try {
      tested = await api.post<LeakTest>('/api/leak');
    } catch (e) {
      leakError = (e as Error).message;
    }
    leakBusy = false;
  };
  const leak = $derived((frozen ? null : tested) ?? env?.leak ?? null);
  const failed = $derived(!frozen && !!leakError);
  const leaking = $derived(!failed && leak?.verdict === 'mismatch');
  // Each resolver address the test names saw asking, once.
  const egress = $derived(leak ? [...new Map(leak.system.map((s) => [s.ip, s])).values()] : []);
  // Holders by name, the AS number where a holder is missing, the address where both are; each once.
  const named = (rows: { ip: string; asn: number | null; holder: string | null; brand?: string | null }[]) => [
    ...new Set(rows.map((r) => netName(r) || (r.asn ? `AS${r.asn}` : r.ip))),
  ].join(', ');
  // A full-tunnel VPN carries the route to 1.1.1.1, so the link is a tunnel interface: the vantage and
  // the latencies are the VPN's, not this network's.
  const vpn = $derived(!!iface && /^(utun|ipsec|ppp|tun|tap|wg)\d/.test(iface.interface));
  // Cellular interfaces are pdp_ip* on iOS; the engine only knows Wi-Fi from not-Wi-Fi.
  const kind = $derived(iface ? (iface.wifi ? 'Wi-Fi' : iface.interface.startsWith('pdp_ip') ? 'Cellular' : 'Wired') : '');
  const medium = $derived(vpn ? 'Link' : iface ? kind : 'Router');
  // A recorded run from another network than this one: comparing it with today's runs compares networks.
  const nv = $derived(now?.vantage ?? null);
  const elsewhere = $derived.by(() => {
    if (!frozen || !v || !nv) return false;
    const [a, b] = [v.network?.asn, nv.network?.asn];
    return a && b ? a !== b : (v.ipv4 ?? v.ipv6) !== (nv.ipv4 ?? nv.ipv6);
  });
  const stallPct = $derived(gw && gw.sent ? Math.max(1, Math.round((100 * gw.stalls) / gw.sent)) : 0);

  // Phone: the strip takes screen only when it has something to warn about; the conditions open from a run's menu.
  const loud = $derived(caught || noisy || vpn || elsewhere);
  const shown = $derived(!mobile || loud);
  $effect(() => {
    document.documentElement.classList.toggle('strip-on', shown);
  });

  let bar: HTMLButtonElement | undefined = $state();
  let pop: HTMLDivElement | undefined = $state();
  let open = $state(false);
  const id = CONDITIONS;

  // Above the label that opens it, flush with the bar's right edge, so it reads as that control's sheet.
  // Set before the popover shows, so it never paints at the corner first; its width is fixed by CSS.
  function placePop() {
    if (!pop) return;
    const w = Math.min(460, innerWidth - 16);
    if (!bar) {
      pop.style.left = `${(innerWidth - w) / 2}px`;
      pop.style.bottom = 'calc(8px + env(safe-area-inset-bottom))';
      return;
    }
    const b = bar.getBoundingClientRect();
    pop.style.left = `${Math.max(8, Math.min(b.right - 8 - w, innerWidth - w - 8))}px`;
    pop.style.bottom = `${innerHeight - b.top + 6}px`;
  }
</script>

{#if shown}
<footer class="strip chrome">
  <button
    bind:this={bar}
    class="bar mono"
    type="button"
    popovertarget={id}
    aria-expanded={open}
    aria-label="Measurement conditions{frozen ? ', recorded with this run' : ''}"
  >
    {#if frozen}<span class="mark">Recorded</span>{/if}
    {#if v}
      <span class="yields at"><span>{v.ipv4 ?? v.ipv6 ?? 'unknown'}</span></span>
      <span class="yields where">
        {#if v.network?.asn}<span class="dim net"><span>AS{v.network.asn}</span><span class="name">{netName(v.network)}</span></span>{:else if v.ipv4 ?? v.ipv6}<span class="dim net">network unknown</span>{/if}
      </span>
    {:else}
      <span class="yields at"><span class="dim">Finding vantage…</span></span>
    {/if}
    {#if cal && !env?.kernel_rx}
      <span class="yields minor"><span class="check"><span class="dim">Userspace timing · floor</span> {us(cal.floor_p50_us)}</span></span>
    {/if}
    <span class="yields checks">
      {#if elsewhere}<span class="check flag"><span class="wide">Not your current network</span><span class="tight">Other network</span></span>{/if}
      {#if vpn}<span class="check flag">VPN <span class="dim wide">{iface?.interface}</span></span>{/if}
      <span class={['check', { alert: caught, calm: !caught }]}>
        {#if !icpt}<span class="dim">Port 53 …</span>
        {:else if icpt.verdict === 'direct'}<span class="dim">Port 53</span> not intercepted
        {:else if icpt.verdict === 'intercepted'}<Icon name="warn" size={12} /> Port 53 intercepted
        {:else if icpt.verdict === 'partial'}<Icon name="warn" size={12} /> Port 53 partly intercepted
        {:else}<span class="dim">Port 53 unknown</span>{/if}
      </span>
      {#if leaking}
        <span class="check flag"><Icon name="warn" size={12} /> Possible leak</span>
      {:else if leak && !failed}
        <span class="check calm">
          {#if leak.verdict === 'match'}<span class="dim">Leaks</span> none{:else}<span class="dim">Leaks unknown</span>{/if}
        </span>
      {/if}
      {#if noisy}
        <span class="check alert"><Icon name="warn" size={12} /> {medium} stalls {stallPct}%</span>
      {/if}
    </span>
    <span class="open">
      <span class="full">Measurement conditions</span><span class="short">Conditions</span>
      <span class={['chev', { up: !open }]}><Icon name="chevron-down" size={12} /></span>
    </span>
  </button>
</footer>
{/if}

<div
  bind:this={pop}
  {id}
  class="pop"
  popover="auto"
  role="dialog"
  aria-label="Measurement conditions"
  onbeforetoggle={(e) => {
    open = (e as ToggleEvent).newState === 'open';
    if (open) placePop();
  }}
>
  <header>
    <b>Measurement conditions</b>
    <span class="dim">{frozen ? 'Recorded with this run' : 'This network, now'}</span>
  </header>
  <dl>
    <dt>Vantage</dt>
    <dd>
      {#if v}
        <span class="mono">{v.ipv4 ?? v.ipv6 ?? 'unknown'}</span>
        {#if v.network?.asn}<span class="mono">AS{v.network.asn}</span> {netName(v.network)}{#if v.network.brand && holder(v.network.holder) && holder(v.network.holder) !== v.network.brand}{' '}({holder(v.network.holder)}){/if}{:else if v.ipv4 ?? v.ipv6}<span class="dim">network unknown</span>{/if}
        {#if elsewhere && nv}
          <small class="note">
            Now on {nv.network?.asn ? `AS${nv.network.asn} ${netName(nv.network)}` : (nv.ipv4 ?? nv.ipv6)}: comparing
            this run with today's compares two networks.
          </small>
        {/if}
        <small>Your public address as Cloudflare sees it (OpenDNS if Cloudflare is unreachable). Network from Team Cymru.</small>
      {:else}Finding your public address…{/if}
    </dd>

    <dt>IPv6</dt>
    <dd>{v ? (v.v6 === 'dead' ? 'Has an address, but nothing answers over IPv6' : v.ipv6_reachable ? 'Reaches resolvers directly' : v.ipv6_reachable == null ? 'Not known: the address lookup failed' : 'Not reachable from this network') : '…'}</dd>

    <dt>System</dt>
    <dd>
      <span class="mono">{env?.system?.length ? env.system.join(', ') : 'none found'}</span>
      <small>The resolvers this computer is set to use.</small>
    </dd>

    {#if !frozen || leak}
      <dt>Leaks</dt>
      <dd class={['act', { warn: leaking }]}>
        <span class={{ dim: !leak && !failed }}>
          {#if leaking}<Icon name="warn" size={13} />{/if}
          {failed
            ? "Couldn't run"
            : leak?.verdict === 'match'
              ? 'No leak found'
              : leaking
                ? 'Possible leak'
                : leak
                  ? "Couldn't tell"
                  : 'Not tested yet'}
        </span>
        {#if !frozen}
          <button type="button" class="btn sm" onclick={testLeak} disabled={leakBusy}>
            {leakBusy ? 'Testing…' : leak || failed ? 'Test again' : 'Run test'}
          </button>
        {/if}
        {#if failed}<small>{leakError}</small>
        {:else if leak?.verdict === 'match'}
          <small>The test names reached authoritative servers through {named(leak.system)}, as the system resolvers would send them. A split setup that sends some names elsewhere wouldn't show here.</small>
        {:else if leak?.verdict === 'mismatch'}
          <small>
            Lookups also leave through {named(leak.system.filter((s) => s.expected === false))}, which the system resolvers didn't show. A VPN or profile resolver, an IPv6 resolver or a second upstream can cause this.
          </small>
        {:else if leak}
          <small>
            {!leak.system.length
              ? "The test names didn't answer through this computer's resolver; a blocklist may cover them."
              : !leak.configured.length
                ? "The system resolvers didn't answer the test names directly."
                : "The network of an address couldn't be looked up."}
          </small>
        {:else}<small>Compares where lookups really leave with where the system resolvers send them. Browsers with their own secure DNS aren't covered.</small>{/if}
        {#if !failed && egress.length}
          <ul class="seen">
            {#each egress as s (s.ip)}
              <li class={{ off: s.expected === false }}>
                <span class="mono">{s.ip}</span>
                <span>{[s.asn ? `AS${s.asn}` : '', netName(s)].filter(Boolean).join(' ') || 'network unknown'}</span>
                {#if s.expected === false}<span>not shown by the system resolvers</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
        <small>
          {#if leak && !failed}Tested through the system resolver{frozen ? ' before this run' : ''}.{/if}
          <a href="/method#leak" onclick={(e) => (e.preventDefault(), pop?.hidePopover(), app.navigate('/method#leak'))}>How the test works</a>
        </small>
      </dd>
    {/if}

    <dt>Port 53</dt>
    <dd class={{ warn: caught }}>
      {#if caught}<Icon name="warn" size={13} />{/if}
      {#if !icpt}Checking…
      {:else if icpt.verdict === 'direct'}No interception seen
      {:else if icpt.verdict === 'intercepted'}Intercepted
      {:else if icpt.verdict === 'partial'}Partly intercepted
      {:else}Unknown{/if}
      {#if caught && icpt?.fingerprint}<span class="dim"> by {icpt.fingerprint.name}</span>{/if}
      <small>
        {caught
          ? 'A device on this network answers plain DNS meant for other resolvers. UDP rows are measured but not ranked.'
          : 'Test queries to three public resolvers reached them directly. A device that answers only some names or addresses could still go unseen.'}
      </small>
    </dd>

    <dt>Link</dt>
    <dd class={{ warn: noisy }}>
      {#if noisy}<Icon name="warn" size={13} />{/if}
      {#if iface}{vpn ? 'VPN' : kind} <span class="mono dim">{iface.interface}</span>{/if}
      {#if vpn}<small class="note">Traffic leaves through a VPN tunnel: the vantage and the latencies are the VPN's, not this network's.</small>{/if}
      {#if gw}
        {iface ? ' · ' : ''}router <span class="mono">{score(gw.p50)} ms</span>, p95 <span class="mono">{score(gw.p95)} ms</span>
        <small>
          Pinged {gw.gateway} every 100 ms during the run: {gw.stalls} of {gw.sent} stalled.{noisy
            ? ' Stalls on this link inflate the speed scores.'
            : ''}{cause ? ' ' + cause : ''}
        </small>
      {:else if unchecked}
        <small>Not checked: {unchecked.reason}</small>
      {:else}
        <small>The router is timed during each run.</small>
      {/if}
    </dd>

    <dt>Timing</dt>
    <dd>
      {env?.kernel_rx ? 'Kernel receive stamps' : 'Userspace stamps'}
      {#if cal}
        · floor <span class="mono">{us(cal.floor_p50_us)}</span>
        <small>
          The loopback round trip through the same code: the most the tool itself can add.{env?.kernel_rx &&
          cal.stamped > 0
            ? ` Kernel stamps remove the ${us(cal.wake_p50_us)} wake-up delay.`
            : ''}
        </small>
      {/if}
    </dd>
  </dl>
</div>

<style>
  /* The window's status bar: the instrument describing itself. */
  .strip {
    height: var(--status-h);
    box-sizing: content-box;
    padding-bottom: env(safe-area-inset-bottom);
    border-top: 1px solid var(--rule);
    background: var(--side);
    container-type: inline-size;
  }
  :global(html.glass) .strip {
    background: transparent;
  }
  /* The bar only: the popover it opens has its own ground. */
  :global(html.glass) .bar {
    --ink-2: var(--ink);
    --ink-3: var(--ink);
  }
  :global(html.glass) .bar:hover,
  :global(html.glass) .bar[aria-expanded='true'] {
    background: var(--glass-tint);
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 16px;
    width: 100%;
    height: 100%;
    padding: 0 16px;
    border: 0;
    border-radius: 0;
    background: transparent;
    font-size: var(--t-xs);
    color: var(--ink-2);
    text-align: left;
    overflow: hidden;
    transition: background-color var(--dur-fast) var(--ease-out);
  }
  /* Inside the bar: it runs along the window's edge, where an outer ring would be cut off. */
  .bar:focus-visible {
    outline-offset: -2px;
  }
  .bar:hover,
  .bar[aria-expanded='true'] {
    background: var(--surface-2);
  }
  .mark {
    flex-shrink: 0;
    color: var(--ink);
    font-weight: 600;
  }
  /* The address is never cut: a cut address reads as a different one. The rest makes room for it, whole items at a time:
     what doesn't fit wraps to a second line, out of sight. First the timing floor goes, then the network, whose name
     shortens before its number goes (the popover has it whole), and then the checks, the ones without a warning first.
     The shrink factors are far apart so that one gives way completely before the next loses a pixel. */
  .yields {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    min-width: 0;
    height: 2em;
    overflow: hidden;
    white-space: nowrap;
  }
  /* The first line is as tall as the bar's text, so the second starts below it. */
  .yields::before {
    content: '';
    height: 100%;
  }
  .at {
    flex-shrink: 0;
  }
  .where {
    flex-shrink: 1000000;
    margin-left: -8px;
  }
  /* At its narrowest the name is a letter and the ellipsis. */
  .net {
    display: grid;
    grid-template-columns: auto minmax(2ch, 1fr);
    gap: 0.5em;
    flex: 1 1 0;
    max-width: max-content;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .minor {
    flex-shrink: 1000000000000;
    justify-content: flex-end;
    margin-left: auto;
  }
  /* Trust: pushed to the right edge. */
  .checks {
    justify-content: flex-end;
    column-gap: 14px;
    margin-left: auto;
    padding: 0 2px;
  }
  .checks::before {
    margin-right: -14px;
  }
  .minor + .checks {
    margin-left: 0;
  }
  .checks > .flag {
    order: 1;
  }
  .checks > .calm {
    order: 2;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  /* The control's own name: set in the interface face and split from the readings by a hairline. */
  .open {
    display: inline-flex;
    align-items: center;
    align-self: stretch;
    gap: 6px;
    flex-shrink: 0;
    padding-left: 14px;
    border-left: 1px solid var(--rule);
    font-variation-settings: 'MONO' 0, 'CASL' 0;
    font-weight: 500;
    color: var(--ink);
  }
  .short {
    display: none;
  }
  .chev {
    display: inline-grid;
    flex-shrink: 0;
    color: var(--ink-2);
    transition: transform var(--dur-fast) var(--ease-out);
  }
  .chev.up {
    transform: rotate(180deg);
  }
  .dim {
    color: var(--ink-3);
  }
  /* Something that changes how to read the results: the only loud thing in the bar. */
  .alert {
    padding: 1px 6px;
    margin: 0 -2px;
    border-radius: var(--r-sm);
    background: var(--warn-soft);
    color: var(--ink);
    font-weight: 600;
  }
  /* Context that changes what the numbers describe, without anything being wrong. */
  .flag {
    padding: 0 5px;
    margin: 0 -2px;
    border: 1px solid var(--rule);
    border-radius: var(--r-sm);
    color: var(--ink);
    font-weight: 600;
  }
  /* Narrow windows shorten the wording so that the alerts and flags stay. */
  @container (width < 900px) {
    .full {
      display: none;
    }
    .short {
      display: inline;
    }
  }
  .tight {
    display: none;
  }
  @container (width < 760px) {
    .mark,
    .wide {
      display: none;
    }
    .tight {
      display: inline;
    }
  }
  /* On a phone the bar is there because something is wrong, so the address gives way to the warning. */
  @container (width < 680px) {
    .net,
    .minor,
    .calm {
      display: none;
    }
    .minor + .checks {
      margin-left: auto;
    }
    .at {
      flex-shrink: 1000000;
    }
  }

  .pop {
    position: fixed;
    inset: auto;
    margin: 0;
    width: min(460px, calc(100vw - 16px));
    max-height: calc(100vh - var(--status-h) - 20px);
    overflow-y: auto;
    padding: 14px 16px 10px;
    border: 0;
    border-radius: var(--r-lg);
    background: var(--surface);
    color: var(--ink-2);
    box-shadow: var(--shadow-pop);
    font-size: var(--t-xs);
    line-height: 1.45;
  }
  .pop header {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 12px;
    padding-bottom: 10px;
    border-bottom: 1px solid var(--rule);
  }
  .pop header b {
    color: var(--ink);
    font-size: var(--t-base);
  }
  .pop dl {
    display: grid;
    grid-template-columns: 64px 1fr;
    column-gap: 12px;
    margin: 0;
  }
  .pop dt,
  .pop dd {
    padding: 9px 0;
  }
  .pop dt + dd ~ dt,
  .pop dt + dd ~ dt + dd {
    border-top: 1px solid var(--rule);
  }
  /* The reading is the line to scan: a size up from its label and from the explanation under it. */
  .pop dt {
    color: var(--ink-3);
    line-height: calc(1.45 * var(--t-sm));
  }
  .pop dd {
    margin: 0;
    font-size: var(--t-sm);
    color: var(--ink);
  }
  .pop dd.warn {
    font-weight: 600;
  }
  .pop dd :global(svg) {
    vertical-align: -2px;
  }
  /* A row with something to run: the reading on the left, its button on the right. */
  .pop dd.act {
    display: grid;
    grid-template-columns: 1fr auto;
    column-gap: 12px;
    align-items: start;
  }
  .pop dd.act .btn {
    grid-column: 2;
    grid-row: 1;
    margin: -4px 0;
  }
  .pop dd.act small,
  .pop .seen {
    grid-column: 1 / -1;
  }
  /* The addresses the test names saw asking. */
  .pop .seen {
    margin: 6px 0 2px;
    padding: 0;
    list-style: none;
    font-size: var(--t-xs);
    font-weight: 400;
    color: var(--ink-2);
  }
  .pop .seen li {
    display: flex;
    flex-wrap: wrap;
    gap: 0 10px;
    padding: 2px 0;
  }
  .pop .seen li.off {
    font-weight: 600;
    color: var(--ink);
  }
  .pop small {
    display: block;
    margin-top: 3px;
    font-size: var(--t-xs);
    font-weight: 400;
    color: var(--ink-3);
  }
  .pop small.note {
    color: var(--ink-2);
  }
  @media (prefers-reduced-motion: reduce) {
    .bar,
    .chev {
      transition: none;
    }
  }
</style>
