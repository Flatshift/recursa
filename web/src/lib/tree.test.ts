import { describe, expect, it } from 'vitest';
import { DIAMOND, layout, TREE } from './tree';
import type { NetGroup, NetLink, NetRole } from './types';

const g = (id: number, role: NetRole, ttl: number): NetGroup => ({
  id,
  role,
  label: `g${id}`,
  asn: null,
  holder: null,
  owner: null,
  ix_id: null,
  ix_name: null,
  ttl_from: ttl,
  ttl_to: ttl,
  parallel: false,
  unnumbered: false,
  city_hint: null,
  rtt_ms: null,
  members: [],
  aliases: [],
  targets: [],
});
const l = (from: number, to: number, count = 1, handoff = false): NetLink => ({ from, to, count, targets: [], rtt_step_ms: 1, kind: 'direct', handoff, silent_hops: 0 });

// Home, an ISP, then an exchange with two destinations, a carrier with one and a silent stretch with one.
const groups = [
  g(0, 'home', 1),
  g(1, 'isp', 2),
  g(2, 'exchange', 4),
  g(3, 'content', 5),
  g(4, 'content', 5),
  g(5, 'carrier', 4),
  g(6, 'content', 6),
  g(7, 'silent', 4),
  g(8, 'content', 8),
];
const edges = [l(0, 1), l(1, 2, 2, true), l(2, 3), l(2, 4), l(1, 5, 1, true), l(5, 6), l(1, 7, 1, true), l(7, 8), l(5, 4)];

describe('layout', () => {
  const t = layout(groups, edges);
  it('puts a node in each group, in columns by path order', () => {
    expect(t.nodes).toHaveLength(groups.length);
    const col = (id: number) => t.nodes.find((n) => n.id === id)!.col;
    expect([col(0), col(1), col(2), col(3)]).toEqual([0, 1, 2, 3]);
  });
  it('leaves the same gap after the home square as between the other columns', () => {
    const n = (id: number) => t.nodes.find((x) => x.id === id)!;
    expect(n(1).x - (n(0).x + n(0).w)).toBe(n(2).x - (n(1).x + n(1).w));
  });
  it('overlaps no two nodes', () => {
    for (const a of t.nodes)
      for (const b of t.nodes) {
        if (a.id >= b.id) continue;
        const apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
        expect(apart, `${a.id} and ${b.id}`).toBe(true);
      }
  });
  it('draws every edge and fits the nodes', () => {
    expect(t.edges).toHaveLength(edges.length);
    for (const n of t.nodes) {
      expect(n.x + n.w).toBeLessThanOrEqual(t.width);
      expect(n.y + n.h).toBeLessThanOrEqual(t.height);
    }
  });
  it('ends an edge on the points of an exchange diamond, not its box', () => {
    const n = (id: number) => t.nodes.find((x) => x.id === id)!;
    const into = t.edges.find((e) => edges[e.index].to === 2)!;
    const outOf = t.edges.find((e) => edges[e.index].from === 2)!;
    expect(into.d.endsWith(`${n(2).x + n(2).w / 2 - DIAMOND} ${n(2).y + n(2).h / 2}`)).toBe(true);
    expect(outOf.d.startsWith(`M${n(2).x + n(2).w / 2 + DIAMOND} `)).toBe(true);
    const plain = t.edges.find((e) => edges[e.index].to === 5)!;
    expect(plain.d.endsWith(`${n(5).x} ${n(5).y + n(5).h / 2}`)).toBe(true);
  });
  it('pulls groups asked to sit together onto adjacent rows, leaving room for the cloud name under the last', () => {
    const u = layout(groups, edges, undefined, [[3, 6]]);
    const row = (id: number) => u.nodes.find((n) => n.id === id)!.y;
    expect(row(6) - row(3)).toBe(TREE.rowH);
    expect(row(4)).toBe(row(6) + TREE.rowH + TREE.tail);
    expect(u.height).toBe(t.height + TREE.tail);
    expect(row(5)).toBe(row(2) + TREE.rowH);
  });
  it('moves a parent off the leaf its children surround', () => {
    // The carrier's children sit either side of a leaf in the carrier's own column once the leaf is pulled between them.
    const gs = [g(0, 'home', 1), g(1, 'isp', 2), g(2, 'content', 4), g(3, 'carrier', 3), g(4, 'content', 5), g(5, 'content', 5)];
    const u = layout(gs, [l(0, 1), l(1, 2), l(1, 3), l(3, 4), l(3, 5)], undefined, [[2, 4]]);
    const row = (id: number) => u.nodes.find((n) => n.id === id)!.y;
    expect(row(2)).toBe(row(4) + TREE.rowH);
    expect(row(3)).toBe(row(2) + TREE.rowH + TREE.tail);
  });
  it('puts the labels of two edges into one node on opposite sides', () => {
    const [a, b] = t.edges.filter((e) => edges[e.index].to === 4);
    expect(a.above).not.toBe(b.above);
  });
  it('keeps labels on neighbouring rows from facing each other', () => {
    // Two carriers side by side: the first one's lower child and the second one's upper child are on neighbouring rows,
    // and each label would stack toward the other.
    const gs = [g(0, 'home', 1), g(1, 'isp', 2), g(2, 'carrier', 3), g(3, 'carrier', 3), g(4, 'content', 4), g(5, 'content', 4), g(6, 'content', 4), g(7, 'content', 4)];
    const es = [l(0, 1), l(1, 2), l(1, 3), tall(2, 4), tall(2, 5), tall(3, 6), tall(3, 7)];
    const u = layout(gs, es);
    const label = (to: number) => u.edges.find((e) => es[e.index].to === to)!;
    expect(label(5).above || !label(6).above).toBe(true);
  });
  // A label is about 92 wide; its lines are 14 apart, stacked up from 7 above its row or down from 16 below it.
  const rect = (u: ReturnType<typeof layout>, es: NetLink[], i: number) => {
    const e = u.edges[i];
    const n = (es[e.index].handoff ? 1 : 0) + (es[e.index].silent_hops > 0 ? 1 : 0) + (es[e.index].rtt_step_ms != null ? 1 : 0);
    const [t, b] = e.above ? [e.ly - 18 - (n - 1) * 14, e.ly - 4] : [e.ly + 5, e.ly + 19 + (n - 1) * 14];
    return { x0: e.lx - 46, x1: e.lx + 46, t, b };
  };
  const clashes = (u: ReturnType<typeof layout>, es: NetLink[]) => {
    const rs = u.edges.map((_, i) => rect(u, es, i));
    const hit = (a: (typeof rs)[number], x0: number, x1: number, t: number, b: number) => a.x0 < x1 && x0 < a.x1 && a.t < b && t < a.b;
    let n = 0;
    rs.forEach((a, i) => {
      if (a.t < 0 || a.x0 < 0 || a.x1 > u.width || a.b > u.height) n++;
      rs.slice(i + 1).forEach((c) => hit(a, c.x0, c.x1, c.t, c.b) && n++);
      u.nodes.forEach((m) => hit(a, m.x, m.x + m.w, m.y, m.y + m.h) && n++);
    });
    return n;
  };
  const tall = (from: number, to: number): NetLink => ({ ...l(from, to, 1, true), silent_hops: 2 });
  it('moves everything down for a tall label above the first row', () => {
    const es = [l(0, 1), tall(1, 2), l(1, 3)];
    const u = layout([g(0, 'home', 1), g(1, 'isp', 2), g(2, 'content', 3), g(3, 'content', 3)], es);
    expect(u.nodes.find((n) => n.id === 2)!.y).toBeGreaterThan(TREE.pad);
    expect(clashes(u, es)).toBe(0);
  });
  it('finds every label a clear place when several links meet at one box', () => {
    // Three carriers and the ISP itself all reach one destination, beside two that have a link each.
    const gs = [g(0, 'home', 1), g(1, 'isp', 2), g(2, 'carrier', 3), g(3, 'carrier', 3), g(4, 'carrier', 3), g(5, 'content', 4), g(6, 'content', 4), g(7, 'content', 4)];
    const es = [l(0, 1), tall(1, 2), tall(1, 3), tall(1, 4), tall(2, 5), tall(3, 6), tall(4, 7), l(2, 6), l(4, 6), tall(1, 6)];
    const u = layout(gs, es);
    expect(clashes(u, es)).toBe(0);
  });
  it('keeps a label off the boxes its link passes', () => {
    // A link that skips a column: its halfway point is over the column it skips.
    const gs = [g(0, 'home', 1), g(1, 'isp', 2), g(2, 'carrier', 3), g(3, 'content', 4), g(4, 'content', 4)];
    const es = [l(0, 1), tall(1, 2), tall(2, 3), tall(2, 4), tall(1, 3), tall(1, 4)];
    const u = layout(gs, es);
    expect(clashes(u, es)).toBe(0);
  });
  it('survives a cycle', () => {
    expect(layout(groups.slice(0, 3), [l(0, 1), l(1, 2), l(2, 1)]).nodes).toHaveLength(3);
  });
  it('lays out nothing as nothing', () => {
    expect(layout([], [])).toMatchObject({ nodes: [], edges: [] });
  });
});
