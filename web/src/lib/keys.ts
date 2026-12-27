// Shortcut labels for tooltips and hints: the macOS glyphs on a Mac ("⌥⌘1"), "Ctrl+Shift+1" elsewhere.
// A spec is written in macOS terms: 'cmd+N', 'alt+cmd+1', 'ctrl+cmd+S', 'cmd+Enter'. Off a Mac, cmd becomes Ctrl,
// alt becomes Shift (Windows reports AltGr as Ctrl+Alt, so Ctrl+Alt+key would steal characters), ctrl becomes Alt.

type Nav = Navigator & { userAgentData?: { platform?: string } };
const platform = (navigator as Nav).userAgentData?.platform || navigator.platform || '';

/** The keyboard has a Command key. */
export const isMac = /^mac|^i(phone|pad|pod)/i.test(platform);

type Mod = 'ctrl' | 'alt' | 'shift' | 'cmd';
const MAC: Record<Mod, string> = { ctrl: '⌃', alt: '⌥', shift: '⇧', cmd: '⌘' };
const OTHER: Record<Mod, string> = { cmd: 'Ctrl', ctrl: 'Alt', alt: 'Shift', shift: 'Shift' };
const MAC_KEYS: Record<string, string> = { Enter: '↵', Escape: '⎋', Backspace: '⌫', Delete: '⌦', Tab: '⇥' };

/** The parts of a shortcut, for separate `<kbd>` elements. The last one is the key. */
export function shortcutParts(spec: string, mac = isMac): string[] {
  const parts = spec.split('+');
  const key = parts.pop() ?? '';
  const mods = parts as Mod[];
  if (mac) {
    const order: Mod[] = ['ctrl', 'alt', 'shift', 'cmd'];
    return [...order.filter((m) => mods.includes(m)).map((m) => MAC[m]), MAC_KEYS[key] ?? key];
  }
  const order = ['Ctrl', 'Alt', 'Shift'];
  const names = new Set(mods.map((m) => OTHER[m]));
  return [...order.filter((n) => names.has(n)), key];
}

/** One label: "⌘N" on a Mac, "Ctrl+N" elsewhere. */
export function shortcut(spec: string, mac = isMac): string {
  return shortcutParts(spec, mac).join(mac ? '' : '+');
}

/** Where the window has no menu bar (Windows) the page carries the menu's shortcuts: Windows' own accelerators from
 *  `app_menu()` in crates/desktop/src/shell.rs, as command ids, in the spec terms above. Keep the two in step.
 *  Ctrl+Enter is not here: the Benchmark page takes it itself (Setup.svelte). */
export const MENU_SHORTCUTS: Record<string, string> = {
  'cmd+,': 'settings',
  'cmd+N': 'go:/',
  'cmd+.': 'run:stop',
  'shift+cmd+E': 'export:csv',
  'cmd+S': 'run:save',
  'cmd+F': 'find',
  'cmd+1': 'go:/',
  'cmd+2': 'go:/resolvers',
  'cmd+3': 'go:/reliability',
  'cmd+4': 'go:/method',
  'cmd+5': 'go:/time',
  'cmd+6': 'go:/network',
  'alt+cmd+1': 'view:overview',
  'alt+cmd+2': 'view:latency',
  'alt+cmd+3': 'view:path',
  'alt+cmd+4': 'view:cdn',
  'alt+cmd+5': 'view:caps',
  'alt+cmd+6': 'view:numbers',
  'ctrl+cmd+S': 'toggle:sidebar',
  'alt+cmd+I': 'toggle:inspector',
  F11: 'fullscreen',
};

/** Commands the app itself carries out (`on_menu` in shell.rs); every other id goes to `app.command`. */
export const NATIVE_COMMANDS = ['settings', 'fullscreen'];

type Press = Pick<KeyboardEvent, 'key' | 'code' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'metaKey'>;

const CODES: Record<string, string> = { ',': 'Comma', '.': 'Period' };

/** Whether a press is the spec's key, as the native accelerators read it. A letter or a mark is the key that types it
 *  on this layout (Ctrl+S is the S key on Dvorak too), or the physical key where the layout types no Latin character
 *  there. A digit or a named key is the physical key: the digit row types marks on some layouts. */
function isKey(e: Press, key: string): boolean {
  if (/^\d$/.test(key)) return e.code === `Digit${key}`;
  if (key.length > 1) return e.code === key;
  if (/^[\x21-\x7e]$/.test(e.key)) return e.key.toLowerCase() === key.toLowerCase();
  return e.code === (CODES[key] ?? `Key${key}`);
}

/** The menu command a key press stands for off a Mac, if any. */
export function menuShortcut(e: Press): string | undefined {
  for (const [spec, id] of Object.entries(MENU_SHORTCUTS)) {
    const mods = spec.split('+');
    const key = mods.pop() ?? '';
    // As shortcutParts spells them off a Mac: cmd is Ctrl, alt and shift are Shift, ctrl is Alt. The Windows key is never part of one.
    const shift = mods.includes('alt') || mods.includes('shift');
    if (isKey(e, key) && e.ctrlKey === mods.includes('cmd') && e.altKey === mods.includes('ctrl') && e.shiftKey === shift && !e.metaKey)
      return id;
  }
  return undefined;
}

/** A popover is open, so Escape is its own: it closes that and nothing under it. Tooltips don't count. */
export const popoverOpen = () =>
  // WebKit before Safari 17 has no popovers, and throws on the selector.
  'showPopover' in HTMLElement.prototype && !!document.querySelector('[popover="auto"]:popover-open');

/** The tab a key moves to from tab `i` of `n` in a row of tabs, wrapping at the ends; null for any other key. Up and Down
 *  are left to the page: they move through a run's resolvers. */
export function tabStep(key: string, i: number, n: number): number | null {
  if (key === 'ArrowRight') return (i + 1) % n;
  if (key === 'ArrowLeft') return (i - 1 + n) % n;
  if (key === 'Home') return 0;
  if (key === 'End') return n - 1;
  return null;
}

/** Left, Right, Home and End pick a tab in any row of tabs that doesn't handle its own keys. */
export function onTabKey(e: KeyboardEvent) {
  if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
  const tab = (e.target as HTMLElement).closest<HTMLElement>('[role="tab"]');
  const tabs = [...(tab?.closest('[role="tablist"]')?.querySelectorAll<HTMLElement>('[role="tab"]:not([inert] *)') ?? [])];
  const to = tab && tabStep(e.key, tabs.indexOf(tab), tabs.length);
  if (to == null) return;
  e.preventDefault();
  tabs[to].focus();
  tabs[to].scrollIntoView({ block: 'nearest', inline: 'nearest' });
  tabs[to].click();
}
