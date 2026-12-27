import { afterEach, describe, it, expect, vi } from 'vitest';
import { MENU_SHORTCUTS, NATIVE_COMMANDS, menuShortcut, popoverOpen, shortcut, shortcutParts, tabStep } from './keys';

describe('shortcut', () => {
  it('prints macOS glyphs in Apple order, without separators', () => {
    expect(shortcut('cmd+N', true)).toBe('⌘N');
    expect(shortcut('alt+cmd+1', true)).toBe('⌥⌘1');
    expect(shortcut('cmd+ctrl+S', true)).toBe('⌃⌘S');
    expect(shortcut('cmd+Enter', true)).toBe('⌘↵');
    expect(shortcut('cmd+,', true)).toBe('⌘,');
  });
  it('spells modifiers out elsewhere: cmd is Ctrl, alt is Shift, ctrl is Alt', () => {
    expect(shortcut('cmd+N', false)).toBe('Ctrl+N');
    expect(shortcut('alt+cmd+1', false)).toBe('Ctrl+Shift+1');
    expect(shortcut('ctrl+cmd+S', false)).toBe('Ctrl+Alt+S');
    expect(shortcut('cmd+Enter', false)).toBe('Ctrl+Enter');
    expect(shortcut('alt+shift+cmd+X', false)).toBe('Ctrl+Shift+X');
  });
  it('gives the parts for separate kbd elements', () => {
    expect(shortcutParts('cmd+Enter', true)).toEqual(['⌘', '↵']);
    expect(shortcutParts('cmd+Enter', false)).toEqual(['Ctrl', 'Enter']);
  });
});

describe('menuShortcut', () => {
  type Mods = Partial<Record<'ctrlKey' | 'shiftKey' | 'altKey' | 'metaKey', boolean>>;
  // A press on a US keyboard: `key` is what it types, taken from the code unless given.
  const press = (code: string, mods: Mods = {}, key = code.replace(/^(Key|Digit)/, '').replace('Comma', ',').replace('Period', '.')) =>
    menuShortcut({ key, code, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, ...mods });
  it('maps the Windows accelerators of the app menu to their commands', () => {
    expect(press('KeyN', { ctrlKey: true }, 'n')).toBe('go:/');
    expect(press('Comma', { ctrlKey: true })).toBe('settings');
    expect(press('Period', { ctrlKey: true })).toBe('run:stop');
    expect(press('KeyE', { ctrlKey: true, shiftKey: true })).toBe('export:csv');
    expect(press('Digit6', { ctrlKey: true })).toBe('go:/network');
    expect(press('Digit3', { ctrlKey: true, shiftKey: true }, '#')).toBe('view:path');
    expect(press('KeyI', { ctrlKey: true, shiftKey: true })).toBe('toggle:inspector');
    expect(press('KeyS', { ctrlKey: true, altKey: true }, 's')).toBe('toggle:sidebar');
    expect(press('KeyS', { ctrlKey: true }, 's')).toBe('run:save');
    expect(press('KeyF', { ctrlKey: true }, 'f')).toBe('find');
    expect(press('F11')).toBe('fullscreen');
  });
  it('reads a letter or a mark as the layout types it, and a digit by its key', () => {
    // Dvorak: the key at QWERTY's semicolon types S, and the one at QWERTY's S types O.
    expect(press('Semicolon', { ctrlKey: true }, 's')).toBe('run:save');
    expect(press('KeyS', { ctrlKey: true }, 'o')).toBeUndefined();
    // AZERTY: the comma is at QWERTY's M, and the digit row types marks.
    expect(press('KeyM', { ctrlKey: true }, ',')).toBe('settings');
    expect(press('Digit2', { ctrlKey: true }, 'é')).toBe('go:/resolvers');
    // A layout with no Latin letters: the physical key.
    expect(press('KeyF', { ctrlKey: true }, 'а')).toBe('find');
  });
  it('leaves other keys alone, Ctrl+Backspace and Ctrl+Enter included', () => {
    expect(press('Backspace', { ctrlKey: true })).toBeUndefined();
    expect(press('Enter', { ctrlKey: true })).toBeUndefined();
    expect(press('KeyN')).toBeUndefined();
    expect(press('KeyN', { ctrlKey: true, shiftKey: true })).toBeUndefined();
    expect(press('KeyN', { ctrlKey: true, metaKey: true })).toBeUndefined();
    expect(press('KeyS', { ctrlKey: true, shiftKey: true })).toBeUndefined();
  });
  it('names every native command in the table', () => {
    for (const id of NATIVE_COMMANDS) expect(Object.values(MENU_SHORTCUTS)).toContain(id);
  });
});

describe('tabStep', () => {
  it('moves left and right through a row of tabs, wrapping at the ends', () => {
    expect(tabStep('ArrowRight', 0, 6)).toBe(1);
    expect(tabStep('ArrowRight', 5, 6)).toBe(0);
    expect(tabStep('ArrowLeft', 0, 6)).toBe(5);
    expect(tabStep('Home', 3, 6)).toBe(0);
    expect(tabStep('End', 3, 6)).toBe(5);
  });
  it('leaves every other key alone', () => {
    for (const key of ['ArrowUp', 'ArrowDown', 'Enter', ' ', 'a']) expect(tabStep(key, 1, 6)).toBeNull();
  });
});

describe('popoverOpen', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('is false, not an error, where the browser has no popovers', () => {
    vi.stubGlobal('HTMLElement', class {});
    vi.stubGlobal('document', {
      querySelector: () => {
        throw new SyntaxError('unknown pseudo-class');
      },
    });
    expect(popoverOpen()).toBe(false);
  });
});
