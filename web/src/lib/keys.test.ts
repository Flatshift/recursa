import { describe, it, expect } from 'vitest';
import { MENU_SHORTCUTS, NATIVE_COMMANDS, menuShortcut, shortcut, shortcutParts } from './keys';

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
  const press = (code: string, mods: Partial<Record<'ctrlKey' | 'shiftKey' | 'altKey' | 'metaKey', boolean>> = {}) =>
    menuShortcut({ code, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, ...mods });
  it('maps the Windows accelerators of the app menu to their commands', () => {
    expect(press('KeyN', { ctrlKey: true })).toBe('go:/');
    expect(press('Comma', { ctrlKey: true })).toBe('settings');
    expect(press('Period', { ctrlKey: true })).toBe('run:stop');
    expect(press('Enter', { ctrlKey: true })).toBe('run:start');
    expect(press('KeyE', { ctrlKey: true, shiftKey: true })).toBe('export:csv');
    expect(press('Digit6', { ctrlKey: true })).toBe('go:/network');
    expect(press('Digit3', { ctrlKey: true, shiftKey: true })).toBe('view:path');
    expect(press('KeyI', { ctrlKey: true, shiftKey: true })).toBe('toggle:inspector');
    expect(press('KeyS', { ctrlKey: true, altKey: true })).toBe('toggle:sidebar');
    expect(press('KeyS', { ctrlKey: true })).toBe('run:save');
    expect(press('KeyF', { ctrlKey: true })).toBe('find');
    expect(press('F11')).toBe('fullscreen');
  });
  it('leaves other keys alone, Ctrl+Backspace included', () => {
    expect(press('Backspace', { ctrlKey: true })).toBeUndefined();
    expect(press('KeyN')).toBeUndefined();
    expect(press('KeyN', { ctrlKey: true, shiftKey: true })).toBeUndefined();
    expect(press('KeyN', { ctrlKey: true, metaKey: true })).toBeUndefined();
    expect(press('KeyS', { ctrlKey: true, shiftKey: true })).toBeUndefined();
  });
  it('names every native command in the table', () => {
    for (const id of NATIVE_COMMANDS) expect(Object.values(MENU_SHORTCUTS)).toContain(id);
  });
});
