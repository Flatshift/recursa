// One controller for the background monitors: the resolver monitor (`/api/monitor`), the time monitor
// (`/api/ntp/monitor`) and the border monitor (`/api/network/border`). It loads the record for a window, saves the config, polls `/last` so the record refreshes
// once a cycle has been recorded, and clears the history. The words of each notice stay with the page that shows it.

import { untrack } from 'svelte';
import { api, confirmAction } from './api';
import { app } from './store.svelte';
import type { BorderMonitorConfig, BorderResp, MonitorConfig, MonitorResp, NtpMonitorConfig, NtpMonitorResp } from './types';

/** How often the resolver monitor may check, in minutes. */
export const RESOLVER_INTERVAL_MIN = [1, 5, 10, 15, 30, 60];
/** How often the time monitor may check, in minutes. */
export const NTP_INTERVAL_MIN = [15, 30, 60, 120, 360];
/** How often the border monitor may probe, in minutes. Up to 30: a verdict wants at least two probes in an hour. */
export const BORDER_INTERVAL_MIN = [5, 10, 15, 30];
/** How long either monitor may keep its history, in days. */
export const RETENTION_DAYS = [7, 30, 90, 365];
/** The width the Border and Time charts are drawn at, before they scale to fit. */
export const W = 240;

/** A line over the window, broken wherever there is no value, scaled to fit. */
export function line<P extends { ts: number }>(pts: P[], pick: (p: P) => number | null, since: number, until: number, lo: number, hi: number, h: number) {
  const span = Math.max(1, until - since);
  const y = (v: number) => (hi === lo ? h / 2 : h - 2 - ((v - lo) / (hi - lo)) * (h - 4));
  let d = '';
  let pen = false;
  for (const p of pts) {
    const v = pick(p);
    if (v == null) {
      pen = false;
      continue;
    }
    d += `${pen ? 'L' : 'M'}${(((p.ts - since) / span) * W).toFixed(1)} ${y(v).toFixed(1)}`;
    pen = true;
  }
  return d;
}

interface MonitorOptions<C> {
  /** `/api/monitor`, `/api/ntp/monitor` or `/api/network/border`; `/last` and `/history` hang off it. */
  endpoint: string;
  /** The window to load, as a query string (`hours=72`). The record loads when it changes and is polled while it is
   *  set; without it the controller only saves. */
  query?: () => string;
  /** The notice after a save; none when omitted. */
  saved?: (cfg: C) => string;
  /** Where a failure's message goes; a toast when omitted. */
  onerror?: (message: string) => void;
  /** Runs after a save with the saved config. */
  onsaved?: (cfg: C) => void;
  /** The question before the history is deleted; `clearHistory` does nothing without one. */
  clearPrompt?: string;
}

export function monitor<C, R extends { config: C; last: number | null }>(o: MonitorOptions<C>) {
  let data = $state<R | null>(null);
  let cfg = $state<C | null>(null);
  let saving = $state(false);
  let seq = 0;
  let adopt = false;
  const fail = (e: unknown) => (o.onerror ?? ((m: string) => app.notify(m, 'error')))((e as Error).message);

  async function load() {
    if (!o.query) return;
    const n = ++seq;
    try {
      const r = await api.get<R>(`${o.endpoint}?${o.query()}`);
      if (n !== seq) return; // a newer request superseded this one
      data = r;
      if (!cfg || adopt) cfg = $state.snapshot(r.config) as C;
      adopt = false;
    } catch (e) {
      fail(e);
    }
  }
  /** Take the server's config as the new baseline. The one shown stays until it arrives, so the controls don't blink. */
  function reset() {
    adopt = true;
    load();
  }

  if (o.query) {
    $effect(() => {
      o.query!();
      untrack(load);
    });
    // Refetch the record only when a cycle has been recorded since.
    $effect(() => {
      const t = setInterval(async () => {
        if (document.hidden) return;
        try {
          const { last } = await api.get<{ last: number | null }>(`${o.endpoint}/last`);
          if (last !== data?.last) load();
        } catch {
          /* the next tick tries again */
        }
      }, 60_000);
      return () => clearInterval(t);
    });
  }

  async function save(next: C) {
    saving = true;
    try {
      const saved = await api.put<C>(o.endpoint, next);
      cfg = saved;
      o.onsaved?.(saved);
      if (o.saved) app.notify(o.saved(saved));
      load();
    } catch (e) {
      fail(e);
    } finally {
      saving = false;
    }
  }

  async function clearHistory() {
    if (!o.clearPrompt || !(await confirmAction(o.clearPrompt, 'Delete History'))) return;
    try {
      await api.del(`${o.endpoint}/history`);
    } catch (e) {
      fail(e);
    }
    load();
  }

  return {
    /** The window's record, with the server's config and when the last cycle ran. */
    get data() {
      return data;
    },
    /** The config as edited here; null until it has loaded. */
    get cfg() {
      return cfg;
    },
    get saving() {
      return saving;
    },
    load,
    reset,
    save,
    clearHistory,
  };
}

/** The resolver monitor. Its config also rides in the bootstrap, which the sidebar's footer reads, so a save updates
 *  that copy too. */
export function resolverMonitor(o: Omit<MonitorOptions<MonitorConfig>, 'endpoint' | 'onsaved'>) {
  return monitor<MonitorConfig, MonitorResp>({
    ...o,
    endpoint: '/api/monitor',
    onsaved: (c) => {
      if (app.boot) app.boot = { ...app.boot, monitor: c };
    },
  });
}

/** The time monitor, whose config rides in the bootstrap the same way. */
export function ntpMonitor(o: Omit<MonitorOptions<NtpMonitorConfig>, 'endpoint' | 'onsaved'>) {
  return monitor<NtpMonitorConfig, NtpMonitorResp>({
    ...o,
    endpoint: '/api/ntp/monitor',
    onsaved: (c) => {
      if (app.boot) app.boot = { ...app.boot, ntp_monitor: c };
    },
  });
}

/** The border monitor, whose config rides in the bootstrap the same way. */
export function borderMonitor(o: Omit<MonitorOptions<BorderMonitorConfig>, 'endpoint' | 'onsaved'>) {
  return monitor<BorderMonitorConfig, BorderResp>({
    ...o,
    endpoint: '/api/network/border',
    onsaved: (c) => {
      if (app.boot) app.boot = { ...app.boot, border_monitor: c };
    },
  });
}
