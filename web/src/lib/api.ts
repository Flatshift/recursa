// The UI's only transport layer. In the browser (the `recursa` CLI) calls go to the local
// HTTP server with a session token traded for a launch code; in the desktop app they go over Tauri IPC to the same
// engine routes. Nothing else in the UI knows which is in use.

import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { confirmation } from './confirm.svelte';
import { shortcut } from './keys';
import type { Caps } from './types';

/** Running inside the desktop app rather than a browser tab. */
export const desktop = '__TAURI_INTERNALS__' in window;

/** The iOS app: a phone layout and touch. The shell sets the flag before the page runs. What a build can
 *  do is `caps` (crates/engine/src/caps.rs), not this. */
export const mobile = desktop && '__RECURSA_MOBILE__' in window;

/** The Mac or Windows app, where Settings has a window of its own. */
export const shell = desktop && !mobile;

/** The macOS app, whose window has traffic lights over its top-left corner. */
export const mac = shell && /Mac/.test(navigator.userAgent);

/** A menu shortcut's label for a tooltip, as " (Ctrl+1)", where something carries the menu's shortcuts: the Mac app's
 *  menu bar, or the page itself in the Windows app (App.svelte). A browser tab gets none, so no label: Ctrl+1 and
 *  Ctrl+Shift+I there are the browser's own. Not for the keys a page takes itself (the views, ⌘↵). */
export function menuHint(spec: string): string {
  return shell ? ` (${shortcut(spec)})` : '';
}

// A launch link's fragment, which never reaches the server, carries a one-time code (`#code=`) that the server trades
// for a session token. The token is kept in this origin's storage, which is this port's alone, so that other tabs of
// the same launch work; the next launch replaces it.
const tokenKey = 'recursa-token';
let token = '';
/** Why the launch link's code was refused (already used, or not valid), shown instead of a bare 401. */
let sessionError = '';

const ready: Promise<void> = desktop
  ? Promise.resolve()
  : (async () => {
      const h = new URLSearchParams(location.hash.slice(1));
      const code = h.get('code');
      if (code) {
        history.replaceState(history.state, '', location.pathname + location.search);
        try {
          const res = await fetch('/api/session', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ code }),
          });
          const data = (await res.json().catch(() => null)) as { token?: string; error?: string } | null;
          if (res.ok && data?.token) token = data.token;
          else sessionError = data?.error ?? '';
        } catch {
          // The first API call reports a server that isn't there.
        }
      }
      try {
        if (token) localStorage.setItem(tokenKey, token);
        else token = localStorage.getItem(tokenKey) ?? '';
      } catch {
        // Storage blocked: this tab still works with the token it was given.
      }
    })();

class ApiError extends Error {
  constructor(
    message: string,
    public status: number,
  ) {
    super(message);
  }
}

/** A failed HTTP reply as an error: why the launch code was refused for a 401, else the server's own words. */
function httpError(res: Response, data: unknown, what: string): ApiError {
  const msg = (res.status === 401 && sessionError) || (data as { error?: string } | null)?.error || `${what} failed (${res.status}).`;
  return new ApiError(msg, res.status);
}

/** An IPC rejection carries the engine's `{ status, error }`; anything else is a bridge failure. */
function ipcError(e: unknown): ApiError {
  const x = e as { status?: number; error?: string } | null;
  return x && typeof x.error === 'string' ? new ApiError(x.error, x.status ?? 0) : new ApiError(String(e), 0);
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  if (desktop) {
    try {
      return await invoke<T>('api', { method, path, body: body ?? null });
    } catch (e) {
      throw ipcError(e);
    }
  }
  await ready;
  let res: Response;
  try {
    res = await fetch(path, {
      method,
      headers: {
        'x-recursa-token': token,
        ...(body !== undefined ? { 'content-type': 'application/json' } : {}),
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new ApiError('Recursa isn’t responding. Is the app still running?', 0);
  }
  const text = await res.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = null;
  }
  if (!res.ok) throw httpError(res, data, 'Request');
  return data as T;
}

export const api = {
  get: <T>(p: string) => call<T>('GET', p),
  post: <T>(p: string, b?: unknown) => call<T>('POST', p, b ?? {}),
  put: <T>(p: string, b: unknown) => call<T>('PUT', p, b),
  del: <T>(p: string) => call<T>('DELETE', p),
};

export interface RunStream {
  close(): void;
}

/**
 * Follow a live run: a `snapshot` event first, then every change (events carry `seq`).
 * `onEnd` fires if the stream ends on its own because the run left memory, so the caller
 * can fall back to a plain fetch.
 */
export function streamRun(runId: string, onEvent: (ev: any) => void, onEnd: () => void): RunStream {
  if (desktop) {
    let closed = false;
    let sub: number | null = null;
    const ch = new Channel<any>((ev) => {
      if (closed) return;
      if (ev?.type === 'end') onEnd();
      else onEvent(ev);
    });
    invoke<number>('subscribe', { runId, onEvent: ch }).then(
      (id) => (closed ? invoke('unsubscribe', { id }) : (sub = id)),
      () => closed || onEnd(),
    );
    return {
      close() {
        closed = true;
        if (sub !== null) invoke('unsubscribe', { id: sub }).catch(() => {});
      },
    };
  }
  // The token may still be on its way from the launch code's trade, so the stream waits for it like any call.
  let es: EventSource | null = null;
  let closed = false;
  void ready.then(() => {
    if (closed) return;
    const src = new EventSource(`/api/runs/${encodeURIComponent(runId)}/events?token=${encodeURIComponent(token)}`);
    src.onmessage = (m) => {
      let ev: any;
      try {
        ev = JSON.parse(m.data);
      } catch {
        return;
      }
      onEvent(ev);
    };
    // The server closes the stream when the run is evicted.
    src.onerror = () => src.readyState === EventSource.CLOSED && onEnd();
    es = src;
  });
  return {
    close() {
      closed = true;
      es?.close();
    },
  };
}

/** Save a run as CSV or JSON: a native save panel in the app, a download in the browser.
 *  Resolves to the saved file's name, or null when cancelled or handed to the browser. */
export async function saveExport(runId: string, format: 'csv' | 'json'): Promise<string | null> {
  if (desktop) {
    try {
      return await invoke<string | null>('export_run', { id: runId, format });
    } catch (e) {
      throw ipcError(e);
    }
  }
  // Fetched with the token in a header, then saved from memory, so the token stays out of the download list.
  await ready;
  let res: Response;
  try {
    res = await fetch(`/api/runs/${encodeURIComponent(runId)}/export?format=${format}`, { headers: { 'x-recursa-token': token } });
  } catch {
    throw new ApiError('Recursa isn’t responding. Is the app still running?', 0);
  }
  if (!res.ok) throw httpError(res, await res.json().catch(() => null), 'Export');
  const name = /filename="([^"]+)"/.exec(res.headers.get('content-disposition') ?? '')?.[1] ?? `recursa-${runId}.${format}`;
  const url = URL.createObjectURL(await res.blob());
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.append(a);
  a.click();
  a.remove();
  // Not at once: some browsers are still reading the blob when click() returns.
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  return null;
}

/** Ask before a destructive action, or a `primary` one that needs a yes. `ok` labels the confirming button where the
 *  platform allows. The Windows app draws its own dialog: the system's ignores the theme. */
export async function confirmAction(message: string, ok: string, tone: 'danger' | 'primary' = 'danger'): Promise<boolean> {
  if (shell && !mac) return confirmation.ask(message, ok, tone);
  if (desktop) return invoke<boolean>('confirm', { message, ok }).catch(() => false);
  return window.confirm(message);
}

/** Desktop only: app menu commands (`go:/path`, `export:csv`, …) and monitoring toggled from the menu bar. */
export function onDesktop(event: 'recursa:menu' | 'recursa:monitor' | 'recursa:network', f: (payload: string) => void) {
  if (desktop) listen<string>(event, (e) => f(e.payload));
}

/** Desktop only: a menu command the app carries out itself (`settings`, `fullscreen`), for the shortcuts of a window with no menu bar. */
export function nativeCommand(id: string) {
  if (desktop) invoke('menu_command', { id }).catch(() => {});
}

/** Desktop only: a system notification (the browser tab has its own title instead). */
export function notifyDone(title: string, body: string) {
  if (desktop) invoke('notify', { title, body }).catch(() => {});
}

/** Windows app only: give the page the keyboard back once a file chooser closes, which leaves it on the window's frame. */
export function focusPage() {
  if (shell && !mac) invoke('focus_page').catch(() => {});
}

/** Desktop only: the window's own appearance follows the theme, so native glass matches the page. */
export function windowTheme(theme: 'system' | 'light' | 'dark') {
  if (desktop) invoke('set_theme', { theme: theme === 'system' ? null : theme }).catch(() => {});
}

let caps: Caps | null = null;
/** The bootstrap's `caps`, for the calls below that only some builds have. */
export function setCaps(c: Caps) {
  caps = c;
}

/** Open the Settings window, on `section` (a Settings pane id) when given. On the phone Settings is
 *  a page, so the caller navigates instead. */
export function openSettings(section?: string) {
  if (caps?.settings_window) invoke('open_settings', { section: section ?? null }).catch(() => {});
}

/** The menu-bar panel's calls into the app; none does anything in the browser. */
export const panel = {
  /** Open the main window, on `route` (a path like `/time`) when given. */
  openMain: (route?: string) => desktop && invoke('open_main', { route: route ?? null }).catch(() => {}),
  hide: () => desktop && invoke('hide_panel').catch(() => {}),
  quit: () => desktop && invoke('quit').catch(() => {}),
  /** Ask for a window height, in CSS px, that fits the content. */
  fit: (height: number) => desktop && invoke('fit_panel', { height }).catch(() => {}),
};

export interface MenuItem {
  id: string;
  label: string;
  enabled?: boolean;
}
/** A separator between groups of items. */
export const SEPARATOR: MenuItem = { id: '-', label: '' };

let pendingMenu: ((id: string) => void) | null = null;
let menuSeq = 0;
if (desktop) {
  listen<string>('recursa:context', (e) => {
    const [seq, ...rest] = e.payload.split(':');
    if (Number(seq) === menuSeq && pendingMenu) pendingMenu(rest.join(':'));
    pendingMenu = null;
  });
}

/** Pop up a native menu at the pointer where the build has them. `pick` runs only if an item is chosen.
 *  Returns false elsewhere, where the caller falls back to its own menu. */
export function nativeMenu(items: MenuItem[], pick: (id: string) => void): boolean {
  if (!caps?.native_menus) return false;
  menuSeq++;
  pendingMenu = pick;
  invoke('context_menu', { seq: menuSeq, items: items.map((i) => ({ id: i.id, label: i.label, enabled: i.enabled ?? true })) }).catch(
    () => (pendingMenu = null),
  );
  return true;
}

/** Open at Login, where the build has it. */
export const loginItem = {
  get: () => (caps?.login_item ? invoke<boolean>('get_login') : Promise.resolve(false)),
  set: (on: boolean) => (caps?.login_item ? invoke<boolean>('set_login', { enabled: on }) : Promise.resolve(false)),
};

/** Put text on the clipboard: through the app in the desktop build, where a menu pick isn't
 *  a page gesture the WebView would accept. */
export function copyText(text: string) {
  if (desktop) invoke('copy_text', { text }).catch(() => {});
  else navigator.clipboard?.writeText(text).catch(() => {});
}
