/**
 * Placing the canvas graph (`layoutCanvas`): machines, their projects as lanes, each project's
 * threads in a grid of cells every grid shares, growing right or down; how it wraps to the screen
 * (`planWraps`); the order the user dragged cards into among their siblings; moving between cards
 * from the keyboard; and the view math (pan, zoom about a point, zoom to fit). Pure apart from the
 * localStorage helpers.
 */


import { seatTiles, type Seats } from "./agents-steady";

export interface Point {
  x: number;
  y: number;
}

export interface Size {
  w: number;
  h: number;
}

export interface Rect extends Point, Size {}

/** Screen = world × k + (x, y). */
export interface View {
  x: number;
  y: number;
  k: number;
}

/**
 * Which way the tree grows: `horizontal` puts the machines on the left and work to their right
 * (depths are columns, siblings stack down); `vertical` puts the machines on top and work below
 * (depths are rows, siblings sit side by side).
 */
export type Direction = "horizontal" | "vertical";

export const DIRECTIONS: readonly Direction[] = ["horizontal", "vertical"];

export interface TreeLike {
  roots: readonly string[];
  nodes: ReadonlyMap<string, { children: readonly string[] }>;
}

/** Where an edge meets a full card: its header's middle. */
export const ANCHOR = (h: number) => Math.min(h / 2, 28);

/**
 * What a node's children are, to the layout: `lanes` (a machine's projects, a drilled project's
 * status sections) each take their own row growing right or their own column growing down;
 * `items` (a project's or a section's threads) fill a grid of cells. Anything else under a node
 * (a thread's requests, terminals and pinned cards) is stacked under it, inside its cell.
 */
export type Level = "lanes" | "items";

/** The room between things on the canvas (world px). */
export interface Spacing {
  /** Between a parent and its children, along the direction (machine → projects → threads). */
  depth: number;
  /** Between lanes (projects). */
  lane: number;
  /** Between sections: at least twice a grid's gaps, so a section reads as one. */
  section: number;
  /** Between machines. */
  root: number;
  /** A grid's gaps between columns and rows. */
  cellX: number;
  cellY: number;
  /** Between a card and what's stacked under it in its cell. */
  stack: number;
  /** Growing down: how far a project's threads sit in from it (their trunk runs down the indent). */
  indent: number;
  /** Growing down: between a card and the grid or list under it. */
  under: number;
  /** Between a section's header and its cards. */
  head: number;
}

export const SPACING: Readonly<Record<Direction, Spacing>> = {
  horizontal: { depth: 56, lane: 32, section: 80, root: 56, cellX: 24, cellY: 24, stack: 24, indent: 0, under: 16, head: 14 },
  vertical: { depth: 40, lane: 40, section: 80, root: 56, cellX: 24, cellY: 24, stack: 24, indent: 32, under: 16, head: 14 },
};

/** The compact density's room: about half, so more of the canvas fits on a screen. */
export const COMPACT_SPACING: Readonly<Record<Direction, Spacing>> = {
  horizontal: { depth: 44, lane: 24, section: 56, root: 40, cellX: 16, cellY: 14, stack: 14, indent: 0, under: 12, head: 10 },
  vertical: { depth: 32, lane: 28, section: 56, root: 40, cellX: 16, cellY: 14, stack: 14, indent: 24, under: 12, head: 10 },
};

/** How a tree is drawn: which way it grows, what each node's children are, and its spacing. */
export interface CanvasShape {
  direction: Direction;
  level: (key: string) => Level | null;
  /** Lanes drawn as a section: a header row over its cards, with no edge to each of them. */
  section?: (key: string) => boolean;
  spacing?: Partial<Record<Direction, Spacing>>;
  /**
   * The access cards, not in the tree (`placeAccess`): a column left of everything, or `under` it (a
   * phone, where a column of its own pushed the machines off the screen). Beside a column every
   * machine keeps to the first one (the idle ones too), so their lines to it cross no card.
   */
  access?: { cards: readonly string[]; near: (card: string) => readonly string[]; under?: boolean };
  /**
   * Arranged by project: the machines the projects run on (`near`: a machine's projects), roots too, in a
   * column of their own between the access cards and the projects, each level with its first one (`placeHosts`).
   * The projects keep to one column then, so their lines cross no card.
   */
  hosts?: { cards: readonly string[]; near: (card: string) => readonly string[] };
  /**
   * More machines than one column shows (`FLEET`): they wrap whatever lines run to the access cards
   * (the canvas draws those only on request then), and the ones with no projects are tiles,
   * filling columns as wide as `Wraps.tiles`.
   */
  fleet?: boolean;
  /** A fleet's machine that's a tile: its card with all it holds stacked close under it, in a frame (`Placement.frames`). */
  tile?: (key: string) => boolean;
  /**
   * Seats the fleet's tiles (`agents-steady.ts`), given where each column can start and the gap
   * between them, so they stay where they are as others come and go. Without it they fill the
   * columns afresh (planning).
   */
  seat?: (tiles: readonly { key: string; h: number }[], tops: readonly number[], gap: number) => Seats;
  /** Additional machine → project edges. Each project still occupies just one lane. */
  shared?: readonly { from: string; to: string }[];
}

/**
 * How the canvas wraps to its screen (`planWraps`). `lines`: the cards to a row of every items
 * grid, one count for the whole canvas (0 or 1: a plain column). `lanes` 1 lists projects down the screen
 * instead of side by side (a phone); 2 or more, growing down, that many projects to a row, the rows
 * under each other (a machine with many small projects fills the screen's width, not a band);
 * `roots`: machines to a column growing right or to a row
 * growing down (0: all in one; idle machines always share one stack, last).
 */
export interface Wraps {
  lines: number;
  lanes: number;
  roots: number;
  /**
   * Growing right, laid out as a list down the screen instead (a machine over its projects, a
   * project over its grid, which gets the whole width): when the cards beside the grids would
   * starve them (a panel beside the canvas, a phone).
   */
  turn?: boolean;
  /**
   * Growing right, a machine sits over its projects instead of beside them, so it doesn't take a
   * column of its own that's empty under it.
   */
  stack?: boolean;
  /**
   * How wide a machine's projects may run (world px): they sit side by side while they fit, then
   * start another row. 0: one to a row. Projects with no threads always fill rows of their own,
   * after the rest, as wide as this or the widest project above them.
   */
  flow?: number;
  /** A machine with one project (or the one drilled into) sits beside it as a band over its grid or sections. */
  band?: boolean;
  /** How wide a fleet's tiles may run (world px; 0 or absent: one column). */
  tiles?: number;
}

/** More machines than this are a fleet (`CanvasShape.fleet`). */
export const FLEET = 5;
/** A canvas that was a fleet stays one down to this many: one sandbox coming and going at the edge doesn't turn it over each time. */
export const FLEET_STAYS = 4;
/** A fleet's tile is at most this wide (a machine's card, a phone's). */
const TILE_W = 320;
/** Between the cards of a tile: close, so they read as one. */
const TILE_GAP = 6;

/** A plain column of threads under each project, one stack of machines. */
export const NO_WRAPS: Wraps = { lines: 0, lanes: 0, roots: 0 };

/** Where everything goes. */
export interface Placement {
  positions: Map<string, Point>;
  /**
   * Each edge drawn, as an orthogonal line from the parent's side to the child's (world px), keyed
   * `from>to`. An edge with none isn't drawn: a section's cards sit under its header, and a grid
   * row's later cards beside its first.
   */
  routes: Map<string, Point[]>;
  /** A section header's width: its cards'. */
  widths: Map<string, number>;
  /** What a tile with more than its machine's card covers, from that card's corner. */
  frames: Map<string, Size>;
  /** How each parent's children are arranged, for dragging among them (`dropIndex`). */
  across: Map<string, boolean | "grid">;
}

/** A laid-out piece of the canvas, from its top-left. */
interface Block {
  w: number;
  h: number;
  at: [string, Point][];
  routes: [string, Point[]][];
  /**
   * What an edge into the block meets: its row heads or lanes, with the line (`y`) and their top.
   * `bus`: the line above them a row of lanes hangs off (growing down); with `drop`, a head beside
   * another (a section sharing its row) is reached along `bus` and down the gap before it at `drop`.
   */
  heads: { key: string; x: number; y: number; top: number; bus?: number; drop?: number }[];
  /** The heads sit side by side (a row of lanes): fed by a bus above them, not a trunk beside. */
  row: boolean;
  /** The line an edge into the block meets, from its top. */
  lead: number;
  /** What the block covers, when that leaves room inside it (under a machine beside its projects). */
  parts?: Rect[];
}

/** Where a top-down drop runs, in from the card's left (world px). */
const RAIL = 16;

/**
 * From a trunk at `tx` into a head of a block placed at (`bx`, `by`): along its line, or, for a
 * head beside another (`drop`), along the bus above its row and down the gap before it.
 */
function reach(h: Block["heads"][number], tx: number, bx: number, by: number): Point[] {
  if (h.drop === undefined || h.bus === undefined) return [{ x: tx, y: by + h.y }, { x: bx + h.x, y: by + h.y }];
  return [{ x: tx, y: by + h.bus }, { x: bx + h.drop, y: by + h.bus }, { x: bx + h.drop, y: by + h.y }, { x: bx + h.x, y: by + h.y }];
}

/** A project with nothing on the canvas under it. */
const empty = (tree: TreeLike, level: (key: string) => Level | null, key: string) => level(key) === "items" && !tree.nodes.get(key)?.children.some((c) => tree.nodes.has(c));

/**
 * The tree with every parent's empty projects after the ones with work, each in the order they
 * were in: where the layout draws them, so moving a card among its siblings follows what's seen.
 */
export function workFirst(tree: TreeLike, level: (key: string) => Level | null): TreeLike {
  const nodes = new Map<string, { children: readonly string[] }>();
  for (const [k, n] of tree.nodes) {
    const quiet = level(k) === "lanes" ? n.children.filter((c) => empty(tree, level, c)) : [];
    nodes.set(k, quiet.length ? { children: [...n.children.filter((c) => !quiet.includes(c)), ...quiet] } : n);
  }
  return { roots: tree.roots, nodes };
}

/**
 * Lay the canvas out: machines, then their projects (lanes), then each project's threads in a grid
 * (`Wraps.lines`) whose columns every grid shares (a column's width is its widest card's, so
 * projects' grids line up), each row as tall as its tallest cell. A thread's requests, terminals
 * and pins stack under it in its cell. Growing right, a parent sits beside its first child (their
 * edge straight) and a trunk in the gap before its children reaches each row's first card;
 * growing down, a parent's row of lanes hangs off a bus in the gap above them, dropping into each
 * card's top, and a project's grid hangs off a trunk down its indent. Projects run side by side as
 * far as `Wraps.flow`; the empty ones fill rows after the rest. Idle machines take the room left
 * under a machine beside its projects. No two cards overlap.
 */
export function layoutCanvas(tree: TreeLike, size: (key: string) => Size, shape: CanvasShape, wraps: Wraps = NO_WRAPS): Placement {
  const direction: Direction = wraps.turn ? "vertical" : shape.direction;
  const horizontal = direction !== "vertical";
  const g = shape.spacing?.[direction] ?? SPACING[direction];
  const listed = wraps.turn || wraps.lanes === 1;
  const claimed = new Set<string>();
  const claim = (k: string) => tree.nodes.has(k) && !claimed.has(k) && (claimed.add(k), true);
  const kids = (k: string) => tree.nodes.get(k)?.children ?? [];
  const roots = new Set(tree.roots);
  const widths = new Map<string, number>();
  const frames = new Map<string, Size>();
  const across = new Map<string, boolean | "grid">();

  // A card and everything under it, stacked (the cell of a grid's item, or a lane with no level).
  const stack = (key: string): Block => {
    const at: [string, Point][] = [];
    const routes: [string, Point[]][] = [];
    let y = 0;
    let w = 0;
    const gap = shape.tile?.(key) ? TILE_GAP : g.stack;
    // Stacked right under the card they belong to, they read as attached: no line (10 px of one
    // with its ports read as a tick).
    const visit = (k: string) => {
      const s = size(k);
      at.push([k, { x: 0, y }]);
      w = Math.max(w, s.w);
      y += s.h + gap;
      for (const c of kids(k)) if (claim(c)) visit(c);
    };
    visit(key);
    const lead = ANCHOR(size(key).h);
    if (shape.tile?.(key) && at.length > 1) frames.set(key, { w, h: y - gap });
    return { w, h: y - gap, at, routes, heads: [{ key, x: 0, y: lead, top: 0 }], row: false, lead };
  };

  // Every grid's cells first, so a column is as wide as its widest card in any grid.
  const cells = new Map<string, { mine: Block[]; cols: number }>();
  const colW: number[] = [];
  const lines = Math.floor(wraps.lines);
  const scan = (k: string) => {
    if (shape.level(k) === "items") {
      const mine: Block[] = [];
      for (const c of kids(k)) if (claim(c)) mine.push(stack(c));
      const cols = lines <= 0 ? 1 : Math.max(1, Math.min(lines, mine.length));
      cells.set(k, { mine, cols });
      mine.forEach((b, i) => (colW[i % cols] = Math.max(colW[i % cols] ?? 0, size(b.at[0][0]).w)));
      return;
    }
    for (const c of kids(k)) scan(c);
  };
  for (const r of new Set(tree.roots)) scan(r);
  const colX = colW.map((_, c) => colW.slice(0, c).reduce((s, w) => s + w + g.cellX, 0));

  const grid = (k: string): Block | null => {
    const { mine, cols: n } = cells.get(k) ?? { mine: [], cols: 1 };
    if (!mine.length) return null;
    across.set(k, n > 1 ? "grid" : false);
    const at: [string, Point][] = [];
    const routes: [string, Point[]][] = [];
    const heads: Block["heads"] = [];
    let y = 0;
    let w = 0;
    for (let r = 0; r * n < mine.length; r++) {
      const row = mine.slice(r * n, r * n + n);
      let right = -Infinity;
      let h = 0;
      row.forEach((b, c) => {
        // A cell wider than its column (a pinned conversation) pushes the rest of its row along.
        const x = Math.max(colX[c], right + g.cellX);
        for (const [key, p] of b.at) at.push([key, { x: x + p.x, y: y + p.y }]);
        for (const [key, pts] of b.routes) routes.push([key, pts.map((p) => ({ x: x + p.x, y: y + p.y }))]);
        right = x + Math.max(b.w, colW[c]);
        h = Math.max(h, b.h);
        if (!c) heads.push({ key: b.at[0][0], x: 0, y: y + b.lead, top: y });
      });
      w = Math.max(w, right);
      y += h + g.cellY;
    }
    return { w, h: y - g.cellY, at, routes, heads, row: false, lead: heads[0].y };
  };

  const add = (into: { at: [string, Point][]; routes: [string, Point[]][] }, b: Block, dx: number, dy: number) => {
    for (const [k, p] of b.at) into.at.push([k, { x: p.x + dx, y: p.y + dy }]);
    for (const [k, pts] of b.routes) into.routes.push([k, pts.map((p) => ({ x: p.x + dx, y: p.y + dy }))]);
  };

  // A lane (or a machine): its card with what it holds beside it (growing right) or under it.
  // `top`: where its grid starts under it, so grids side by side share a top line.
  const lane = (k: string, top?: number): Block => {
    const level = shape.level(k);
    if (!level) return stack(k);
    const solo = wraps.band && level === "lanes" ? kids(k).filter((c) => tree.nodes.has(c) && !claimed.has(c)) : [];
    // Listed down the screen, a machine with more projects sits beside its first one too, the rest
    // under it (a list left the corner beside the machine empty).
    const rest = listed && roots.has(k) ? solo.slice(1) : [];
    if ((solo.length === 1 || rest.length) && shape.level(solo[0]) && !shape.section?.(solo[0])) {
      const s = size(k);
      const a = ANCHOR(s.h);
      const b: Block = { w: 0, h: 0, at: [], routes: [], heads: [], row: false, lead: 0 };
      // A chain (a machine with one project, or the one drilled into): the two side by side as a band,
      // their edge straight, and the project's grid or sections under the band, with the whole width.
      const c = solo[0];
      claim(c);
      const cs = size(c);
      const ca = ANCHOR(cs.h);
      const ky = Math.max(0, ca - a);
      const cy = Math.max(0, a - ca);
      const cx = s.w + g.depth;
      b.at.push([k, { x: 0, y: ky }], [c, { x: cx, y: cy }]);
      b.routes.push([`${k}>${c}`, [{ x: s.w, y: ky + a }, { x: cx, y: cy + ca }]]);
      const band = Math.max(ky + s.h, cy + cs.h);
      const sub = shape.level(c) === "items" ? grid(c) : lanes(c);
      let w = cx + cs.w;
      let h = band;
      const ind = SPACING.vertical.indent;
      // With projects listed after it, its grid is a step further in, under the band, as theirs are under them.
      const sind = rest.length ? ind + g.indent : ind;
      // Their trunks: the project's down its indent (a phone's lists have none: just left of the
      // cards, as theirs), the machine's further left, so the two never run as one line.
      const ct = g.indent > 0 || !rest.length ? sind - ind / 2 : sind - 12;
      const mt = g.indent > 0 ? ind / 2 : RAIL / 2;
      if (sub) {
        const by = band + g.lane;
        const bus = band + g.lane / 2;
        add(b, sub, sind, by);
        // Down from the project to a line under the band, back along it, and down the indent into each lane.
        for (const hd of sub.heads) b.routes.push([`${c}>${hd.key}`, simplify([{ x: cx + RAIL, y: cy + cs.h }, { x: cx + RAIL, y: bus }, { x: ct, y: bus }, ...reach(hd, ct, sind, by)])]);
        w = Math.max(w, sind + sub.w);
        h = by + sub.h;
      }
      // The rest of its projects, under, a trunk down from the machine into each.
      const more = rest.length ? lanes(k) : null;
      if (more) {
        const ry = h + g.lane;
        add(b, more, ind, ry);
        for (const hd of more.heads) b.routes.push([`${k}>${hd.key}`, simplify([{ x: mt, y: ky + s.h }, ...reach(hd, mt, ind, ry)])]);
        w = Math.max(w, ind + more.w);
        h = ry + more.h;
      }
      Object.assign(b, { w, h, heads: [{ key: k, x: 0, y: ky + a, top: ky }], lead: ky + a });
      return b;
    }
    const child = level === "items" ? grid(k) : lanes(k);
    const s = size(k);
    if (shape.section?.(k)) {
      // A header row over its cards, as wide as they are; edges meet its label, never its rule.
      const w = Math.max(s.w, child?.w ?? 0);
      widths.set(k, w);
      const b: Block = { w, h: s.h, at: [[k, { x: 0, y: 0 }]], routes: [], heads: [{ key: k, x: 0, y: s.h / 2, top: 0 }], row: false, lead: s.h / 2 };
      if (child) {
        add(b, child, 0, s.h + g.head);
        b.h = s.h + g.head + child.h;
      }
      return b;
    }
    const a = ANCHOR(s.h);
    if (!child) return { w: s.w, h: s.h, at: [[k, { x: 0, y: 0 }]], routes: [], heads: [{ key: k, x: 0, y: a, top: 0 }], row: false, lead: a };
    const b: Block = { w: 0, h: 0, at: [], routes: [], heads: [], row: false, lead: 0 };
    if (horizontal && wraps.stack && level === "lanes" && roots.has(k)) {
      // Over its lanes, which sit in from it: a trunk down the indent into each lane's side.
      const ind = SPACING.vertical.indent;
      const by = s.h + g.lane;
      const tx = ind / 2;
      b.at.push([k, { x: 0, y: 0 }]);
      add(b, child, ind, by);
      for (const h of child.heads) b.routes.push([`${k}>${h.key}`, simplify([{ x: tx, y: s.h }, ...reach(h, tx, ind, by)])]);
      Object.assign(b, { w: Math.max(s.w, ind + child.w), h: by + child.h, heads: [{ key: k, x: 0, y: a, top: 0 }], lead: a });
    } else if (horizontal) {
      // Beside its first child, their edge straight; a trunk in the gap reaches the rest.
      const cy = Math.max(0, child.lead - a);
      const by = Math.max(0, a - child.lead);
      const bx = s.w + g.depth;
      const tx = s.w + g.depth / 2;
      b.at.push([k, { x: 0, y: cy }]);
      add(b, child, bx, by);
      for (const h of child.heads) b.routes.push([`${k}>${h.key}`, simplify([{ x: s.w, y: cy + a }, { x: tx, y: cy + a }, ...reach(h, tx, bx, by)])]);
      Object.assign(b, { w: bx + child.w, h: Math.max(cy + s.h, by + child.h), heads: [{ key: k, x: 0, y: cy + a, top: cy }], lead: cy + a, parts: [{ x: 0, y: cy, w: s.w, h: s.h }, { x: bx, y: by, w: child.w, h: child.h }] });
    } else if (child.row) {
      // A row of lanes under it: down to a bus in the gap above them, along, and into each top.
      const by = s.h + g.depth;
      const bus = s.h + g.depth / 2;
      b.at.push([k, { x: 0, y: 0 }]);
      add(b, child, 0, by);
      // Rows of lanes (`Wraps.lanes` ≥ 2) sit in from it: the drop runs on down the indent to each row's bus.
      for (const h of child.heads) {
        const y = h.bus === undefined ? bus : by + h.bus;
        b.routes.push([`${k}>${h.key}`, simplify([{ x: RAIL, y: s.h }, { x: RAIL, y }, { x: h.x + RAIL, y }, { x: h.x + RAIL, y: by + h.top }])]);
      }
      Object.assign(b, { w: Math.max(s.w, child.w), h: by + child.h, heads: [{ key: k, x: 0, y: a, top: 0 }], lead: a });
    } else {
      // A grid or list under it, indented: a trunk down the indent into each row's first card.
      const by = Math.max(s.h, top ?? 0) + g.under;
      // With no indent (a phone's list), the trunk runs just left of the cards.
      const tx = g.indent > 0 ? g.indent / 2 : -12;
      b.at.push([k, { x: 0, y: 0 }]);
      add(b, child, g.indent, by);
      for (const h of child.heads) b.routes.push([`${k}>${h.key}`, simplify([{ x: tx, y: s.h }, ...reach(h, tx, g.indent, by)])]);
      Object.assign(b, { w: Math.max(s.w, g.indent + child.w), h: by + child.h, heads: [{ key: k, x: 0, y: a, top: 0 }], lead: a });
    }
    return b;
  };

  // A lanes parent's lanes: stacked growing right (or listed down a phone), side by side growing down.
  const lanes = (k: string): Block | null => {
    const side = !horizontal && !listed;
    const all = kids(k).filter((c) => tree.nodes.has(c) && !claimed.has(c));
    if (!all.length) return null;
    const quiet = all.filter((c) => empty(tree, shape.level, c));
    const work = all.filter((c) => !quiet.includes(c));
    if (side && (wraps.lanes >= 2 || (quiet.length && work.length))) return laneRows(k, wraps.lanes || Math.max(1, work.length));
    if (horizontal && !listed && lines >= 2 && kids(k).length > 1 && kids(k).every((c) => shape.section?.(c))) return sectionRows(k);
    const sections = all.some((c) => shape.section?.(c));
    const flow = side ? Infinity : sections ? 0 : (wraps.flow ?? 0);
    // Side by side, every lane's grid starts at one line, under the tallest of their cards.
    const top = side || (!horizontal && flow > 0) ? Math.max(0, ...work.map((c) => size(c).h)) : undefined;
    const b: Block = { w: 0, h: 0, at: [], routes: [], heads: [], row: side, lead: 0 };
    // Rows of `cards`, side by side while they fit in `room`: the first of a row is met from the
    // trunk, the rest along a bus above the row and down the gap before them.
    const rows = (cards: readonly string[], room: number, gapX: number, gapY: number) => {
      let y = b.h ? b.h + g.lane : 0;
      let bus = g.lane / 2;
      let x = 0;
      let thick = 0;
      for (const c of cards) {
        if (!claim(c)) continue;
        const l = lane(c, top);
        if (x > 0 && x + l.w > room + 0.5) {
          y += thick + gapY;
          bus = gapY / 2;
          x = 0;
          thick = 0;
        }
        add(b, l, x, y);
        const head = { key: c, x, y: y + l.lead, top: y + (l.heads[0]?.top ?? 0) };
        b.heads.push(x === 0 || side ? head : { ...head, bus: y - bus, drop: x - gapX / 2 });
        b.w = Math.max(b.w, x + l.w);
        thick = Math.max(thick, l.h);
        b.h = Math.max(b.h, y + thick);
        x += l.w + gapX;
      }
    };
    rows(work, flow, side ? (sections ? g.section : g.lane) : g.depth, sections ? g.section : g.lane);
    rows(quiet, Math.max(flow, b.w), side ? g.lane : g.cellX, g.cellY);
    across.set(k, side || (b.heads.some((h) => h.drop !== undefined) ? "grid" : false));
    b.lead = b.heads[0].y;
    return b;
  };

  // Growing right, a drilled project's sections share a row while they fit in a grid of `lines`
  // (a one-card Failed left a row of empty cells), a section's gap apart so each reads as one. An
  // edge meets each row's first label from the trunk; the rest, along a bus above the row and down
  // the gap before them.
  const sectionRows = (k: string): Block | null => {
    const all = kids(k).filter((c) => tree.nodes.has(c) && !claimed.has(c));
    if (!all.length) return null;
    const budget = (colX[lines - 1] ?? 0) + (colW[lines - 1] ?? 0);
    across.set(k, false);
    const b: Block = { w: 0, h: 0, at: [], routes: [], heads: [], row: false, lead: 0 };
    let y = 0;
    let x = 0;
    let n = 0;
    let thick = 0;
    // A section's size with its grid `cols` wide, before it's laid out (laying out claims its cards).
    const sized = (c: string, cols: number): Size => {
      const { mine } = cells.get(c) ?? { mine: [] };
      let h = 0;
      for (let r = 0; r * cols < mine.length; r++) h += Math.max(...mine.slice(r * cols, r * cols + cols).map((m) => m.h)) + g.cellY;
      const wide = Math.min(cols, mine.length);
      const s = size(c);
      return { w: Math.max(s.w, (colX[wide - 1] ?? 0) + (colW[wide - 1] ?? 0)), h: s.h + (mine.length ? g.head + h - g.cellY : 0) };
    };
    for (const c of all) {
      if (!claim(c)) continue;
      // The gaps between sections are wider than a grid's: they don't cost a column.
      const room = budget + n * (g.section - g.cellX) - x;
      const cell = cells.get(c);
      if (x > 0 && cell && sized(c, cell.cols).w > room + 0.5) {
        // Narrower beside the one before it, if that's no taller than a row of its own.
        let fit = cell.cols - 1;
        while (fit > 0 && sized(c, fit).w > room + 0.5) fit--;
        // Not one card alone on its last row (5 in 3 + 2, not 4 + 1).
        if (fit > 2 && cell.mine.length % fit === 1 && cell.mine.length > fit) fit--;
        if (fit > 0 && sized(c, fit).h <= thick + g.section + sized(c, cell.cols).h) cell.cols = fit;
      }
      const l = lane(c);
      if (x > 0 && x + l.w > budget + n * (g.section - g.cellX) + 0.5) {
        y += thick + g.section;
        x = 0;
        n = 0;
        thick = 0;
      }
      add(b, l, x, y);
      b.heads.push(x === 0 ? { key: c, x: 0, y: y + l.lead, top: y } : { key: c, x, y: y + l.lead, top: y, bus: y ? y - g.section / 2 : -g.lane / 2, drop: x - g.section / 2 });
      b.w = Math.max(b.w, x + l.w);
      thick = Math.max(thick, l.h);
      b.h = y + thick;
      x += l.w + g.section;
      n++;
    }
    b.lead = b.heads[0]?.y ?? 0;
    return b;
  };

  // Growing down, `per` lanes to a row, the rows under each other and in from the parent (its drop
  // runs down the indent to a bus over each row); a row's grids start on one line.
  const laneRows = (k: string, per: number): Block | null => {
    const all = kids(k).filter((c) => tree.nodes.has(c) && !claimed.has(c));
    if (!all.length) return null;
    const gap = all.some((c) => shape.section?.(c)) ? g.section : g.lane;
    const work = all.filter((c) => !empty(tree, shape.level, c));
    const quiet = all.filter((c) => !work.includes(c));
    const x0 = all.length > per ? Math.max(g.indent, RAIL * 2) : 0;
    across.set(k, "grid");
    const b: Block = { w: 0, h: 0, at: [], routes: [], heads: [], row: true, lead: 0 };
    let y = 0;
    const put = (row: readonly string[]) => {
      const top = Math.max(0, ...row.map((c) => size(c).h));
      let along = x0;
      let thick = 0;
      for (const c of row) {
        if (!claim(c)) continue;
        const l = lane(c, top);
        add(b, l, along, y);
        b.heads.push({ key: c, x: along, y: y + l.lead, top: y + (l.heads[0]?.top ?? 0), bus: y - g.depth / 2 });
        b.w = Math.max(b.w, along + l.w);
        thick = Math.max(thick, l.h);
        along += l.w + gap;
      }
      b.h = y + thick;
      y += thick + g.depth;
    };
    for (let i = 0; i < work.length; i += per) put(work.slice(i, i + per));
    // The empty ones, as many to a row as fit under the rest.
    const step = Math.max(1, ...quiet.map((c) => size(c).w)) + gap;
    const fit = Math.max(work.length ? 1 : per, Math.floor((b.w - x0 + gap) / step));
    for (let i = 0; i < quiet.length; i += fit) put(quiet.slice(i, i + fit));
    b.lead = b.heads[0]?.y ?? 0;
    return b;
  };

  // Machines: each with its work, `wraps.roots` to a column (growing right) or a row (down); the
  // ones with nothing open after them, each where there's room, so they never sit among another's projects.
  const out: Placement = { positions: new Map(), routes: new Map(), widths, frames, across };
  const blocks: Block[] = [];
  const idle: Block[] = [];
  const tiles: Block[] = [];
  const hosts = new Map<string, Block>();
  const hosted = new Set(shape.hosts?.cards);
  // A machine working on another's project keeps to the blocks: its line there needs the clear channel.
  const linked = new Set(shape.shared?.map((x) => x.from));
  for (const r of tree.roots) {
    if (!claim(r)) continue;
    const b = lane(r);
    if (hosted.has(r)) {
      hosts.set(r, b);
      continue;
    }
    // One with a terminal opened to full size under it isn't a tile: every column would be that wide.
    if (shape.fleet && !linked.has(r) && !shape.level(r) && b.w <= TILE_W) tiles.push(b);
    else (b.at.length > 1 ? blocks : idle).push(b);
  }
  // Projects beside their machines are always one under the other, however it was planned.
  const per = hosted.size ? (horizontal ? Infinity : 1) : wraps.roots > 0 ? wraps.roots : Infinity;
  across.set(ROOTS, tiles.length || per < blocks.length + (idle.length ? 1 : 0) ? "grid" : !horizontal);
  const all = { at: [] as [string, Point][], routes: [] as [string, Point[]][] };
  // What's taken so far (world px).
  const placed: Rect[] = [];
  const put = (b: Block, x: number, y: number) => {
    add(all, b, x, y);
    for (const p of b.parts ?? [{ x: 0, y: 0, w: b.w, h: b.h }]) placed.push({ x: x + p.x, y: y + p.y, w: p.w, h: p.h });
  };
  let line = 0;
  let along = 0;
  let thick = 0;
  blocks.forEach((b, i) => {
    if (i && i % per === 0) {
      line += thick + g.root;
      along = 0;
      thick = 0;
    }
    put(b, horizontal ? line : along, horizontal ? along : line);
    along += (horizontal ? b.h : b.w) + g.root;
    thick = Math.max(thick, horizontal ? b.w : b.h);
  });
  // Each idle machine goes where the canvas grows least: the room under a machine beside its
  // projects, an empty corner, else after the rest. With an access column (or a project shared
  // between machines) only the first column does, so no line crosses a card.
  const first = (shape.access?.cards.length && !shape.access.under && !shape.fleet) || !!shape.shared?.length;
  const gapX = horizontal ? g.depth : g.root;
  const gapY = g.root / 2;
  const widest = wraps.flow ? wraps.flow + Math.max(0, ...tree.roots.map((r) => size(r).w)) + g.depth : Infinity;
  // Arranged by project, the ones with nothing in them fill rows after the rest, as they do under a machine.
  const bare = idle.filter((b) => shape.level(b.at[0][0]) === "items");
  let row = { x: 0, y: Math.max(0, ...placed.map((r) => r.y + r.h + g.lane)), h: 0 };
  const across0 = Math.max(wraps.flow ?? 0, ...placed.map((r) => r.x + r.w));
  for (const b of bare) {
    if (row.x > 0 && (hosted.size || row.x + b.w > across0 + 0.5)) row = { x: 0, y: row.y + row.h + g.cellY, h: 0 };
    put(b, row.x, row.y);
    row = { x: row.x + b.w + g.cellX, y: row.y, h: Math.max(row.h, b.h) };
  }
  for (const b of idle.filter((x) => !bare.includes(x))) {
    const spots: Point[] = placed.length ? placed.flatMap((r) => [{ x: r.x, y: r.y + r.h + gapY }, { x: r.x + r.w + gapX, y: r.y }]) : [{ x: 0, y: 0 }];
    const low = Math.max(0, ...placed.map((r) => r.y + r.h));
    if (placed.length) spots.push({ x: 0, y: low + gapY });
    let best: { p: Point; cost: number } | null = null;
    for (const p of spots) {
      if (first && p.x > 0.5) continue;
      if (placed.some((r) => p.x < r.x + r.w + gapX - 0.5 && r.x < p.x + b.w + gapX - 0.5 && p.y < r.y + r.h + gapY - 0.5 && r.y < p.y + b.h + gapY - 0.5)) continue;
      const right = Math.max(p.x + b.w, ...placed.map((r) => r.x + r.w));
      const bottom = Math.max(p.y + b.h, low);
      // Within the width planned for, only the height counts.
      const cost = wraps.flow ? bottom + (p.x + b.w > widest + 0.5 ? 1e6 : 0) : right * bottom;
      if (!best || cost < best.cost - 0.5 || (Math.abs(cost - best.cost) <= 0.5 && (p.y < best.p.y || (p.y === best.p.y && p.x < best.p.x)))) best = { p, cost };
    }
    if (best) put(b, best.p.x, best.p.y);
  }
  // A fleet's tiles: columns as wide as the widest, each tile on the shortest (the leftmost of
  // equals), so alike ones read in rows. A column starts under whatever is already in its way.
  if (tiles.length) {
    const w = Math.max(...tiles.map((b) => b.w));
    const step = w + g.cellX;
    const n = Math.max(1, Math.floor(((wraps.tiles ?? 0) + g.cellX) / step));
    const ends = Array.from({ length: n }, (_, c) => Math.max(0, ...placed.filter((r) => r.x < c * step + w + g.cellX && r.x + r.w + g.cellX > c * step).map((r) => r.y + r.h + g.root)));
    // Columns that would start a few px apart start together, on the lowest of them.
    for (let c = 0; c < n; c++) ends[c] = Math.max(...ends.filter((y) => y >= ends[c] && y - ends[c] < g.root));
    const byKey = new Map(tiles.map((b) => [b.at[0][0], b]));
    const list = tiles.map((b) => ({ key: b.at[0][0], h: b.h }));
    const seats = shape.seat?.(list, ends, g.cellY) ?? seatTiles(null, list.map((t) => ({ ...t, name: t.key })), ends, g.cellY, 0);
    seats.columns.forEach((col, c) => {
      let y = seats.tops[c].v;
      for (const s of col) {
        const b = s.left === undefined ? byKey.get(s.key) : undefined;
        if (b) add(all, b, c * step, y);
        y += s.h.v + g.cellY;
      }
    });
  }
  for (const [k, p] of all.at) out.positions.set(k, p);
  for (const [k, pts] of all.routes) out.routes.set(k, pts);
  // planWraps keeps a clear channel between the machine and project columns. On a
  // top-down list the same route runs outside the list, clear of the projects' indents.
  for (const { from, to } of shape.shared ?? []) {
    const a = out.positions.get(from);
    const b = out.positions.get(to);
    if (!a || !b) continue;
    const start = { x: horizontal ? a.x + size(from).w : a.x, y: a.y + ANCHOR(size(from).h) };
    const x = horizontal ? start.x + (g.depth * 2) / 3 : -20;
    // From there as the project's own line goes in, off its trunk: straight, or along its row's bus.
    const own = all.routes.find(([key]) => key.endsWith(`>${to}`) && key !== `${from}>${to}`)?.[1] ?? [];
    const end = own.at(-1) ?? { x: b.x, y: b.y + ANCHOR(size(to).h) };
    const tail = own.length > 4 ? own.slice(-3) : [end];
    out.routes.set(`${from}>${to}`, simplify([start, { x, y: start.y }, { x, y: tail[0].y }, ...tail]));
  }
  if (shape.hosts) placeHosts(out.positions, size, hosts, shape.hosts.near, !!shape.access?.under);
  if (shape.access) placeAccess(out.positions, size, shape.access);
  return out;
}

/**
 * Where a machine's connections leave it (its port on the left edge, toward where its models come
 * from): lower than the header's middle (`ANCHOR`), in line with where its projects' edge leaves
 * the other side. A card that's only its header has it inside still.
 */
export const PORT_Y = (h: number) => Math.min(Math.max(h / 2, 52), h - 14);

/**
 * A connection's curve (world px, a cubic Bézier's four points): out of the machine's port on its
 * left side, leftward into the access card's right side at its header's middle. The flow reads
 * left to right: where models come from, the machine, its projects and agents.
 */
export function linkCurve(a: Point, sa: Size, b: Point, sb: Size, kind?: string): [Point, Point, Point, Point] {
  // A project's line to its machine leaves its header, level with the machine's: straight where they line up.
  const p0 = { x: a.x, y: a.y + (kind === "runs" ? ANCHOR : PORT_Y)(sa.h) };
  const p3 = { x: b.x + sb.w, y: b.y + ANCHOR(sb.h) };
  const d = Math.max(48, Math.abs(p3.x - p0.x) / 2);
  return [p0, { x: p0.x - d, y: p0.y }, { x: p3.x + d, y: p3.y }, p3];
}

/** The point `t` (0–1) along a cubic Bézier. */
export function bezierAt([p0, p1, p2, p3]: readonly Point[], t: number): Point {
  const u = 1 - t;
  const a = u * u * u;
  const b = 3 * u * u * t;
  const c = 3 * u * t * t;
  const d = t * t * t;
  return { x: a * p0.x + b * p1.x + c * p2.x + d * p3.x, y: a * p0.y + b * p1.y + c * p2.y + d * p3.y };
}

/** How far `p` is from a Bézier (sampled), and the nearest point on it. */
export function nearCurve(c: readonly Point[], p: Point, steps = 32): { d: number; at: Point; t: number } {
  let best = { d: Infinity, at: c[0], t: 0 };
  let prev = c[0];
  for (let i = 1; i <= steps; i++) {
    const t = i / steps;
    const q = bezierAt(c, t);
    // The nearest point on the segment prev → q.
    const dx = q.x - prev.x;
    const dy = q.y - prev.y;
    const len = dx * dx + dy * dy || 1;
    const f = Math.max(0, Math.min(1, ((p.x - prev.x) * dx + (p.y - prev.y) * dy) / len));
    const at = { x: prev.x + dx * f, y: prev.y + dy * f };
    const d = Math.hypot(p.x - at.x, p.y - at.y);
    if (d < best.d) best = { d, at, t: (i - 1 + f) / steps };
    prev = q;
  }
  return best;
}

/** The gap between the access column and the machines: room for the lines' labels, clear of every card. */
export const ACCESS_GAP = 112;
/** Between two access cards in their column. */
const ACCESS_STACK = 24;

/** The gap between the machines and the projects that run on them: room for their lines. */
export const HOST_GAP = 96;

/** The machines' column (`CanvasShape.hosts`), left of everything laid out: in the order of their projects, each level with its first one where there's room; the ones with none last. `under`: after everything. */
function placeHosts(positions: Map<string, Point>, size: (key: string) => Size, blocks: ReadonlyMap<string, Block>, near: (card: string) => readonly string[], under: boolean): void {
  if (!blocks.size) return;
  const r = bounds(positions, size);
  const w = Math.max(...[...blocks.values()].map((b) => b.w));
  const rows = [...blocks].map(([key, b], i) => {
    const ys = near(key).flatMap((k) => (positions.has(k) ? positions.get(k)!.y + ANCHOR(size(k).h) - ANCHOR(size(key).h) : []));
    return { b, i, first: Math.min(...ys), mean: ys.length ? ys.reduce((s, y) => s + y, 0) / ys.length : Infinity };
  });
  rows.sort((p, q) => (p.mean === q.mean ? p.i - q.i : p.mean - q.mean));
  const x = !r ? 0 : under ? r.x : r.x - HOST_GAP - w;
  let y = !r ? 0 : under ? r.y + r.h + ACCESS_STACK * 2 : r.y;
  for (const { b, first } of rows) {
    if (!under && first !== Infinity) y = Math.max(y, first);
    for (const [k, p] of b.at) positions.set(k, { x: x + p.x, y: y + p.y });
    y += b.h + ACCESS_STACK;
  }
}

/** The access column's order: the gateway, then the org's pool, then endpoints. */
const accessRank = (key: string) => (key === "a:gateway" ? 0 : key === "a:pool" ? 1 : 2);

/**
 * The access cards (`lib/agents-access.ts`) in a column of their own LEFT of everything laid out
 * (where models come from, then the machines, then their projects and agents; so they never
 * overlap a thread or a project, and their lines run leftward out of the machines), right-aligned
 * to the gap and level with the canvas's top, so the first screen shows them. The gateway first,
 * then the pool, then endpoints, in the order of the machines that connect to them (`near`: their
 * keys). `under`: after everything instead. Adds to `positions`.
 */
export function placeAccess(positions: Map<string, Point>, size: (key: string) => Size, { cards, near, under }: NonNullable<CanvasShape["access"]>): void {
  if (!cards.length) return;
  const r = bounds(positions, size);
  const wish = (card: string) => {
    const ys = near(card).flatMap((k) => positions.get(k)?.y ?? []);
    return ys.length ? ys.reduce((a, b) => a + b, 0) / ys.length : Infinity;
  };
  const order = cards.map((k, i) => ({ k, i, y: wish(k) })).sort((a, b) => accessRank(a.k) - accessRank(b.k) || (a.y === b.y ? 0 : a.y - b.y) || a.i - b.i);
  let y = !r ? 0 : under ? r.y + r.h + ACCESS_STACK * 2 : r.y;
  for (const { k } of order) {
    positions.set(k, { x: !r ? -size(k).w : under ? r.x : r.x - ACCESS_GAP - size(k).w, y });
    y += size(k).h + ACCESS_STACK;
  }
}

/** The screen a layout is planned and fitted for (px): the canvas above the prompt bar. */
export interface Room {
  w: number;
  h: number;
  /** Kept clear around what's fitted. */
  pad: number;
  /** Fit never zooms out further than this to frame part of the canvas (the cards stop reading). */
  floor: number;
  /** …but frames everything down to this: a few points less than `floor` beats a cut-off canvas. */
  stretch?: number;
  /** …but down to this to keep what matters in view (titles still read; details have gone). */
  brief?: number;
  /** Fit pressed again: everything, however small… */
  overview?: boolean;
  /** …but never below this (a phone: titles still read); what doesn't fit then is framed from the top. */
  least?: number;
}

/** The zoom that shows all of `r` in `room`, at most 1. */
export const fitZoom = (r: Size, room: Room) => Math.min(1, (room.w - room.pad * 2) / Math.max(1, r.w), (room.h - room.pad * 2) / Math.max(1, r.h));

/**
 * The zoom Fit uses: everything, if that reads (or it's the overview); else, framed from the top,
 * small enough that everything `important` (running, waiting on you, failed) is in view, between
 * `brief` and `floor`. `all`: everything shows.
 */
export function fitPlan(positions: ReadonlyMap<string, Point>, size: (key: string) => Size, room: Room, important?: (key: string) => boolean): { k: number; all: boolean } {
  const r = bounds(positions, size);
  if (!r) return { k: 1, all: true };
  const all = fitZoom(r, room);
  // A phone's overview: as wide as the screen (its two columns whole), titles still reading.
  if (room.overview && room.least && all < room.least) return { k: Math.max(PHONE_FLOOR, Math.min(room.least, (room.w - room.pad * 2) / Math.max(1, r.w))), all: false };
  if (room.overview || all >= (room.stretch ?? room.floor)) return { k: Math.max(MIN_ZOOM, all), all: true };
  let right = 0;
  let bottom = 0;
  for (const [key, p] of positions)
    if (important?.(key)) {
      const s = size(key);
      right = Math.max(right, p.x + s.w - r.x);
      bottom = Math.max(bottom, p.y + s.h - r.y);
    }
  const k = bottom ? Math.min(room.floor, Math.max(room.brief ?? room.floor, fitZoom({ w: right, h: bottom }, room))) : room.floor;
  // Never a column cut at the right: a few points less, still brief, shows it whole (not a phone:
  // its Fit is its list at 100 %; two columns far out are Fit again's).
  const across = (room.w - ACROSS_PAD * 2) / Math.max(1, r.w);
  return { k: across < k && room.floor < 1 ? Math.max(ACROSS_FLOOR, across) : k, all: false };
}

/** Fit doesn't frame part of the canvas smaller than cards read (titles ~10 px, meta ~8 px)… */
export const READABLE = 0.75;
/** …and frames all of it down to this rather than cut it off. */
export const STRETCH = 0.55;
/** …and frames part of it down to this to keep what matters in view (titles read). */
export const BRIEF_ZOOM = 0.55;
/** …and no further so no column is cut at the right , 24 px in from each side. */
const ACROSS_FLOOR = BRIEF_ZOOM;
const ACROSS_PAD = 24;
/** A phone's Fit pressed again stops here: two columns of titles. */
export const PHONE_LEAST = 0.55;
/** …or less on a narrow one, so its two columns fit whole, but not below this. */
const PHONE_FLOOR = 0.45;
/** What the prompt bar keeps clear above it: no card ends closer than this to its top. */
const CLEAR = 16;

/**
 * The room a canvas `w` × `h` (above the prompt bar) is planned and fitted for: about 80 % of it
 * (a 6 % pad, at least 40 px), never below where cards read (a phone: 100 %).
 */
export function roomFor(w: number, h: number): Room {
  const phone = w < 640;
  return { w, h, pad: phone ? 24 : Math.max(40, Math.min(w, h) * 0.06), floor: phone ? 1 : READABLE, stretch: phone ? 1 : STRETCH, brief: phone ? 1 : BRIEF_ZOOM, least: phone ? PHONE_LEAST : undefined };
}

/** The view Fit frames in `room` (`fitPlan`): everything centred, or from the top at its zoom. */
export function fitTo(positions: ReadonlyMap<string, Point>, size: (key: string) => Size, room: Room, important?: (key: string) => boolean): View & { all: boolean } {
  const r = bounds(positions, size);
  if (!r) return { x: 0, y: 0, k: 1, all: true };
  const plan = fitPlan(positions, size, room, important);
  const v = plan.all ? fitView(r, room.w, room.h, room.pad, 1, 0) : fitView(r, room.w, room.h, room.pad, plan.k, plan.k);
  if (!plan.all) {
    // Wider than the padded screen (zoomed out to show every column whole): centred across it.
    if (r.w * v.k > room.w - room.pad * 2) v.x = (room.w - r.w * v.k) / 2 - r.x * v.k;
    // Framed from the top, the canvas runs on under the prompt bar: no card ends just above it
    // (it read as tucked under the bar), they end well clear or run on under it.
    let down = 0;
    for (const [key, p] of positions) {
      const bottom = (p.y + size(key).h) * v.k + v.y;
      if (bottom > room.h - CLEAR && bottom <= room.h) down = Math.max(down, room.h + 1 - bottom);
    }
    v.y += down;
  }
  return { ...v, all: plan.all };
}

const LINES = [1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16];

/**
 * The wraps that show this tree best at the zoom Fit will use in `room` (`fitPlan`): every number
 * of a grid's columns or rows, of machines to a line, growing down whether projects sit side by
 * side, and growing right whether it's turned into a list (a phone always is) is laid out.
 * Constraints first: nothing cut off at the right, and no grid one column wide while there's room
 * for another. Then everything reading beats part of it (`fitPlan` stretches a few points for
 * that), the biggest zoom wins; part of it: what's important and how many cards show whole. A wrap
 * must earn 2 %, turning 10 %, and a grid that leaves one card alone on its last row loses 3 %.
 */
export function planWraps(tree: TreeLike, size: (key: string) => Size, shape: CanvasShape, room: Room, important?: (key: string) => boolean): Wraps {
  // Extra project links need a clear gap between columns (or outside one top-down list).
  const shared = !!shape.shared?.length;
  // Fit again lays out for everything at its zoom; one that isn't any smaller than Fit's shows
  // nothing more, so Fit's own layout stays (and nothing moves).
  if (room.overview) {
    const first = planWraps(tree, size, shape, { ...room, overview: false }, important);
    // A phone's: two columns of titles (one was a long strip of bars down the middle), a machine
    // beside its one project if that leaves no empty corner.
    if (room.w < 640 && !shared) {
      const two = { ...first, lines: Math.max(2, first.lines), ...(shape.fleet && { tiles: 2 * Math.max(...tree.roots.map((r) => size(r).w)) + 24 }) };
      const band = { ...two, band: true };
      const q = (w: Wraps) => judge(tree, shape, layoutCanvas(tree, size, shape, w).positions, size, room, important);
      const [a, b] = [q(two), q(band)];
      return b.bad < a.bad || (b.bad === a.bad && b.score > a.score * 1.02) ? band : two;
    }
    const again = planWraps(tree, size, shape, { ...room, overview: false, stretch: 0 }, important);
    const k = (w: Wraps) => fitPlan(layoutCanvas(tree, size, shape, w).positions, size, { ...room, overview: true }, important).k;
    return k(again) > k(first) * 1.02 ? again : first;
  }
  let most = 1;
  for (const [k, n] of tree.nodes) if (shape.level(k) === "items") most = Math.max(most, n.children.length);
  const phone = room.w < 640;
  const hosts = shape.hosts?.cards ?? [];
  const machines = new Set(tree.roots).size - hosts.length;
  // What a fleet lays out as blocks: machines with projects, or with a terminal open to full size.
  const wide = (k: string): boolean => !!tree.nodes.get(k)?.children.some((c) => tree.nodes.has(c) && (size(c).w > TILE_W || wide(c)));
  const busy = tree.roots.filter((r) => shape.level(r) || wide(r)).length;
  const any = machines < 2 ? [0] : shape.fleet ? [0, 1, 2, 3, 4, 6, 9, 14, 20].filter((r) => r < Math.max(1, busy)) : [0, 1, 2, 3].filter((r) => r < machines);
  // Keep the projects beside the machines on a wide canvas even before a project's first thread.
  // A stacked layout would put an empty project below its machine.
  const beside = shared || (room.w >= 900 && tree.roots.some((r) => shape.level(r) === "lanes" && tree.nodes.get(r)?.children.some((k) => empty(tree, shape.level, k))));
  const turns = phone ? [true] : shape.direction === "horizontal" && !beside ? [false, true] : [false];
  // A machine with one project (or one drilled into): the band is worth trying.
  const chain = tree.roots.some((r) => tree.nodes.get(r)?.children.filter((c) => tree.nodes.has(c)).length === 1);
  // How wide the projects may run: what the screen has left of the access cards and the machines at
  // each zoom Fit might use (Fit again: any).
  const column = shape.access?.under ? 0 : Math.max(0, ...(shape.access?.cards.map((k) => size(k).w + ACCESS_GAP) ?? [])) + Math.max(0, ...hosts.map((k) => size(k).w + HOST_GAP));
  const machine = Math.max(0, ...tree.roots.map((r) => size(r).w));
  const zooms = room.stretch === 0 ? [1, 0.75, 0.6, 0.5, 0.4, 0.3, 0.2] : [1, 0.85, 0.75, 0.65, 0.6, 0.55];
  const several = tree.roots.some((r) => shape.level(r) === "lanes" && (tree.nodes.get(r)?.children.length ?? 0) > 1) || machines > 1;
  const g = (down: boolean) => (shape.spacing ?? SPACING)[down ? "vertical" : "horizontal"] ?? SPACING.horizontal;
  let best: Wraps = phone ? { ...NO_WRAPS, turn: true } : NO_WRAPS;
  let bestBad = Infinity;
  let bestScore = -Infinity;
  for (const turn of turns) {
    const down = turn || shape.direction === "vertical";
    // Lines to the access column leave every machine leftward: machines in one column (growing
    // right) or one to a row (growing down), never beside another's projects.
    const roots = (hosts.length || (shape.access?.cards.length && !shape.access.under && !shape.fleet) || shared) && machines > 1 ? [down ? 1 : 0] : any;
    // Simplest first (a plain column), so a wrap that doesn't earn its keep loses the tie.
    const lines = [...new Set([0, ...LINES.filter((c, i) => c <= most || LINES[i - 1] < most)])].sort((a, b) => a - b);
    // Growing down, projects all side by side, listed, or 2–6 to a row (no more than a machine has).
    let widest = 1;
    for (const [k, n] of tree.nodes) if (shape.level(k) === "lanes") widest = Math.max(widest, n.children.length);
    const lanes: number[] = turn || (shared && down) ? [1] : shape.direction === "vertical" ? [0, 1, ...[2, 3, 4, 5, 6].filter((n) => n < widest)] : [0];
    const stacks = beside || down ? [false] : [false, true];
    const side = down ? g(true).indent : machine + g(false).depth;
    const flows = phone || !several || (down && !turn) ? [0] : [0, ...zooms.map((k) => Math.floor((room.w - room.pad * 2) / k - column - side)).filter((w) => w > 296)];
    // …and listed down the screen, a machine beside its first project.
    const bands = !shared && (chain || down) ? [false, true] : [false];
    for (const bd of bands)
    for (const st of stacks)
    for (const r of roots)
      for (const l of lanes)
      for (const f of flows)
        for (const c of lines) {
          if (bd && !chain && !(turn || l === 1)) continue;
          // A grid wider than any screen Fit frames is cut off whatever else it does.
          if (c > 1 && room.stretch !== 0 && c * 296 * ACROSS_FLOOR > room.w) continue;
          const wraps: Wraps = { lines: c, lanes: l, roots: r, flow: f || undefined, turn: turn || undefined, stack: st || undefined, band: bd || undefined };
          if (shape.fleet && !phone) wraps.tiles = Math.max(f ? f + side : 0, Math.floor((room.w - room.pad * 2) / (f ? READABLE : ACROSS_FLOOR) - column));
          const p = layoutCanvas(tree, size, shape, wraps);
          const q = judge(tree, shape, p.positions, size, room, important);
          let score = q.score;
          if (turn && !phone) score *= 0.9;
          if (lonely(tree, shape, wraps)) score *= 0.97;
          if (q.bad < bestBad || (q.bad === bestBad && score > bestScore * 1.02)) (bestBad = q.bad), (bestScore = score), (best = wraps);
        }
  }
  return best;
}

/**
 * The wraps the canvas is laid out with now, unless another way shows it much better (`planWraps`):
 * something's cut off at the right, two constraints fewer are broken, or it reads a quarter bigger.
 * Planned afresh, a card more or a request less could turn the whole canvas over.
 */
export function keepWraps(was: Wraps, tree: TreeLike, size: (key: string) => Size, shape: CanvasShape, room: Room, important?: (key: string) => boolean): Wraps {
  const next = planWraps(tree, size, shape, room, important);
  const [a, b] = [was, next].map((w) => judge(tree, shape, layoutCanvas(tree, size, shape, w).positions, size, room, important));
  return b.bad <= a.bad - 2 || (b.bad <= a.bad && b.score > a.score * 1.25) ? next : was;
}

/**
 * How well a layout shows in `room` at Fit's zoom: how many constraints it breaks (`bad`) and a
 * score. The constraints: nothing cut off at the right; no grid of two or more one column wide with
 * room beside the canvas for another; no dead area in what's framed (an empty rectangle a sixth of
 * it, a third of it each way: a parent's column empty under it, a short grid beside a tall one).
 */
function judge(tree: TreeLike, shape: CanvasShape, positions: ReadonlyMap<string, Point>, size: (key: string) => Size, room: Room, important?: (key: string) => boolean): { bad: number; score: number } {
  const r = bounds(positions, size);
  if (!r) return { bad: 0, score: 0 };
  const { k, all } = fitPlan(positions, size, room, important);
  const w = room.w - room.pad * 2;
  const h = room.h - room.pad * 2;
  let bad = 0;
  // Cut off at the right: never (the canvas reads down, not across; a partial column is the worst
  // there is, worse than what matters waiting below).
  if (r.w * k > (all ? w : room.w - ACROSS_PAD * 2) + 1) bad += 4;
  // What's framed: all of it, or from the top as far as the screen goes.
  const framed = { x: r.x, y: r.y, w: Math.min(r.w, w / k), h: Math.min(r.h, h / k) };
  const dead = emptiest(positions, size, framed, 36);
  if (dead.w * dead.h >= 0.15 * framed.w * framed.h && dead.w >= 0.3 * framed.w && dead.h >= 0.3 * framed.h) bad++;
  // A grid of two or more in one column where the screen has room for two from where it starts
  // (whatever sits beside it: a tall single column beside another reads as badly), at 100 % too
  // (a phone's list is one column by design).
  if (room.floor < 1)
    for (const [key, n] of tree.nodes) {
      if (shape.level(key) !== "items" || n.children.length < 2) continue;
      const xs = new Set<number>();
      let cw = 0;
      let left = Infinity;
      for (const c of n.children) {
        const p = positions.get(c);
        if (!p) continue;
        xs.add(Math.round(p.x));
        cw = Math.max(cw, size(c).w);
        left = Math.min(left, p.x);
      }
      // Weighs double: a tall single column is what reads worst (the user's first complaint).
      if (xs.size === 1 && (left - r.x + 2 * cw + SPACING.horizontal.cellX) * k <= w) {
        bad += 2;
        break;
      }
    }
  // Everything reads: the zoom; at 100 %, where every arrangement ties, the one that fills the
  // room best (enough to earn a wrap: a 2-wide grid in the middle of a wide window read as lost);
  // below 90 %, a layout that leaves most of the room empty breaks a constraint (a phone is one
  // column wide whatever it does).
  if (all && k < 0.9 && room.w >= 640 && (r.w * k * r.h * k) / (room.w * room.h) < 0.6) bad++;
  const fill = Math.min(1, (r.w * k) / w) * Math.min(1, (r.h * k) / h);
  if (all) return { bad, score: k + (k > 0.999 && room.floor < 1 ? 0.5 : 0.01) * fill };
  // Part of it, framed from the top: what's important showing whole, then how many cards do; always
  // under any layout that shows everything (that reads down to `stretch`).
  let want = 0;
  let seen = 0;
  let cards = 0;
  let whole = 0;
  for (const [key, p] of positions) {
    const s = size(key);
    const inView = (p.x + s.w - r.x) * k <= w && (p.y + s.h - r.y) * k <= h;
    cards++;
    if (inView) whole++;
    if (important?.(key)) {
      want++;
      if (inView) seen++;
    }
  }
  // What matters out of view breaks a constraint too (Fit's whole point is to show it), and so does
  // showing part of the canvas at all: a layout that shows everything wins over one that doesn't.
  if (seen < want) bad++;
  bad++;
  return { bad, score: 0.5 * k * (0.5 + 0.5 * (want ? seen / want : 1)) * (0.3 + 0.7 * (whole / Math.max(1, cards))) };
}

/**
 * The largest empty rectangle in `box` (world px), every card grown by `grow` (the gaps between
 * cards aren't empty space): a coarse grid, a histogram per row.
 */
export function emptiest(positions: ReadonlyMap<string, Point>, size: (key: string) => Size, box: Rect, grow: number): Rect {
  const cell = Math.max(8, Math.min(box.w, box.h) / 48);
  const cols = Math.max(1, Math.ceil(box.w / cell));
  const rows = Math.max(1, Math.ceil(box.h / cell));
  const full = new Uint8Array(cols * rows);
  for (const [key, p] of positions) {
    const s = size(key);
    if (!s.w) continue;
    const c0 = Math.max(0, Math.floor((p.x - grow - box.x) / cell));
    const c1 = Math.min(cols, Math.ceil((p.x + s.w + grow - box.x) / cell));
    const q0 = Math.max(0, Math.floor((p.y - grow - box.y) / cell));
    const q1 = Math.min(rows, Math.ceil((p.y + s.h + grow - box.y) / cell));
    for (let q = q0; q < q1; q++) if (c1 > c0) full.fill(1, q * cols + c0, q * cols + c1);
  }
  const hist = new Int32Array(cols);
  const best = { x: 0, y: 0, w: 0, h: 0 };
  const stack: [number, number][] = [];
  for (let q = 0; q < rows; q++) {
    for (let c = 0; c < cols; c++) hist[c] = full[q * cols + c] ? 0 : hist[c] + 1;
    stack.length = 0;
    for (let c = 0; c <= cols; c++) {
      const hgt = c < cols ? hist[c] : 0;
      let start = c;
      while (stack.length && stack[stack.length - 1][1] >= hgt) {
        const [s0, hh] = stack.pop()!;
        if (hh * (c - s0) > best.w * best.h) Object.assign(best, { x: s0, y: q - hh + 1, w: c - s0, h: hh });
        start = s0;
      }
      stack.push([start, hgt]);
    }
  }
  return { x: box.x + best.x * cell, y: box.y + best.y * cell, w: best.w * cell, h: best.h * cell };
}

/** Whether a grid of 3 or more to a row leaves one card alone on its last row. */
function lonely(tree: TreeLike, shape: CanvasShape, wraps: Wraps): boolean {
  if (wraps.lines <= 0) return false;
  for (const [k, n] of tree.nodes) {
    if (shape.level(k) !== "items") continue;
    const m = n.children.length;
    const cols = Math.min(wraps.lines, m);
    if (cols >= 3 && m % cols === 1) return true;
  }
  return false;
}

// ── the user's arrangement ──

/** Where the roots' order is kept in an `Order`. */
export const ROOTS = "";

/**
 * How the user arranged the canvas: per parent key (`ROOTS` for the machines), its children in the
 * order they were put in. Cards only ever move among their siblings, so the layout stays tidy.
 */
export type Order = Readonly<Record<string, readonly string[]>>;

/**
 * `defaults` in the user's order: the children they placed keep their order, in the slots those
 * children take by default, and the ones they never placed (new work) keep their default place.
 */
export function mergeOrder(defaults: readonly string[], saved: readonly string[] | undefined): string[] {
  if (!saved?.length) return [...defaults];
  const here = new Set(defaults);
  const placed = saved.filter((k) => here.has(k));
  const isPlaced = new Set(placed);
  let i = 0;
  return defaults.map((k) => (isPlaced.has(k) ? placed[i++] : k));
}

/** The tree with every node's children (and the roots) in the user's order. */
export function arrange<T extends { children: readonly string[] }>(
  tree: { roots: readonly string[]; nodes: ReadonlyMap<string, T> },
  order: Order,
): TreeLike {
  const nodes = new Map<string, { children: readonly string[] }>();
  for (const [k, n] of tree.nodes) nodes.set(k, { children: order[k] ? mergeOrder(n.children, order[k]) : n.children });
  return { roots: mergeOrder(tree.roots, order[ROOTS]), nodes };
}

/** `list` with `key` moved to `index` (counted without `key`). */
export function moveTo(list: readonly string[], key: string, index: number): string[] {
  const rest = list.filter((k) => k !== key);
  rest.splice(Math.max(0, Math.min(rest.length, index)), 0, key);
  return rest;
}

/**
 * Where a sibling dragged with its centre at `at` drops: after every other sibling that reads
 * before it. Side by side (`across`) that's by x; listed, by y, except along a row that siblings
 * share (idle machines growing right): with `at` level with it, by x. `rects` are where the
 * siblings (the dragged one too) were as the drag started. In a grid (`"grid"`), the nearest cell.
 */
export function dropIndex(siblings: readonly string[], key: string, at: Point, rects: ReadonlyMap<string, Rect>, across: boolean | "grid"): number {
  // Wrapped into a grid, the siblings fill its cells in order: it drops into the cell nearest it.
  if (across === "grid") {
    let best = 0;
    let near = Infinity;
    siblings.forEach((s, i) => {
      const r = rects.get(s);
      const d = r ? Math.hypot(r.x + r.w / 2 - at.x, r.y + r.h / 2 - at.y) : Infinity;
      if (d < near) (near = d), (best = i);
    });
    return best;
  }
  const level = (a: Rect, b: Rect) => a.y < b.y + b.h && b.y < a.y + a.h;
  let i = 0;
  for (const s of siblings) {
    const r = rects.get(s);
    if (s === key || !r) continue;
    const row = !across && siblings.some((o) => o !== s && rects.has(o) && level(rects.get(o)!, r));
    const byX = across || (row && at.y >= r.y && at.y <= r.y + r.h);
    if (byX ? r.x + r.w / 2 < at.x : r.y + r.h / 2 < at.y) i++;
  }
  return i;
}

export type Arrow = "left" | "right" | "up" | "down";

/**
 * Where an arrow key moves from the card `from` (keyboard navigation between cards): the nearest
 * card that way. Cards in line with it (overlapping it across the arrow) come first, nearest
 * edge first, and of those as near, the first in reading order; with none in line, the nearest
 * by edge and offset. It follows the tree in either direction: growing right, ← is the parent, → a child,
 * ↑ / ↓ the cards above and below in the column; in the top-down board ↑ / ↓ walk a project's
 * column and ← / → go to the next column.
 */
export function nextCard(rects: ReadonlyMap<string, Rect>, from: string, arrow: Arrow): string | null {
  const a = rects.get(from);
  if (!a) return null;
  const sideways = arrow === "left" || arrow === "right";
  const sign = arrow === "right" || arrow === "down" ? 1 : -1;
  // Along the arrow and across it, as [start, end] ranges.
  const along = (r: Rect): [number, number] => (sideways ? [r.x, r.x + r.w] : [r.y, r.y + r.h]);
  const across = (r: Rect): [number, number] => (sideways ? [r.y, r.y + r.h] : [r.x, r.x + r.w]);
  const [a0, a1] = along(a);
  const [c0, c1] = across(a);
  let best: string | null = null;
  let bestScore = Infinity;
  let bestStart = Infinity;
  for (const [k, b] of rects) {
    if (k === from) continue;
    const [b0, b1] = along(b);
    // Its centre has to be further that way than this card's.
    if (sign * ((b0 + b1) / 2 - (a0 + a1) / 2) <= 0) continue;
    const gap = Math.max(0, sign > 0 ? b0 - a1 : a0 - b1);
    const [d0, d1] = across(b);
    const off = Math.max(0, d0 - c1, c0 - d1);
    const score = (off > 0 ? 1e6 + off * 2 : 0) + gap;
    // As near: the first in reading order (a parent's first child).
    if (score < bestScore - 0.5 || (Math.abs(score - bestScore) <= 0.5 && d0 < bestStart)) {
      bestScore = score;
      bestStart = d0;
      best = k;
    }
  }
  return best;
}

/** Without repeated points or points in the middle of a straight run. */
function simplify(pts: Point[]): Point[] {
  const out: Point[] = [];
  for (const p of pts) {
    const q = out[out.length - 1];
    if (q && Math.abs(q.x - p.x) < 0.5 && Math.abs(q.y - p.y) < 0.5) continue;
    const o = out[out.length - 2];
    if (o && q && ((Math.abs(o.x - q.x) < 0.5 && Math.abs(q.x - p.x) < 0.5) || (Math.abs(o.y - q.y) < 0.5 && Math.abs(q.y - p.y) < 0.5))) out[out.length - 1] = p;
    else out.push(p);
  }
  return out;
}

export function bounds(pos: ReadonlyMap<string, Point>, size: (key: string) => Size, only?: Iterable<string>): Rect | null {
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (const key of only ?? pos.keys()) {
    const p = pos.get(key);
    if (!p) continue;
    const s = size(key);
    x0 = Math.min(x0, p.x);
    y0 = Math.min(y0, p.y);
    x1 = Math.max(x1, p.x + s.w);
    y1 = Math.max(y1, p.y + s.h);
  }
  return x0 === Infinity ? null : { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

export const MIN_ZOOM = 0.15;
export const MAX_ZOOM = 2;

export const clampZoom = (k: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, k));

/**
 * The view that shows `r` whole, at most `maxK`. With `minK` (a phone, where everything at once
 * would be unreadable) it never zooms out past that; what doesn't fit then starts at the top left,
 * or, given an `anchor` (the first machine) that the top left wouldn't show, centred on it.
 */
export function fitView(r: Rect, vw: number, vh: number, pad = 48, maxK = 1, minK = 0, anchor?: Rect): View {
  const k = clampZoom(Math.max(minK, Math.min(maxK, (vw - pad * 2) / Math.max(1, r.w), (vh - pad * 2) / Math.max(1, r.h))));
  // On one axis: centred if it fits; else from the start, moved on just enough to show the anchor.
  const axis = (start: number, extent: number, view: number, a?: { start: number; extent: number }) => {
    if (extent * k <= view - pad * 2) return view / 2 - (start + extent / 2) * k;
    const first = pad - start * k;
    if (!a) return first;
    const last = view - pad - (start + extent) * k;
    // From the start if that shows the anchor whole; else the anchor centred (its start, if it's
    // bigger than the view), never past either end.
    if ((a.start + a.extent) * k + first <= view - pad) return first;
    const centred = a.extent * k > view - pad * 2 ? pad - a.start * k : view / 2 - (a.start + a.extent / 2) * k;
    return Math.max(last, Math.min(first, centred));
  };
  return {
    k,
    x: axis(r.x, r.w, vw, anchor && { start: anchor.x, extent: anchor.w }),
    y: axis(r.y, r.h, vh, anchor && { start: anchor.y, extent: anchor.h }),
  };
}

/** Zoom to `k` keeping the world point under screen point (sx, sy) where it is. */
export function zoomAt(v: View, k: number, sx: number, sy: number): View {
  const nk = clampZoom(k);
  const f = nk / v.k;
  return { k: nk, x: sx - (sx - v.x) * f, y: sy - (sy - v.y) * f };
}

export const toWorld = (v: View, sx: number, sy: number): Point => ({ x: (sx - v.x) / v.k, y: (sy - v.y) / v.k });

// ── remembered on this device ──

const ORDER_KEY = (owner: string) => `roll:agents:order:${owner}`;
const VIEW_KEY = (owner: string) => `roll:agents:view:${owner}`;
/** Parents whose order is kept, at most (the least recently arranged go first). */
const MAX_PARENTS = 500;

/** The order as a document: what's kept here and synced to roll. Anything malformed is dropped. */
export function parseOrder(v: unknown): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  if (!v || typeof v !== "object" || Array.isArray(v)) return out;
  for (const [k, list] of Object.entries(v as Record<string, unknown>)) {
    if (Array.isArray(list)) out[k] = list.filter((x): x is string => typeof x === "string").slice(0, 1000);
  }
  return out;
}

/** `order` with `parent`'s children set to `list`, most recent last, bounded. */
export function withOrder(order: Order, parent: string, list: readonly string[]): Record<string, string[]> {
  const next: Record<string, string[]> = {};
  for (const [k, v] of Object.entries(order)) if (k !== parent) next[k] = [...v];
  next[parent] = [...list];
  const keys = Object.keys(next);
  for (const k of keys.slice(0, Math.max(0, keys.length - MAX_PARENTS))) delete next[k];
  return next;
}

function readJson(key: string): unknown {
  try {
    const raw = localStorage.getItem(key);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}

function writeJson(key: string, v: unknown) {
  try {
    if (v === null) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify(v));
  } catch {
    // Private mode or full: it just isn't remembered.
  }
}

export function loadOrder(owner: string): Record<string, string[]> {
  // Free positions (from before cards only moved among their siblings) made overlaps: forget them.
  writeJson(`roll:agents:positions:${owner}`, null);
  return parseOrder(readJson(ORDER_KEY(owner)));
}

export function saveOrder(owner: string, order: Order) {
  writeJson(ORDER_KEY(owner), Object.keys(order).length ? order : null);
}

/** The view is per device: a phone and a laptop frame the canvas differently. */
export function loadView(owner: string): View | null {
  const v = readJson(VIEW_KEY(owner)) as View | null;
  return v && [v.x, v.y, v.k].every(Number.isFinite) ? { x: v.x, y: v.y, k: clampZoom(v.k) } : null;
}

export function saveView(owner: string, v: View | null) {
  writeJson(VIEW_KEY(owner), v && { x: Math.round(v.x), y: Math.round(v.y), k: Math.round(v.k * 1000) / 1000 });
}
