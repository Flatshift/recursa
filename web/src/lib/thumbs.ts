// Every segmented control gets one bubble that slides to the picked choice, in place of a fill on each choice. Its
// place is measured from the picked button and handed to CSS (`.segmented.thumb` in app.css), again whenever a pick
// or the layout changes. In the toolbar over Liquid Glass the bubble is a lens: it carries a copy of the tabs, held
// in register with the real ones, which CSS enlarges while the bubble is lifted, so what passes under it is magnified.
const PICKED = ":scope > button:is(.on, [aria-selected='true'], [aria-pressed='true'], [aria-checked='true'])";

/** Where the bubble goes to cover the picked choice: the choice's left edge in the control's own content, which is
 *  what an absolutely placed child is measured from. The two rects are in the viewport, so a control that scrolls
 *  sideways (the Inspector's tabs in a narrow pane) adds back what it has scrolled, and a border is left out. */
export function thumbX(seg: { left: number }, on: { left: number }, clientLeft = 0, scrollLeft = 0): number {
  return on.left - seg.left - clientLeft + scrollLeft;
}

export function thumbs(root: HTMLElement): () => void {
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
    const glass = document.documentElement.classList.contains('glass');
    for (const seg of root.querySelectorAll<HTMLElement>('.segmented')) {
      const on = seg.querySelector<HTMLElement>(PICKED);
      const [a, b] = [seg.getBoundingClientRect(), on?.getBoundingClientRect()];
      // A control that isn't laid out yet keeps the plain fill until it is.
      const shown = !!b && b.width > 0;
      if (shown) {
        // The bubble is an element of its own, not a pseudo-element: WebKit does not always animate those.
        if (!seg.querySelector(':scope > .seg-pill')) {
          const pill = document.createElement('span');
          pill.className = 'seg-pill';
          pill.setAttribute('aria-hidden', 'true');
          seg.prepend(pill);
        }
        const x = `${thumbX(a, b, seg.clientLeft, seg.scrollLeft)}px`;
        // On its way to another choice the bubble is lifted, as it is while pressed.
        if (seg.classList.contains('thumb') && seg.style.getPropertyValue('--thumb-x') !== x) {
          seg.classList.add('moving');
          clearTimeout(timers.get(seg));
          timers.set(seg, setTimeout(() => seg.classList.remove('moving'), 110));
        }
        seg.style.setProperty('--thumb-x', x);
        seg.style.setProperty('--thumb-w', `${b.width}px`);
        if (glass && seg.closest('.toolbar')) lens(seg);
      }
      seg.classList.toggle('thumb', shown);
      sizes.observe(seg);
    }
  };
  // Only changes in or around a segmented control are a reason to measure, and the bubble and the lens are ours:
  // changes inside them, or their own arrival, are not.
  const el = (n: Node) => (n instanceof Element ? n : n.parentElement);
  const ours = (n: Node) => !!el(n)?.closest('.lens, .seg-pill');
  const near = (n: Node) => !!el(n) && (!!el(n)!.closest('.segmented') || !!el(n)!.querySelector('.segmented'));
  const picks = new MutationObserver((recs) => {
    const hit = recs.some((r) => {
      const moved = [...r.addedNodes, ...r.removedNodes];
      if (ours(r.target) || moved.some(ours)) return false;
      return !!el(r.target)?.closest('.segmented') || (r.type === 'childList' && moved.some(near));
    });
    if (hit) place();
  });
  picks.observe(root, {
    subtree: true,
    childList: true,
    attributes: true,
    characterData: true,
    attributeFilter: ['class', 'aria-selected', 'aria-pressed', 'aria-checked'],
  });
  // A control also changes size with no change to its markup: fonts arriving, a container query, a pane resized.
  const sizes = new ResizeObserver(() => place());
  sizes.observe(root);
  place();
  void document.fonts?.ready.then(place);
  return () => {
    picks.disconnect();
    sizes.disconnect();
  };
}
