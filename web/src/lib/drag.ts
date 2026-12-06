// The window's drag handles: the toolbar, the sidebar's top row, the Settings grip.
import { invoke } from '@tauri-apps/api/core';
import { mac, shell } from './api';

const CLICKABLE = new Set(['A', 'BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'LABEL', 'SUMMARY']);
const ROLES = new Set(['button', 'link', 'menuitem', 'tab', 'checkbox', 'radio', 'switch', 'option']);

/** Whether a press on `el` belongs to it rather than to the window: the same test as Tauri's drag regions. */
function clickable(el: HTMLElement): boolean {
  const editable = el.getAttribute('contenteditable');
  const tab = el.getAttribute('tabindex');
  return (
    CLICKABLE.has(el.tagName) ||
    (editable !== null && editable !== 'false') ||
    (tab !== null && tab !== '-1') ||
    ROLES.has(el.getAttribute('role') ?? '')
  );
}

/** Makes `node` move the window: anywhere in it but its controls (`deep`), or only where it is itself pressed.
 *
 *  Elsewhere it is a Tauri drag region, whose script asks for the drag on mousedown. In the Windows app that request
 *  crosses IPC and can arrive after a quick click has let go: Windows then starts no move, and tao 0.38 never clears its
 *  "dragging" flag, so no drag by the page starts again until the title bar is dragged (patches/tao clears it). There
 *  the drag is asked for only once the pointer moves with the button held, so a click asks for none. A double click
 *  maximizes, as on the title bar. */
export function dragRegion(node: HTMLElement, deep = true) {
  if (!shell || mac) {
    node.setAttribute('data-tauri-drag-region', deep ? 'deep' : '');
    return;
  }
  let from: { x: number; y: number } | null = null;

  function handle(e: MouseEvent): boolean {
    if (!deep) return e.target === node;
    for (const el of e.composedPath()) {
      if (el === node) return true;
      if (el instanceof HTMLElement && clickable(el)) return false;
    }
    return false;
  }
  function down(e: MouseEvent) {
    if (e.button !== 0 || !handle(e)) return;
    e.preventDefault(); // no text selection or caret
    if (e.detail === 2) {
      void invoke('plugin:window|internal_toggle_maximize');
    } else if (e.detail === 1) {
      from = { x: e.screenX, y: e.screenY };
      addEventListener('mousemove', move);
      addEventListener('mouseup', end);
    }
  }
  function move(e: MouseEvent) {
    if (!(e.buttons & 1)) return end();
    if (from && e.screenX === from.x && e.screenY === from.y) return;
    end();
    void invoke('plugin:window|start_dragging');
  }
  function end() {
    from = null;
    removeEventListener('mousemove', move);
    removeEventListener('mouseup', end);
  }
  node.addEventListener('mousedown', down);
  return {
    destroy() {
      node.removeEventListener('mousedown', down);
      end();
    },
  };
}
