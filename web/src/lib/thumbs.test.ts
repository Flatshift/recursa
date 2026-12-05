import { describe, expect, it } from 'vitest';
import { thumbX } from './thumbs';

describe('thumbX', () => {
  it('is the picked choice’s offset from the control’s left edge', () => {
    expect(thumbX({ left: 100 }, { left: 102 })).toBe(2);
    expect(thumbX({ left: 100 }, { left: 180 })).toBe(80);
  });
  it('adds back what a sideways-scrolling control has scrolled', () => {
    // The Inspector's six tabs in a 368px pane, scrolled 69px to show the last one: on screen the tab is 298px from
    // the control's edge, but it sits 367px into the scrolled content, which is where the bubble is placed from.
    expect(thumbX({ left: 16 }, { left: 314 }, 0, 69)).toBe(367);
  });
  it('leaves out the control’s border', () => {
    expect(thumbX({ left: 100 }, { left: 103 }, 1)).toBe(2);
  });
});
