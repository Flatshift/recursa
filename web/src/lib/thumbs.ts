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
  const place = (segs: Iterable<HTMLElement> = root.querySelectorAll<HTMLElement>('.segmented')) => {
    const glass = document.documentElement.classList.contains('glass');
    for (const seg of segs) {
      if (!seg.isConnected) continue;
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
        if (glass && seg.closest('.toolbar')) {
          lens(seg);
          // Each copy takes its tab's laid-out width, so the two stay in register when a tight bar squeezes the tabs.
          const copies = seg.querySelectorAll<HTMLElement>(':scope > .lens > .lens-in > button');
          [...seg.children]
            .filter((c) => c.tagName === 'BUTTON')
            .forEach((t, i) => {
              copies[i]?.style.setProperty('width', `${t.getBoundingClientRect().width}px`);
              copies[i]?.style.setProperty('min-width', '0');
              copies[i]?.style.setProperty('flex', 'none');
            });
        }
      }
      seg.classList.toggle('thumb', shown);
      sizes.observe(seg);
    }
  };
  // Only the controls a change is in, or that a change brought in, are measured again. The bubble and the lens are
  // ours: changes inside them, or their own arrival, are not a reason.
  const el = (n: Node) => (n instanceof Element ? n : n.parentElement);
  const ours = (n: Node) => !!el(n)?.closest('.lens, .seg-pill');
  // Measured at once, not at the next frame: a page swap runs inside a view transition, which holds frames back until
  // the new page has been captured, and the capture must already show the bubble.
  const picks = new MutationObserver((recs) => {
    const due = new Set<HTMLElement>();
    for (const r of recs) {
      if (ours(r.target) || [...r.addedNodes].some(ours) || [...r.removedNodes].some(ours)) continue;
      const seg = el(r.target)?.closest<HTMLElement>('.segmented');
      if (seg) due.add(seg);
      for (const n of r.addedNodes) {
        if (!(n instanceof Element)) continue;
        if (n.matches('.segmented')) due.add(n as HTMLElement);
        for (const s of n.querySelectorAll<HTMLElement>('.segmented')) due.add(s);
      }
      // A control that leaves stops being watched for size; it is watched again if it comes back.
      for (const n of r.removedNodes) {
        if (!(n instanceof Element) || n.isConnected) continue;
        if (n.matches('.segmented')) sizes.unobserve(n);
        for (const s of n.querySelectorAll('.segmented')) sizes.unobserve(s);
      }
    }
    if (due.size) place(due);
  });
  picks.observe(root, {
    subtree: true,
    childList: true,
    attributes: true,
    characterData: true,
    attributeFilter: ['class', 'aria-selected', 'aria-pressed', 'aria-checked'],
  });
  // A control also changes size with no change to its markup: fonts arriving, a container query, a pane resized. The
  // root resizing can move every control; otherwise only the ones that resized.
  const sizes = new ResizeObserver((entries) => {
    const segs = entries.map((e) => e.target as HTMLElement);
    place(segs.includes(root) ? undefined : segs);
  });
  sizes.observe(root);
  place();
  void document.fonts?.ready.then(() => place());
  return () => {
    picks.disconnect();
    sizes.disconnect();
  };
}
