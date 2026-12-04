// Tidy-tree layout for the network map: the groups become columns by path order, from your home on the left to the
// destinations on the right, with one row per leaf and every parent centred on its children. A group several traces
// reach from different sides hangs under the parent that carries most of them; its other links are still drawn.
import type { NetGroup, NetLink } from './types';

interface TreeOpts {
  colW: number;
  rowH: number;
  nodeW: number;
  nodeH: number;
  pad: number;
  /** Room under a cloud's last box in a column, for the cloud's name. */
  tail: number;
}
export const TREE: TreeOpts = { colW: 300, rowH: 62, nodeW: 196, nodeH: 50, pad: 16, tail: 14 };
/** Half the width of the diamond an exchange is drawn as, centred in its node; its edges end on the points. */
export const DIAMOND = 13;

export interface TreeNode {
  id: number;
  col: number;
  /** The top-left corner. */
  x: number;
  y: number;
  w: number;
  h: number;
}
interface TreeEdge {
  /** The index in `edges`. */
  index: number;
  d: string;
  /** Where the label sits: centred on `lx`, stacked up from `ly` when `above`, else down from it. */
  lx: number;
  ly: number;
  above: boolean;
}
interface Tree {
  nodes: TreeNode[];
  edges: TreeEdge[];
  width: number;
  height: number;
}

export function layout(groups: NetGroup[], edges: NetLink[], o: TreeOpts = TREE, together: number[][] = []): Tree {
  const ids = new Set(groups.map((g) => g.id));
  const real = edges.filter((e) => e.from !== e.to && ids.has(e.from) && ids.has(e.to));

  // Depth is the longest path from a root; the pass count stops a cycle from looping.
  const col = new Map<number, number>(groups.map((g) => [g.id, 0]));
  for (let i = 0; i < groups.length; i++) {
    let moved = false;
    for (const e of real) {
      const c = col.get(e.from)! + 1;
      if (c > col.get(e.to)! && c <= groups.length) {
        col.set(e.to, c);
        moved = true;
      }
    }
    if (!moved) break;
  }

  // Each group hangs under the parent that carries most traces.
  const parent = new Map<number, number>();
  const weight = new Map<number, number>();
  for (const e of real) {
    if (col.get(e.from)! >= col.get(e.to)!) continue;
    if (e.count > (weight.get(e.to) ?? 0)) {
      weight.set(e.to, e.count);
      parent.set(e.to, e.from);
    }
  }
  const order = [...groups].sort((a, b) => a.ttl_from - b.ttl_from || a.id - b.id);
  const kids = new Map<number, number[]>();
  for (const g of order) {
    const p = parent.get(g.id);
    if (p != null) kids.set(p, [...(kids.get(p) ?? []), g.id]);
  }

  // The leaves take the rows in tree order: the home group's first, then anything with no parent in ttl order. Groups
  // asked to sit together (one CDN's boxes) move, with whatever hangs under them, onto the rows after the first of
  // them, so one cloud can be drawn behind them; the links they leave behind just cross the others.
  const roots = [...order].sort((a, b) => Number(b.role === 'home') - Number(a.role === 'home')).filter((g) => !parent.has(g.id));
  const leavesOf = (id: number): number[] => {
    const ks = kids.get(id) ?? [];
    return ks.length ? ks.flatMap(leavesOf) : [id];
  };
  let leaves = roots.flatMap((g) => leavesOf(g.id));
  for (const set of together) {
    const block = [...new Set(set.flatMap(leavesOf))].filter((id) => leaves.includes(id)).sort((a, b) => leaves.indexOf(a) - leaves.indexOf(b));
    if (block.length < 2) continue;
    const first = leaves.indexOf(block[0]);
    leaves = leaves.filter((id) => !block.includes(id));
    leaves.splice(first, 0, ...block);
  }
  const y = new Map<number, number>(leaves.map((id, i) => [id, i * o.rowH]));
  const place = (id: number): number => {
    const ks = kids.get(id) ?? [];
    const v = ks.length ? ks.reduce((s, k) => s + place(k), 0) / ks.length : y.get(id)!;
    y.set(id, v);
    return v;
  };
  for (const g of roots) place(g.id);
  // A cloud's name goes under its last box in each column; whatever sits below that box leaves room for it.
  const tails = new Set<number>();
  for (const set of together) {
    const low = new Map<number, number>();
    for (const id of set) {
      const c = col.get(id);
      if (c != null && (!low.has(c) || (y.get(id) ?? 0) > (y.get(low.get(c)!) ?? 0))) low.set(c, id);
    }
    for (const id of low.values()) tails.add(id);
  }
  // A parent centred on its children can land on a leaf's row in its own column; it moves down until the row is free.
  const byCol = new Map<number, number[]>();
  for (const g of groups) byCol.set(col.get(g.id)!, [...(byCol.get(col.get(g.id)!) ?? []), g.id]);
  for (const ids of byCol.values()) {
    ids.sort((a, b) => y.get(a)! - y.get(b)! || Number(kids.has(a)) - Number(kids.has(b)));
    for (let i = 1; i < ids.length; i++) {
      const gap = o.rowH + (tails.has(ids[i - 1]) ? o.tail : 0);
      y.set(ids[i], Math.max(y.get(ids[i])!, y.get(ids[i - 1])! + gap));
    }
  }

  // Your home is a square with a house in it; the rest get a name, and the columns after it close up by the difference.
  const xOf = (c: number) => o.pad + c * o.colW - (c ? o.nodeW - o.nodeH : 0);
  const nodes = groups.map((g): TreeNode => {
    const c = col.get(g.id)!;
    return { id: g.id, col: c, x: xOf(c), y: o.pad + (y.get(g.id) ?? 0), w: g.role === 'home' ? o.nodeH : o.nodeW, h: o.nodeH };
  });
  const at = new Map(nodes.map((n) => [n.id, n]));
  const diamond = new Set(groups.filter((g) => g.role === 'exchange').map((g) => g.id));
  // Where an edge meets a node: the sides of its box, or the points of an exchange's diamond.
  const side = (n: TreeNode, right: boolean) => (diamond.has(n.id) ? n.x + n.w / 2 + (right ? DIAMOND : -DIAMOND) : right ? n.x + n.w : n.x);
  // A label sits in the gap before its destination, where the curve has flattened to that row and labels of the
  // edges fanning out of one node are a row apart. It goes on the side the curve does not come in from (above a
  // diamond, whose name is below it); a second edge into the same node takes the other side.
  const curve = (x1: number, y1: number, x2: number, y2: number) => `M${x1} ${y1}C${(x1 + x2) / 2} ${y1} ${(x1 + x2) / 2} ${y2} ${x2} ${y2}`;
  const into = new Map<number, boolean>();
  const paths = edges.map((e, index): TreeEdge | null => {
    const a = at.get(e.from);
    const b = at.get(e.to);
    if (!a || !b) return null;
    const [x1, y1, x2, y2] = [side(a, true), a.y + a.h / 2, side(b, false), b.y + b.h / 2];
    const prev = into.get(e.to);
    const above = prev == null ? diamond.has(e.to) || y1 >= y2 : !prev;
    into.set(e.to, above);
    return { index, d: curve(x1, y1, x2, y2), lx: x2 - (o.colW - o.nodeW) / 2, ly: y2, above };
  });
  const laid = paths.filter((p): p is TreeEdge => p != null);
  // Labels in one gap on neighbouring rows can face each other (one stacked down, the next stacked up) and run
  // together, as can several into one node. A label that touches another moves to whichever spot touches fewest: either
  // side of its row, of the row it leaves from (in the gap after its source), or of a point between the two. A few rounds settle it.
  const lines = (p: TreeEdge) => {
    const e = edges[p.index];
    return (e.handoff ? 1 : 0) + (e.silent_hops > 0 ? 1 : 0) + (e.rtt_step_ms != null ? 1 : 0);
  };
  type Spot = Pick<TreeEdge, 'lx' | 'ly' | 'above'>;
  const span = (p: TreeEdge, s: Spot): [number, number] => {
    const more = (lines(p) - 1) * 14;
    return s.above ? [s.ly - 18 - more, s.ly - 4] : [s.ly + 5, s.ly + 19 + more];
  };
  const gap = o.colW - o.nodeW;
  const labelled = laid.filter((p) => lines(p) > 0);
  const home = new Map(labelled.map((p) => [p, { lx: p.lx, ly: p.ly }]));
  // What a label stays off besides other labels: every box (with the cloud name under the last one in its column),
  // and an exchange's diamond and the name under it.
  const blocks = nodes.flatMap((n): [number, number, number, number][] => {
    const [cx, cy] = [n.x + n.w / 2, n.y + n.h / 2];
    if (!diamond.has(n.id)) return [[n.x, n.y, n.x + n.w, n.y + n.h + (tails.has(n.id) ? o.tail + 4 : 0)]];
    return [
      [cx - DIAMOND, cy - DIAMOND, cx + DIAMOND, cy + DIAMOND],
      [n.x, cy + 16, n.x + n.w, cy + 32],
    ];
  });
  const width = o.pad + Math.max(o.pad + o.nodeW, ...nodes.map((n) => n.x + n.w));
  const touching = (p: TreeEdge, s: Spot) => {
    const [t, b] = span(p, s);
    const others = labelled.filter((q) => {
      if (q === p || Math.abs(q.lx - s.lx) >= gap) return false;
      const [qt, qb] = span(q, q);
      return t < qb && qt < b;
    }).length;
    // Anything else under the label (about 92 wide), or an edge of the map cutting it off, counts the same.
    const under = blocks.filter(([x0, y0, x1, y1]) => s.lx + 46 > x0 && s.lx - 46 < x1 && t < y1 && y0 < b).length;
    return others + under + (s.lx - 46 < 0 || s.lx + 46 > width ? 1 : 0);
  };
  for (let round = 0; round < 4; round++) {
    let moved = false;
    for (const p of labelled) {
      const now = touching(p, p);
      if (!now) continue;
      const from = at.get(edges[p.index].from)!;
      const p0 = home.get(p)!;
      const [sx, sy] = [side(from, true) + gap / 2, from.y + from.h / 2];
      // Its own row first, then points along the link back toward where it leaves from.
      const spots: Spot[] = [0, 0.5, 0.25, 0.75, 1].flatMap((k) => {
        const [lx, ly] = [p0.lx + (sx - p0.lx) * k, p0.ly + (sy - p0.ly) * k];
        return [
          { lx, ly, above: true },
          { lx, ly, above: false },
        ];
      });
      const best = spots.map((s) => ({ s, n: touching(p, s) })).reduce((x, y) => (y.n < x.n ? y : x));
      if (best.n < now) {
        Object.assign(p, best.s);
        moved = true;
        continue;
      }
      // Nowhere better on its own: trading sides with the other label at the same box can free them both (a tall
      // label and a short one fit one way round and not the other).
      for (const q of labelled) {
        if (q === p || edges[q.index].to !== edges[p.index].to || q.lx !== p.lx || q.ly !== p.ly || q.above === p.above) continue;
        const before = now + touching(q, q);
        [p.above, q.above] = [q.above, p.above];
        if (touching(p, p) + touching(q, q) < before) {
          moved = true;
          break;
        }
        [p.above, q.above] = [q.above, p.above];
      }
    }
    if (!moved) break;
  }
  // A label stacked up from the first row can reach past the top edge: everything moves down by what it needs.
  const lift = Math.max(0, ...labelled.map((p) => 2 - span(p, p)[0]));
  if (lift) {
    for (const n of nodes) n.y += lift;
    for (const p of laid) {
      const [a, b] = [at.get(edges[p.index].from)!, at.get(edges[p.index].to)!];
      p.ly += lift;
      p.d = curve(side(a, true), a.y + a.h / 2, side(b, false), b.y + b.h / 2);
    }
  }
  // A label stacked down from the last row (up to three lines of 14) reaches past the box; the height keeps it in.
  const below = laid.filter((p) => !p.above).map((p) => p.ly + 48 + o.pad);
  return {
    nodes,
    edges: laid,
    width,
    height: Math.max(lift + o.pad * 2 + Math.max(0, ...y.values()) + o.nodeH, ...below),
  };
}
