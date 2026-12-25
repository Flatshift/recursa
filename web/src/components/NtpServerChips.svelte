<script lang="ts">
  import { app } from '../lib/store.svelte';
  import type { NtpEntry, NtpMonitorConfig } from '../lib/types';
  import { MAX_CUSTOM, MAX_SERVERS, idMap } from '../lib/ntp';

  /** The time servers the background monitor watches, a chip each, and a box for a host of your own; each change saves
   *  the config. Pools and NTS-only servers are not offered. */
  let {
    cfg,
    catalog,
    disabled = false,
    save,
  }: { cfg: NtpMonitorConfig; catalog: NtpEntry[]; disabled?: boolean; save: (next: NtpMonitorConfig) => void } = $props();

  let customText = $state('');

  const choices = $derived(catalog.filter((e) => e.kind !== 'pool' && !e.nts_only));
  const byId = $derived(idMap(catalog));
  // Nothing counts as typed until the catalogue has loaded, or every watched id would show as one.
  const typed = $derived(catalog.length ? cfg.servers.filter((s) => !byId.has(s)) : []);

  function toggle(id: string) {
    const on = cfg.servers.includes(id);
    if (!on && cfg.servers.length >= MAX_SERVERS) return app.notify(`At most ${MAX_SERVERS} servers are watched.`);
    save({ ...cfg, servers: on ? cfg.servers.filter((x) => x !== id) : [...cfg.servers, id] });
  }
  function addTyped() {
    const t = customText.trim();
    if (!t) return;
    if (typed.length >= MAX_CUSTOM) return app.notify(`At most ${MAX_CUSTOM} servers of your own.`);
    if (cfg.servers.length >= MAX_SERVERS) return app.notify(`At most ${MAX_SERVERS} servers are watched.`);
    if (!cfg.servers.includes(t)) save({ ...cfg, servers: [...cfg.servers, t] });
    customText = '';
  }
</script>

<div class="chips">
  {#each choices as e (e.id)}
    {const on = $derived(cfg.servers.includes(e.id))}
    <button type="button" class={['chip', { on }]} aria-pressed={on} {disabled} onclick={() => toggle(e.id)}>{e.name}</button>
  {/each}
  {#each typed as t (t)}
    <button type="button" class="chip on" aria-pressed="true" {disabled} title="A server you typed. Click to stop watching it." onclick={() => toggle(t)}>{t} ×</button>
  {/each}
</div>
<form class="custom" onsubmit={(ev) => (ev.preventDefault(), addTyped())}>
  <input bind:value={customText} placeholder="Your own server: host or host:port" aria-label="A time server of your own" spellcheck="false" autocapitalize="off" autocomplete="off" />
  <button class="btn sm" type="submit" disabled={disabled || !catalog.length || !customText.trim()}>Add</button>
</form>

<style>
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .chip {
    border: 1px solid var(--rule-2);
    background: var(--surface);
    border-radius: 14px;
    padding: 3px 10px;
    font-size: var(--t-xs);
    cursor: default;
    color: var(--ink-2);
  }
  .chip.on {
    background: var(--sel);
    border-color: var(--rule-2);
    color: var(--ink);
  }
  .custom {
    display: flex;
    gap: 8px;
    margin-top: 10px;
    max-width: 420px;
  }
  .custom input {
    flex: 1;
    min-width: 0;
    height: 28px;
    padding: 0 8px;
    border: 1px solid var(--rule-2);
    border-radius: var(--r-md);
    background: var(--surface);
    color: var(--ink);
    font: inherit;
    font-size: var(--t-sm);
  }
</style>
