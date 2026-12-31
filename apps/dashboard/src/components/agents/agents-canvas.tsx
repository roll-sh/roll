import { ArrowDownFromLine, ArrowRightFromLine, CircleDot, ListRestart, Maximize, Minus, Plus, Unplug } from "lucide-react";
import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useReducer,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useReducedMotion } from "@roll/brand";
import { FOLDED_MACHINES, sharedProjectEdges, type Graph, type GraphNode } from "@/lib/agents-graph";
import {
  ACCESS_GAP,
  arrange,
  bezierAt,
  bounds,
  COMPACT_SPACING,
  linkCurve,
  nearCurve,
  dropIndex,
  FLEET,
  FLEET_STAYS,
  fitPlan,
  fitTo,
  fitView,
  keepWraps,
  layoutCanvas,
  loadOrder,
  nextCard,
  loadView,
  moveTo,
  NO_WRAPS,
  planWraps,
  roomFor,
  ROOTS,
  saveOrder,
  saveView,
  SPACING,
  toWorld,
  withOrder,
  workFirst,
  type Arrow,
  type CanvasShape,
  type Direction,
  type Level,
  type Order,
  type Placement,
  type Point,
  type Rect,
  type Room,
  type Size,
  type View,
  type Wraps,
} from "@/lib/agents-layout";
import { dueAt, hold, readingOrder, seatTiles, stillFramed, swapSeats, type Held, type Seats } from "@/lib/agents-steady";
import { CanvasEngine, type SceneEdge, type SceneLink, type SceneMeta } from "./canvas-engine";

/**
 * A connection drawn on the canvas (`lib/agents-access.ts`): from a machine's card to an access
 * card. `label` (in the gap before the access column) only says what needs attention
 * ("connecting…", "couldn't join"); what it carries is `detail`, shown on hover beside its
 * Disconnect, the question that asks (`cut`).
 */
export interface CanvasLink extends SceneLink {
  label?: string;
  detail?: string;
  cut?: string;
}
import { AnimatePresence, motion, useMotionValue, type Transition } from "motion/react";
import { CARD_OUT, POPOVER_IN } from "@/lib/agents-motion";
import { usePresenceTracks } from "./presence";
import { Minimap, type MinimapHandle } from "./minimap";
import { FleetContext, NO_FLEET, type Fleet } from "./fleet-context";

export interface CanvasHandle {
  /** Pan (and zoom) so a node is in view; `zoom` sets the scale. */
  focus: (key: string, zoom?: number) => void;
  /** Pan to a node only if it isn't already in view (it keeps the zoom). */
  reveal: (key: string) => void;
  fit: () => void;
}

/**
 * The canvas: the engine's canvas underneath, the cards in a world layer on top, placed by the
 * tidy layout, growing to the right or down (`direction`), in the order the user dragged cards
 * into (a card moves among its siblings, so nothing ever overlaps). The order is the caller's
 * (`order`, `onOrder`: a canvas view's, synced through roll), else kept here under `storageKey`;
 * the view (pan and zoom) is remembered per device under `storageKey`, and a new `storageKey`
 * (another canvas view) goes back to how that one was framed, or fits it. Keyboard: + / − zoom, 0
 * is 100 %, 1 fits, arrows pan, ⌥↑ / ⌥↓ move the focused card among its siblings (⌥← / ⌥→ where
 * they sit side by side), ⇧D switches the direction, Escape calls `onEscape`.
 */
export const AgentsCanvas = memo(forwardRef<
  CanvasHandle,
  {
    graph: Graph;
    /** Where the view (and an uncontrolled order) is remembered on this device. */
    storageKey: string;
    /** Its cards come and go (what runs now): framed afresh each time, not where it was left. */
    fleeting?: boolean;
    /** Arranged by project: the machines stand left of the projects that run on them, a line to each (`links`, `runs`). */
    hosted?: boolean;
    /** The order to show; without it the canvas keeps its own. */
    order?: Order;
    onOrder?: (order: Order) => void;
    /** When it changes (the view's filter did), fit what's shown again. */
    fitKey?: string;
    /** Which way the tree grows (`horizontal` when absent). */
    direction?: Direction;
    /** With it, the toolbar switches the direction. */
    onDirection?: (direction: Direction) => void;
    /** `compact`: cards fold their details (`[data-detail]`) and sit closer. */
    density?: "compact";
    /** Long lists and many projects wrap to the screen's shape (`planWraps`) instead of one long column. */
    wrap?: boolean;
    /** Enter on a focused card: open it, saying whether it did (else Enter goes into the card). */
    onOpen?: (key: string) => boolean;
    render: (node: GraphNode) => ReactNode;
    defaultSize: (node: GraphNode) => Size;
    onEscape?: () => void;
    overlay?: ReactNode;
    /** Off while something covers the canvas: its keys go to that instead. */
    active?: boolean;
    /** The card whose conversation or settings are open beside it. */
    selected?: string;
    /** More cards marked the same way (a run's threads while the automations sheet shows it). */
    highlighted?: readonly string[];
    /** Threads Fit frames when everything is too small to read (running, waiting on you, failed). */
    matters?: (key: string) => boolean;
    /** A machine's name: one made again under the same name gets its place back. */
    nameOf?: (key: string) => string | undefined;
    /**
     * A card's launch handle (`data-launch="p:…"`, `m:…`, `t:…`) dragged out and dropped on empty
     * canvas, with where (client coordinates). A plain click on the handle stays a click.
     */
    onLaunch?: (source: string, at: Point) => void;
    /**
     * Something over the canvas's bottom (the prompt bar): fitting, focusing and revealing keep
     * cards above its top edge, wherever it is at that moment.
     */
    keepClear?: React.RefObject<HTMLElement | null>;
    /** Gets the zoom bar: the prompt bar leaves it room (prompt-bar.tsx). */
    zoomBar?: React.Ref<HTMLDivElement>;
    /** Keys shown inside another card (a fork or subagent on its thread's card, `absorbChildren`): that card is what's revealed, focused and marked. */
    host?: ReadonlyMap<string, string>;
    /** Machines' connections to the access cards (`kind: "access"`, laid out in a column of their own). */
    links?: readonly CanvasLink[];
    /** A machine's port (`data-connect="m:…"`) dragged onto an access card. */
    onConnect?: (machine: string, card: string) => void;
    /** Disconnect, from the button on a hovered line (a link with `cut`). */
    onDisconnect?: (link: string) => void;
    /** More of the canvas's own controls, first in its toolbar (+ Add). */
    tools?: ReactNode;
  }
>(function AgentsCanvas({ graph, storageKey, fleeting = false, hosted = false, order: shownOrder, onOrder, fitKey, direction = "horizontal", onDirection, density, wrap = true, onOpen, render, defaultSize, onEscape, overlay, active = true, selected: selectedKey, highlighted, matters, nameOf, onLaunch, keepClear, zoomBar, host, links: allLinks = NO_LINKS, onConnect, onDisconnect, tools }, ref) {
  // A card shown inside another stands for that one.
  const selected = selectedKey && (host?.get(selectedKey) ?? selectedKey);
  const reduced = useReducedMotion();
  const container = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const world = useRef<HTMLDivElement>(null);
  const engine = useRef<CanvasEngine | null>(null);
  const [sizes, setSizes] = useState<Map<string, Size>>(() => new Map());
  const [ownOrder, setOwnOrder] = useState<Order>({});
  const order = shownOrder ?? ownOrder;
  // While a card is dragged: its siblings in the order it would drop into.
  // A fleet's tile trades seats with the one it's over (`swap`: the two of them).
  const [preview, setPreview] = useState<{ parent: string; list: string[]; swap?: readonly [string, string] } | null>(null);
  // The zoom bar's "60%", written as the view moves: as state, every step of a zoom rendered the
  // whole canvas (200 cards) again.
  const zoomText = useRef<HTMLSpanElement>(null);
  const minimap = useRef<MinimapHandle | null>(null);
  const fitted = useRef(false);
  const viewChanged = useRef<((v: View) => void) | null>(null);
  const controlled = shownOrder !== undefined;
  useEffect(() => {
    if (!controlled) setOwnOrder(loadOrder(storageKey));
  }, [storageKey, controlled]);

  const setOrder = useCallback(
    (next: Order) => {
      if (onOrder) return onOrder(next);
      setOwnOrder(next);
      saveOrder(storageKey, next);
    },
    [storageKey, onOrder],
  );

  useLayoutEffect(() => {
    if (!container.current || !canvas.current || !world.current) return;
    let zoomTextAt = 0;
    let zoomTextLater: ReturnType<typeof setTimeout> | undefined;
    const e = new CanvasEngine(container.current, canvas.current, world.current, {
      reducedMotion: reduced,
      onView: (v: View) => {
        const c = container.current;
        // Smaller, cards go flat and their frames and tones firmer (globals.css), so they still
        // tell each other apart; what's on them stays as it is.
        if (c && v.k < GREEK !== c.hasAttribute("data-greek")) c.toggleAttribute("data-greek", v.k < GREEK);
        if (c && v.k < BRIEF !== c.hasAttribute("data-brief")) c.toggleAttribute("data-brief", v.k < BRIEF);
        if (c && v.k < FAR !== c.hasAttribute("data-far")) c.toggleAttribute("data-far", v.k < FAR);
        minimap.current?.view(v);
        // The zoom's readout: new text repaints the page, so while it changes, at most every
        // ZOOM_TEXT_MS, and where it rests.
        const text = `${Math.round(v.k * 100)}%`;
        const show = () => {
          if (zoomText.current && zoomText.current.textContent !== text) zoomText.current.textContent = text;
          zoomTextAt = performance.now();
        };
        clearTimeout(zoomTextLater);
        if (performance.now() - zoomTextAt >= ZOOM_TEXT_MS) show();
        else zoomTextLater = setTimeout(show, ZOOM_TEXT_MS);
        viewChanged.current?.(v);
      },
      onSizes: (changed) =>
        setSizes((prev) => {
          const next = new Map(prev);
          for (const [k, s] of changed) next.set(k, s);
          return next;
        }),
    });
    engine.current = e;
    if (zoomText.current) zoomText.current.textContent = `${Math.round(e.view.k * 100)}%`;
    // Cards mounted before the engine existed register now.
    world.current.querySelectorAll<HTMLElement>("[data-card]").forEach((el) => e.register(el.dataset.key!, el));
    // Follow light/dark switches.
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    const onTheme = () => e.refreshColors();
    mq.addEventListener("change", onTheme);
    return () => {
      mq.removeEventListener("change", onTheme);
      clearTimeout(zoomTextLater);
      e.destroy();
      engine.current = null;
    };
    // The engine lives as long as the canvas; options follow below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => engine.current?.setOptions({ reducedMotion: reduced }), [reduced]);

  const sizeOf = useCallback(
    (key: string): Size => sizes.get(key) ?? defaultSize(graph.nodes.get(key)!),
    [sizes, defaultSize, graph],
  );

  // Many machines (docs/code/agents.md, "A fleet"): they wrap into columns, the ones with no
  // projects as short tiles (`data-fleet`, `data-spare`).
  const wasFleet = useRef(false);
  const machineCount = useMemo(() => graph.roots.filter((k) => graph.nodes.get(k)?.kind === "machine").length, [graph]);
  const fleet = machineCount > FLEET || (wasFleet.current && machineCount >= FLEET_STAYS);
  useEffect(() => void (wasFleet.current = fleet), [fleet]);
  // By project, the machines with one here stand beside them; in a fleet the others are tiles after them.
  const hosts = useMemo(() => {
    if (!hosted) return [];
    const used = new Set(allLinks.filter((l) => l.kind === "runs").map((l) => l.to));
    return graph.roots.filter((k) => (graph.nodes.get(k)?.kind === "machine" && (!fleet || used.has(k))) || (!fleet && k === FOLDED_MACHINES));
  }, [hosted, allLinks, graph, fleet]);
  // Its machines with a few projects at most are tiles, everything on them stacked in one narrow
  // column: as a tree each took a row three cards wide. One that shares a project with another
  // keeps its tree, which the line between them needs.
  const tiles = useMemo((): ReadonlySet<string> => {
    if (!fleet && !hosted) return NO_FLEET.tiled;
    const shared = new Set(sharedProjectEdges(graph).flatMap((e) => [e.from, graph.nodes.get(e.to)?.parent ?? ""]));
    const few = (k: string) => graph.nodes.get(k)!.children.filter((c) => graph.nodes.get(c)?.kind === "project").length <= TILE_PROJECTS;
    return new Set(graph.roots.filter((k) => k === FOLDED_MACHINES || (graph.nodes.get(k)?.kind === "machine" && !shared.has(k) && few(k))));
  }, [graph, fleet, hosted]);
  const rootOf = useCallback(
    (key: string) => {
      let k = key;
      for (let p = graph.nodes.get(k)?.parent; p; p = graph.nodes.get(k)?.parent) k = p;
      return k;
    },
    [graph],
  );
  const inTiles = useMemo((): Fleet => (fleet || hosted ? { on: true, tiled: new Set([...graph.nodes.keys()].filter((k) => tiles.has(rootOf(k)))) } : NO_FLEET), [fleet, hosted, graph, tiles, rootOf]);
  // How a fleet was framed is its own: a view kept from when it was one column shows nothing now.
  const viewKey = `${storageKey}${hosted ? ":wired" : ""}${fleet ? ":fleet" : ""}`;
  // What each node's children are to the layout: a machine's projects and a drilled project's
  // status sections are lanes, a project's or a section's threads the items of a grid.
  const level = useCallback(
    (k: string): Level | null => {
      const n = graph.nodes.get(k);
      if (n && tiles.has(n.kind === "machine" ? k : (n.parent ?? ""))) return null;
      if (n?.kind === "machine") return "lanes";
      if (n?.kind === "project") return n.children.some((c) => graph.nodes.get(c)?.kind === "group") ? "lanes" : "items";
      return n?.kind === "group" ? "items" : null;
    },
    [graph, tiles],
  );
  const arranged = useMemo(() => workFirst(arrange(graph, preview && !preview.swap ? withOrder(order, preview.parent, preview.list) : order), level), [graph, order, preview, level]);
  // A drilled project's status groups are sections: a header row over their cards.
  const isSection = useCallback((k: string) => graph.nodes.get(k)?.kind === "group", [graph]);
  // The screen the layout is planned for (`planWraps`) and fitted to (`roomFor`), coarse.
  const [screen, setScreen] = useState<Size>({ w: 1440, h: 760 });
  // A phone's access cards sit under everything, with no lines up to them: a machine's card names what it goes through.
  // A fleet's would fan out over everything: only the ones of the card last pointed at (kept past
  // its edge, so a line's Disconnect can be reached). Joining or failed, the machine's own mark says so.
  const [pointed, setPointed] = useState<string | null>(null);
  const links = useMemo(() => {
    if (screen.w < 640) return NO_LINKS;
    return fleet ? allLinks.filter((l) => l.from === pointed || l.kind === "runs" || hosts.includes(l.from)) : allLinks;
  }, [allLinks, fleet, hosts, pointed, screen.w]);
  /** The lines of a card: a project's machines and what they reach models through, and the other way round. */
  const linesOf = useCallback(
    (key: string): ReadonlySet<string> => {
      const root = rootOf(key);
      const machines = graph.nodes.get(root)?.kind === "machine" ? [root] : allLinks.flatMap((l) => (l.from === root ? l.to : l.to === root ? l.from : []));
      const at = new Set(machines);
      return new Set(allLinks.filter((l) => l.from === root || l.to === root || (l.kind === "runs" ? at.has(l.to) && graph.nodes.get(root)?.kind !== "project" : at.has(l.from) && graph.nodes.get(root)?.kind !== "access")).map((l) => l.key));
    },
    [allLinks, graph, rootOf],
  );
  // Fit pressed again when the first didn't show everything: laid out and framed for all of it.
  const [overview, setOverview] = useState(false);
  const nameRef = useRef(nameOf);
  nameRef.current = nameOf;
  const mattersRef = useRef(matters);
  mattersRef.current = matters;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  // What Fit keeps in view: work going on, waiting on you or failed, and the open card.
  const important = useCallback(
    (k: string) => {
      const n = graph.nodes.get(k);
      return !!n && (n.busy || n.kind === "request" || k === selectedRef.current || !!mattersRef.current?.(k));
    },
    [graph],
  );
  /**
   * What the layout holds on to, so the canvas stays put while its machines work (`agents-steady.ts`):
   * how it wraps (planned afresh only when `asked` changes: the screen, the view, Fit pressed), who
   * sits where among a fleet's tiles, and the room a machine's card had. `settled`: every card was
   * measured once; until then each measurement plans again.
   */
  const planned = useRef<{ sig: string; asked: string; settled: boolean; wraps: Wraps } | null>(null);
  const seated = useRef<{ seats: Seats; gap: number; order: string; saving?: string; tidied: number; filter?: string } | null>(null);
  const rooms = useRef<ReadonlyMap<string, Held>>(new Map());
  // Fit pressed: gaps close and it's planned again.
  const [tidied, tidyUp] = useReducer((n: number) => n + 1, 0);
  // Something held is due to go.
  const [released, release] = useReducer((n: number) => n + 1, 0);
  const swap = preview?.swap;
  // What matters, as a value: `important` reads refs (the page's `matters`, the open card), so the
  // layout re-plans when it changes, not at whatever render comes next (a zoom step re-laid it out).
  const mattering = [...graph.nodes.keys()].filter(important).join(",");
  /** The layout: the cards' measured sizes, wrapped the way that shows them best on this screen (`planWraps`). */
  const shown = useMemo((): Placement & { size: (k: string) => Size; wraps: Wraps; shape: CanvasShape } => {
    const now = Date.now();
    const settled = !!planned.current?.settled;
    // A tile not measured yet is as tall as the others are.
    const tall = [...tiles].flatMap((k) => sizes.get(k)?.h ?? []).sort((a, b) => a - b);
    const typical = tall[tall.length >> 1] ?? 120;
    const held = new Map<string, Held>();
    const size = (k: string): Size => {
      const n = graph.nodes.get(k);
      if (!n) return ZERO;
      // A section's header is a fixed row (drawn as wide as its cards, `--section-w`): measured, it would grow with them.
      if (n.kind === "group") return SECTION_HEAD;
      const s = sizeOf(k);
      if (inTiles.tiled.has(k)) return sizes.has(k) || n.kind === "pin" ? s : { w: TILE, h: n.kind === "machine" ? typical : n.kind === "terminal" ? 58 : s.h };
      // A machine that went to sleep says less: what's under it waits a while before it moves up.
      if (n.kind !== "machine" || !settled || !sizes.has(k)) return s;
      const h = held.get(k) ?? hold(rooms.current.get(k), s.h, now);
      held.set(k, h);
      return { w: s.w, h: h.v };
    };
    const spacing = density === "compact" ? COMPACT_SPACING : SPACING;
    // A phone is one list of cards as wide as each other: no indents (the trunk runs beside them).
    // The access cards are a column of their own, left of the rest, or under it on a phone
    // (`placeAccess`): not in the tree, but in what's planned for.
    const access = arranged.roots.filter((k) => graph.nodes.get(k)?.kind === "access");
    const shared = sharedProjectEdges(graph);
    const shape: CanvasShape = { shared, fleet, ...(hosts.length && { hosts: { cards: hosts, near: (m: string) => allLinks.filter((l) => l.kind === "runs" && l.to === m).map((l) => l.from) } }), tile: (k) => tiles.has(k), direction, level, section: isSection, spacing: screen.w < 640 ? { horizontal: spacing.horizontal, vertical: { ...spacing.vertical, indent: 0 } } : spacing, access: { cards: access, near: (card) => (fleet && !hosted ? [] : allLinks.filter((l) => l.to === card).map((l) => l.from)), under: screen.w < 640 } };
    // Planning lays the canvas out many ways (~100 ms at 1000 threads): only again when something it
    // reads changed (the tree, a card's size, what matters, the room), not for every streamed record.
    const tree = access.length ? { roots: arranged.roots.filter((k) => !access.includes(k)), nodes: arranged.nodes } : arranged;
    let wraps = NO_WRAPS;
    if (wrap) {
      const parts = [direction, density ?? "", screen.w, screen.h, overview, fleet, access.map((k) => `${k} ${size(k).w}x${size(k).h}`).join(), shared.length > 0, tree.roots.join(",")];
      for (const [k, n] of tree.nodes) {
        const s = size(k);
        parts.push(`${k} ${s.w}x${s.h}${important(k) ? "!" : ""}>${n.children.join(",")}`);
      }
      const sig = parts.join("|");
      const asked = [direction, density ?? "", screen.w, overview, fleet, hosted, access.length > 0, shared.length > 0, fitKey ?? "", tidied].join("|");
      const was = planned.current;
      const room = { ...roomFor(screen.w, screen.h), overview };
      const same = was?.asked === asked;
      if (was && same && was.sig === sig) wraps = was.wraps;
      else wraps = was && same && was.settled ? keepWraps(was.wraps, tree, size, shape, room, important) : planWraps(tree, size, shape, room, important);
      const all = [...tree.nodes.keys(), ...access].every((k) => sizes.has(k) || graph.nodes.get(k)?.kind === "group");
      planned.current = { sig, asked, settled: (same && !!was?.settled) || (tree.nodes.size > 0 && all), wraps };
    }
    const sorted = (order[ROOTS] ?? []).join();
    const seat: CanvasShape["seat"] = (list, tops, gap) => {
      const was = seated.current;
      // From the start for another filter, an order from somewhere else (the default one, another
      // device's), and until everything was measured.
      const keep = was && settled && was.filter === fitKey && (was.order === sorted || was.saving === sorted);
      const seats = seatTiles(keep ? was.seats : null, list.map((t) => ({ ...t, name: nameRef.current?.(t.key) ?? t.key })), tops, gap, now, was?.tidied !== tidied);
      seated.current = { seats, gap, order: sorted, saving: was?.saving === sorted ? undefined : was?.saving, tidied, filter: fitKey };
      return swap ? swapSeats(seats, ...swap) : seats;
    };
    const laid = layoutCanvas(tree, size, { ...shape, seat }, wraps);
    rooms.current = held;
    return { ...laid, size, wraps, shape };
  }, [graph, sizeOf, sizes, direction, density, level, isSection, wrap, arranged, screen, overview, important, mattering, allLinks, fleet, hosted, hosts, tiles, inTiles, order, swap, fitKey, tidied, released]);
  // What's held goes once nothing has claimed it for a while.
  useEffect(() => {
    const due = dueAt(rooms.current.values(), fleet ? (seated.current?.seats ?? null) : null);
    if (due === null) return;
    const t = setTimeout(release, Math.max(100, due - Date.now() + 50));
    return () => clearTimeout(t);
  }, [shown, fleet]);
  const { positions } = shown;
  const shownSize = shown.size;
  const across = useCallback((parent: string) => shown.across.get(parent) ?? false, [shown]);

  useEffect(() => {
    const e = engine.current;
    if (!e) return;
    const meta = new Map<string, SceneMeta>();
    const sz = new Map<string, Size>();
    for (const n of graph.nodes.values()) {
      meta.set(n.key, { busy: n.busy, parent: n.parent });
      sz.set(n.key, shownSize(n.key));
    }
    // Only the edges the layout drew: a section's cards sit under its header, a grid row's later cards beside its first.
    const edges: SceneEdge[] = [];
    for (const x of graph.edges) {
      const points = shown.routes.get(`${x.from}>${x.to}`);
      if (points) edges.push({ ...x, dashed: false, points });
    }
    e.setScene(positions, meta, edges, sz);
    e.setLinks(links.filter((l) => positions.has(l.from) && positions.has(l.to)));
  }, [positions, graph, shownSize, shown, links]);

  // Each line's label in the gap before the access column (clear of every card), pushed apart
  // where two would meet; and where the pointer is on a line (Disconnect).
  const labels = useMemo(() => {
    const out: { key: string; text: string; state: CanvasLink["state"]; x: number; y: number }[] = [];
    for (const l of links) {
      const a = positions.get(l.from);
      const b = positions.get(l.to);
      if (!a || !b || !l.label) continue;
      const c = linkCurve(a, shownSize(l.from), b, shownSize(l.to), l.kind);
      const x = c[3].x + ACCESS_GAP / 2;
      // The point of the curve at that x (it only runs right to left: machine to access card).
      let lo = 0;
      let hi = 1;
      for (let i = 0; i < 20; i++) {
        const mid = (lo + hi) / 2;
        if (bezierAt(c, mid).x > x) lo = mid;
        else hi = mid;
      }
      out.push({ key: l.key, text: l.label, state: l.state, x, y: bezierAt(c, lo).y });
    }
    out.sort((p, q) => p.y - q.y);
    for (let i = 1; i < out.length; i++) if (Math.abs(out[i].x - out[i - 1].x) < 1 && out[i].y - out[i - 1].y < LABEL_ROW) out[i].y = out[i - 1].y + LABEL_ROW;
    return out;
  }, [links, positions, shownSize]);
  const [hover, setHover] = useState<{ key: string; t: number; k: number; asking: boolean } | null>(null);
  const hoverRef = useRef(hover);
  hoverRef.current = hover;
  useEffect(() => engine.current?.setHoverLink(hover?.key ?? null), [hover?.key]);
  // Where the Disconnect sits: the same point along its line wherever the layout moves it.
  const hoverAt = useMemo(() => {
    const l = hover && links.find((x) => x.key === hover.key);
    const a = l && positions.get(l.from);
    const b = l && positions.get(l.to);
    return l && a && b ? bezierAt(linkCurve(a, shownSize(l.from), b, shownSize(l.to)), hover.t) : null;
  }, [hover, links, positions, shownSize]);
  // A line that's gone (disconnected, the view changed) takes its button with it.
  useEffect(() => {
    if (hover && !links.some((l) => l.key === hover.key && l.cut)) setHover(null);
  }, [links, hover]);
  /** The line under the pointer that can be disconnected here (client coordinates), if any. */
  const lineAt = useCallback(
    (cx: number, cy: number): { key: string; t: number } | null => {
      const e = engine.current;
      const c = container.current;
      if (!e || !c || !onDisconnect) return null;
      const r = c.getBoundingClientRect();
      const p = toWorld(e.view, cx - r.left, cy - r.top);
      let best: { key: string; t: number; d: number } | null = null;
      for (const l of links) {
        const a = positions.get(l.from);
        const b = positions.get(l.to);
        if (!l.cut || !a || !b) continue;
        const n = nearCurve(linkCurve(a, shownSize(l.from), b, shownSize(l.to)), p);
        if (n.d * e.view.k <= LINE_REACH && (!best || n.d < best.d)) best = { key: l.key, t: n.t, d: n.d };
      }
      return best && { key: best.key, t: best.t };
    },
    [links, positions, shownSize, onDisconnect],
  );

  // How much of the canvas's bottom `keepClear` covers now, with the band that fades the canvas out
  // above it (`data-chrome-band`), at most half of it.
  const coveredBelow = useCallback(() => {
    const el = keepClear?.current;
    const c = container.current;
    if (!el || !c) return 0;
    const box = c.getBoundingClientRect();
    const top = el.getBoundingClientRect().top;
    return Math.max(0, Math.min(box.bottom - top + BAND_FADE, box.height / 2));
  }, [keepClear]);

  /**
   * Fit: everything, filling about 80 % of the room above the prompt bar, but never smaller than
   * the cards read (`READABLE`): then from the top (a phone: its first machine or status column).
   * `all` (the Fit button, `1`) frames what matters at a readable zoom; again from there, everything.
   */
  const framing = useCallback((): { v: View & { all: boolean }; w: number; h: number } | null => {
    const e = engine.current;
    if (!e) return null;
    const { w } = e.viewport;
    const h = e.viewport.h - coveredBelow();
    if (!w || h <= 0) return null;
    // A phone's waiting request puts the zoom bar at the top (`data-waiting`): frame below it.
    const top = w < 640 && container.current?.closest("[data-waiting]") ? PHONE_TOP_BAR : 0;
    // Everything if that reads, else framed from the top, keeping what matters in view (`fitTo`);
    // bigger than the screen, clear of the minimap's corner on the right.
    const v = fitTo(positions, shownSize, { ...roomFor(w, h - top), overview }, important);
    return { v: { ...v, y: v.y + top }, w, h };
  }, [positions, shownSize, coveredBelow, overview, important]);
  const fit = useCallback(
    (animate = true) => {
      const to = framing();
      if (to) engine.current?.setView({ x: to.v.x, y: to.v.y, k: to.v.k }, animate);
    },
    [framing],
  );
  // Following work moves the view only when it has to: something came to sit outside it, or
  // everything would read a good deal bigger.
  const framedStill = useRef<() => boolean>(() => false);
  useLayoutEffect(() => {
    framedStill.current = () => {
      const to = framing();
      const r = bounds(positions, shownSize);
      return !!to && !!r && !!engine.current && stillFramed(engine.current.goal, to.v, r, to.w, to.h);
    };
  });

  // Fit once, when the first layout with measured cards is in; then keep everything in view as
  // work appears, until the user moves the view themselves.
  const following = useRef(true);
  // When it was last asked to frame afresh (Fit, another filter): what changes just after is framed
  // again however well the view still shows it.
  const refit = useRef(-Infinity);
  // Another canvas view: frame it as it was left on this device (or fit it), easing there.
  const framedKey = useRef(viewKey);
  const easeIn = useRef(false);
  useLayoutEffect(() => {
    if (framedKey.current === viewKey) return;
    framedKey.current = viewKey;
    if (!fitted.current) return;
    fitted.current = false;
    following.current = true;
    easeIn.current = true;
  }, [viewKey]);
  // A new filter shows other cards: follow them again (the extent effect fits, easing).
  const fitFor = useRef(fitKey);
  useLayoutEffect(() => {
    if (fitFor.current === fitKey) return;
    fitFor.current = fitKey;
    following.current = true;
    refit.current = performance.now();
    setOverview(false);
  }, [fitKey]);
  // The tree turned: everything moves, so frame it again (the cards ease there with the view).
  const shownDirection = useRef(direction);
  // `fit`, then the open conversation's card revealed (set below, once `reveal` exists).
  const frameRef = useRef<(animate: boolean) => void>(() => {});
  useEffect(() => {
    if (shownDirection.current === direction) return;
    shownDirection.current = direction;
    following.current = true;
    setOverview(false);
    frameRef.current(true);
  }, [direction]);
  // The canvas got narrower or wider (the side panel opened or closed, the window resized): frame
  // it again, unless the view was moved by hand (then it stays where it was put).
  useEffect(() => {
    const c = container.current;
    if (!c) return;
    let width = c.getBoundingClientRect().width;
    let t: ReturnType<typeof setTimeout> | undefined;
    const shape = () => {
      const r = c.getBoundingClientRect();
      c.style.setProperty("--covered", `${coveredBelow()}px`);
      // In steps of 32 px, so a few pixels of the prompt bar growing don't lay everything out again.
      const step = (v: number) => Math.max(32, Math.round(v / 32) * 32);
      if (r.width && r.height) setScreen((s) => (s.w === step(r.width) && s.h === step(r.height - coveredBelow()) ? s : { w: step(r.width), h: step(r.height - coveredBelow()) }));
    };
    shape();
    // The prompt bar mounts (once there's a machine) and grows after the canvas: the room above it
    // changes with it. Looked for four times a second until it's there, not every frame: with no
    // machine it never comes, and a frame loop would run for as long as the canvas is open.
    const bar = new ResizeObserver(shape);
    let find: ReturnType<typeof setTimeout> | undefined;
    const attach = () => {
      const el = keepClear?.current;
      if (el) bar.observe(el);
      else find = setTimeout(attach, 250);
    };
    attach();
    const ro = new ResizeObserver(() => {
      shape();
      const now = c.getBoundingClientRect().width;
      if (Math.abs(now - width) < 24) return;
      width = now;
      clearTimeout(t);
      t = setTimeout(() => fitted.current && following.current && frameRef.current(true), 120);
    });
    ro.observe(c);
    return () => {
      ro.disconnect();
      bar.disconnect();
      clearTimeout(find);
      clearTimeout(t);
    };
    // The prompt bar's element is there for the canvas's lifetime.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The stream re-renders constantly; only a change in the overall extent refits.
  const extent = useMemo(() => {
    const r = bounds(positions, shownSize);
    return r ? [r.x, r.y, r.w, r.h].map(Math.round).join(",") : "";
  }, [positions, shownSize]);
  useEffect(() => {
    if (!extent) return;
    if (!fitted.current) {
      const e = engine.current;
      // Nothing to frame into yet (a phone's canvas can have no size as the first cards land): the
      // canvas taking its shape (`screen`) comes back here.
      if (sizes.size === 0 || !e?.viewport.w || !e.viewport.h) return;
      fitted.current = true;
      // Back where it was left on this device, if that still shows some of the canvas.
      const saved = fleeting ? null : loadView(viewKey);
      const r = bounds(positions, shownSize);
      const animate = easeIn.current;
      easeIn.current = false;
      if (saved && r && overlaps(r, saved, e.viewport)) {
        following.current = false;
        e.setView(saved, animate);
      } else frameRef.current(animate);
      return;
    }
    if (!following.current) return;
    const t = setTimeout(() => {
      if (!following.current) return;
      const force = fleeting || performance.now() - refit.current < 1000 || !planned.current?.settled;
      if (force || !framedStill.current()) frameRef.current(true);
      else if (selected && positions.has(selected)) reveal(selected);
    }, 250);
    return () => clearTimeout(t);
    // `fit` changes with every layout; the extent is what matters.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [extent, sizes.size > 0, viewKey, fitKey, screen]);
  useEffect(() => {
    const c = container.current;
    if (!c) return;
    // Only moving the view by hand stops following: a drag on the background, the wheel, the
    // pan and zoom keys. A click on a card (to open it) moves nothing.
    const stop = () => (following.current = false);
    const down = (e: PointerEvent) => !(e.target as HTMLElement | null)?.closest?.("[data-card]") && stop();
    const key = (e: KeyboardEvent) => VIEW_KEYS.has(e.key) && !(e.target as HTMLElement | null)?.closest?.("[data-card]") && stop();
    c.addEventListener("pointerdown", down);
    c.addEventListener("wheel", stop, { passive: true });
    c.addEventListener("keydown", key);
    return () => {
      c.removeEventListener("pointerdown", down);
      c.removeEventListener("wheel", stop);
      c.removeEventListener("keydown", key);
    };
  }, []);

  // The view is remembered once the user moves it (not while it follows new work).
  useEffect(() => {
    let t: ReturnType<typeof setTimeout> | undefined;
    viewChanged.current = (v) => {
      if (following.current || !fitted.current) return;
      clearTimeout(t);
      t = setTimeout(() => !fleeting && saveView(viewKey, v), 400);
    };
    return () => {
      clearTimeout(t);
      viewChanged.current = null;
    };
  }, [viewKey]);

  const focus = useCallback(
    (asked: string, k?: number, auto = false) => {
      const e = engine.current;
      const key = host?.get(asked) ?? asked;
      if (!e) return;
      const nk = k ?? Math.max(e.view.k, 0.85);
      const p = positions.get(key);
      if (!p) return;
      // Asked for (a card shown from ⌘K, the keyboard): the view is the person's now. `auto` (a
      // panel opening reveals its card) leaves the canvas following its work.
      if (!auto) following.current = false;
      const s = shownSize(key);
      const { w } = e.viewport;
      const h = e.viewport.h - coveredBelow();
      // Keep tall cards' tops in view, below the canvas toolbar.
      const cy = s.h * nk > h - 96 ? p.y + (h / 2 - 64) / nk : p.y + s.h / 2;
      e.setView({ k: nk, x: w / 2 - (p.x + s.w / 2) * nk, y: h / 2 - cy * nk }, true);
    },
    [positions, shownSize, coveredBelow, host],
  );

  const reveal = useCallback(
    (asked: string) => {
      const e = engine.current;
      const key = host?.get(asked) ?? asked;
      const p = positions.get(key);
      if (!e || !p) return;
      // Where the view is going, not where an easing has got to: a reveal right after a refit
      // judges the frame the refit is heading for.
      const { x, y, k } = e.goal;
      const { w } = e.viewport;
      const h = e.viewport.h - coveredBelow();
      // The card and what's waiting beside it (its request cards) all in view, above the prompt bar.
      const r = bounds(positions, shownSize, [key, ...(graph.nodes.get(key)?.children.filter((c) => graph.nodes.get(c)?.kind === "request") ?? [])]) ?? { x: p.x, y: p.y, ...shownSize(key) };
      const inView = r.x * k + x >= 0 && r.y * k + y >= 0 && (r.x + r.w) * k + x <= w && (r.y + r.h) * k + y <= h;
      if (!inView) focus(key, k, true);
    },
    [positions, shownSize, focus, coveredBelow, graph, host],
  );

  // Framing by itself (following new work, the panel changing the canvas's width) keeps the open
  // conversation's card in view too: a refit that lands after the panel revealed it must not put
  // it back under the prompt bar. A layout effect, so it's set before the effects above frame the
  // first layout.
  useLayoutEffect(() => {
    frameRef.current = (animate: boolean) => {
      fit(animate);
      if (selected && positions.has(selected)) reveal(selected);
    };
  });

  useImperativeHandle(ref, () => ({ focus, reveal, fit: () => fit(true) }), [focus, reveal, fit]);

  /**
   * The Fit button and `1`: fit (following the work again, so cards that grow or arrive stay
   * framed). If that couldn't show everything, pressing again lays the canvas out for everything
   * at once and frames it (`overview`); again, back. When everything shows, it only refits.
   */
  const pressFit = useCallback(() => {
    following.current = true;
    refit.current = performance.now();
    tidyUp();
    const e = engine.current;
    const r = bounds(positions, shownSize);
    if (!e || !r) return;
    const room = roomFor(e.viewport.w, e.viewport.h - coveredBelow());
    const there = (v: View) => Math.abs(e.goal.k - v.k) < 0.01 && Math.abs(e.goal.x - v.x) < 2;
    if (!overview && fitPlan(positions, shownSize, room, important).all) return fit(true);
    // Not framed yet (moved by hand): the first press frames; only a second changes the layout.
    if (!there(fitTo(positions, shownSize, { ...room, overview }, important))) return fit(true);
    setOverview((o) => !o);
  }, [positions, shownSize, coveredBelow, overview, important, fit]);
  // The overview turned on or off: frame the new layout.
  const shownOverview = useRef(overview);
  useEffect(() => {
    if (shownOverview.current === overview) return;
    shownOverview.current = overview;
    frameRef.current(true);
  });

  // The layout-quality checker (`scripts/canvas-check.mjs`) reads the laid-out canvas through this,
  // only when it asked for it before the page loaded: nothing is attached otherwise.
  useEffect(() => {
    const c = container.current as (HTMLDivElement & { __canvasCheck?: () => unknown }) | null;
    if (!c || !(globalThis as { __ROLL_CANVAS_CHECK?: boolean }).__ROLL_CANVAS_CHECK) return;
    c.__canvasCheck = () => {
      const e = engine.current;
      const covered = coveredBelow();
      const room = e ? { ...roomFor(e.viewport.w, e.viewport.h - covered), overview } : null;
      const levels: Record<string, Level> = {};
      const sections: string[] = [];
      const nodes = [...graph.nodes.values()].map((n) => {
        const p = positions.get(n.key);
        const s = shownSize(n.key);
        const l = shown.shape.level(n.key);
        if (l) levels[n.key] = l;
        if (shown.shape.section?.(n.key)) sections.push(n.key);
        return { key: n.key, kind: n.kind, parent: n.parent, busy: n.busy, important: important(n.key), x: p?.x ?? null, y: p?.y ?? null, w: s.w, h: s.h };
      });
      return {
        view: e?.view,
        goal: e?.goal,
        viewport: e?.viewport,
        covered,
        room,
        overview,
        following: following.current,
        wraps: shown.wraps,
        plan: room ? fitPlan(positions, shownSize, room, important) : null,
        nodes,
        edges: [...shown.routes.keys()],
        // What the planner was given, to replay it without a browser.
        input: {
          tree: { roots: arranged.roots.filter((k) => graph.nodes.get(k)?.kind !== "access"), nodes: Object.fromEntries([...arranged.nodes].map(([k, n]) => [k, n.children])) },
          sizes: Object.fromEntries(nodes.map((n) => [n.key, { w: n.w, h: n.h }])),
          direction: shown.shape.direction,
          levels,
          sections,
          spacing: shown.shape.spacing,
          access: { cards: shown.shape.access?.cards ?? [], near: Object.fromEntries((shown.shape.access?.cards ?? []).map((k) => [k, shown.shape.access!.near(k)])), under: shown.shape.access?.under },
          shared: shown.shape.shared,
          fleet: shown.shape.fleet,
          screen,
          important: nodes.filter((n) => n.important).map((n) => n.key),
        },
      };
    };
  });

  // A card's siblings in the order shown. A fleet's tile moves among the tiles, in the order they
  // read in; `others`: the rest of the roots, which it doesn't.
  const siblingsOf = useCallback(
    (key: string): { parent: string; list: string[]; others: string[] } => {
      const parent = graph.nodes.get(key)?.parent ?? ROOTS;
      if (parent !== ROOTS) return { parent, list: [...(arranged.nodes.get(parent)?.children ?? [])], others: [] };
      const reading = fleet && seated.current ? readingOrder(seated.current.seats, seated.current.gap) : [];
      const tile = new Set(reading);
      // A machine beside its projects goes where they go.
      if (hosts.includes(key)) return { parent, list: [key], others: arranged.roots.filter((k) => k !== key) };
      const rest = arranged.roots.filter((k) => !tile.has(k));
      return tile.has(key) ? { parent, list: reading, others: rest } : { parent, list: rest, others: reading };
    },
    [graph, arranged, fleet, hosts, shown],
  );
  /** A tile and the one whose seat it takes trade places; the order that reads as that is the view's. */
  const trade = useCallback(
    (key: string, other: string) => {
      const was = seated.current;
      if (!was) return;
      const seats = swapSeats(was.seats, key, other);
      const next = withOrder(order, ROOTS, [...siblingsOf(key).others, ...readingOrder(seats, was.gap)]);
      seated.current = { ...was, seats, saving: next[ROOTS].join() };
      setOrder(next);
    },
    [order, setOrder, siblingsOf],
  );

  // Dragging a card by its handle ([data-drag]) moves it among its siblings: they make room as it
  // passes them and it drops into the gap. Buttons and fields inside keep their clicks.
  const drag = useRef<{
    key: string;
    id: number;
    start: Point;
    from: Point;
    moved: boolean;
    el: HTMLElement;
    parent: string;
    list: string[];
    others: string[];
    rects: Map<string, Rect>;
    /** The siblings sit side by side (measured on x), else one under another (on y), or fill a grid. */
    across: boolean | "grid";
  } | null>(null);
  // Dragging a launch handle out of a card: where it started, and the ghost line drawn meanwhile.
  const launch = useRef<{ source: string; id: number; start: Point; from: Point; moved: boolean } | null>(null);
  const [ghost, setGhost] = useState<{ source: string; from: Point; to: Point; over: boolean } | null>(null);
  // Dragging a machine's port (`data-connect`) toward an access card: the line follows the pointer.
  const wire = useRef<{ machine: string; id: number; start: Point; from: Point; moved: boolean } | null>(null);
  const [wireGhost, setWireGhost] = useState<{ from: Point; to: Point; over: string | null; name: string | null } | null>(null);
  useEffect(() => {
    if (!ghost && !wireGhost) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      launch.current = null;
      wire.current = null;
      setGhost(null);
      setWireGhost(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [ghost, wireGhost]);
  const onPointerDown = (ev: React.PointerEvent) => {
    const e = engine.current;
    if (!e || ev.button !== 0) return;
    const t = ev.target as HTMLElement;
    // A machine's port: a drag from it draws a line to the access card it's let go on.
    const port = onConnect ? t.closest<HTMLElement>("[data-connect]") : null;
    if (port?.dataset.connect) {
      const r = container.current!.getBoundingClientRect();
      const h = port.getBoundingClientRect();
      wire.current = { machine: port.dataset.connect, id: ev.pointerId, start: { x: ev.clientX, y: ev.clientY }, from: { x: h.left + h.width / 2 - r.left, y: h.top + h.height / 2 - r.top }, moved: false };
      ev.preventDefault();
      return;
    }
    // A launch handle: a drag from it draws a line to where a new agent (or a fork) would start.
    const handle = onLaunch ? t.closest<HTMLElement>("[data-launch]") : null;
    if (handle?.dataset.launch) {
      const r = container.current!.getBoundingClientRect();
      const h = handle.getBoundingClientRect();
      launch.current = { source: handle.dataset.launch, id: ev.pointerId, start: { x: ev.clientX, y: ev.clientY }, from: { x: h.left + h.width / 2 - r.left, y: h.top + h.height / 2 - r.top }, moved: false };
      return;
    }
    if (!t.closest("[data-drag]") || t.closest("button, a, input, textarea, select, [data-nodrag]")) return;
    const card = t.closest<HTMLElement>("[data-card]");
    const key = card?.dataset.key;
    const from = key && e.positionOf(key);
    if (!key || !from) return;
    const r = container.current!.getBoundingClientRect();
    const { parent, list, others } = siblingsOf(key);
    // Where the siblings are as the drag starts: the gap moves, what it's measured against doesn't.
    const rects = new Map(list.map((k) => [k, { ...(positions.get(k) ?? { x: 0, y: 0 }), ...shownSize(k) }]));
    drag.current = { key, id: ev.pointerId, start: toWorld(e.view, ev.clientX - r.left, ev.clientY - r.top), from, moved: false, el: card!, parent, list, others, rects, across: across(parent) };
  };
  const litOf = useRef<string | undefined>(undefined);
  const onPointerMove = (ev: React.PointerEvent) => {
    const w = wire.current;
    if (w && w.id === ev.pointerId) {
      if (!w.moved && Math.hypot(ev.clientX - w.start.x, ev.clientY - w.start.y) < 4) return;
      if (!w.moved) container.current!.setPointerCapture?.(ev.pointerId);
      w.moved = true;
      const r = container.current!.getBoundingClientRect();
      const card = accessAt(ev.clientX, ev.clientY);
      setWireGhost({ from: w.from, to: { x: ev.clientX - r.left, y: ev.clientY - r.top }, over: card?.dataset.key ?? null, name: card?.querySelector("[data-title]")?.textContent ?? null });
      return;
    }
    const over = ev.pointerType !== "touch" && !drag.current ? (ev.target as HTMLElement).closest?.<HTMLElement>("[data-card]")?.dataset.key : undefined;
    if (litOf.current !== over) {
      litOf.current = over;
      engine.current?.setLitLinks(over ? linesOf(over) : NO_KEYS);
    }
    if (over && fleet) setPointed(over);
    else if (pointed?.startsWith("a:")) setPointed(null);
    // A line under the pointer shows its Disconnect (nothing while dragging, or over a card).
    if (!drag.current && !launch.current && onDisconnect && ev.pointerType !== "touch") {
      const t = ev.target as HTMLElement;
      if (!t.closest?.("[data-link-tools]")) {
        const hit = t.closest?.("[data-card], [data-zoom-bar], [data-minimap]") ? null : lineAt(ev.clientX, ev.clientY);
        const cur = hoverRef.current;
        if (!hit) {
          if (cur && !cur.asking) setHover(null);
        } else if (cur?.key !== hit.key) setHover({ ...hit, k: engine.current?.view.k ?? 1, asking: false });
      }
    }
    const l = launch.current;
    if (l && l.id === ev.pointerId) {
      if (!l.moved && Math.hypot(ev.clientX - l.start.x, ev.clientY - l.start.y) < 6) return;
      // Capture once it's a drag, so the handle's click still works.
      if (!l.moved) container.current!.setPointerCapture?.(ev.pointerId);
      l.moved = true;
      const r = container.current!.getBoundingClientRect();
      setGhost({ source: l.source, from: l.from, to: { x: ev.clientX - r.left, y: ev.clientY - r.top }, over: overCard(ev.clientX, ev.clientY) });
      return;
    }
    const d = drag.current;
    const e = engine.current;
    if (!d || !e || d.id !== ev.pointerId) return;
    const r = container.current!.getBoundingClientRect();
    const p = toWorld(e.view, ev.clientX - r.left, ev.clientY - r.top);
    const dx = p.x - d.start.x;
    const dy = p.y - d.start.y;
    if (!d.moved && Math.hypot(dx, dy) * e.view.k < 4) return;
    // Capture only once it's a drag, so a plain click still reaches the card.
    if (!d.moved) d.el.setPointerCapture(ev.pointerId);
    d.moved = true;
    const at = { x: d.from.x + dx, y: d.from.y + dy };
    e.setDrag(d.key, at);
    if (d.list.length < 2) return;
    const s = shownSize(d.key);
    const to = dropIndex(d.list, d.key, { x: at.x + s.w / 2, y: at.y + s.h / 2 }, d.rects, d.across);
    if (tiles.has(d.key)) return setPreview((cur) => (d.list[to] === d.key ? null : cur?.swap?.[1] === d.list[to] ? cur : { parent: d.parent, list: d.list, swap: [d.key, d.list[to]] }));
    const list = moveTo(d.list, d.key, to);
    setPreview((cur) => (cur && cur.parent === d.parent && cur.list.join() === list.join() ? cur : { parent: d.parent, list }));
  };
  const onPointerUp = (ev: React.PointerEvent) => {
    const w = wire.current;
    if (w && w.id === ev.pointerId) {
      wire.current = null;
      setWireGhost(null);
      if (!w.moved) return;
      swallowClick();
      const card = ev.type === "pointercancel" ? null : accessAt(ev.clientX, ev.clientY);
      if (card?.dataset.key) onConnect?.(w.machine, card.dataset.key);
      return;
    }
    const l = launch.current;
    if (l && l.id === ev.pointerId) {
      launch.current = null;
      setGhost(null);
      if (!l.moved) return;
      swallowClick();
      // Dropped on a card (or the drag was cancelled): nothing starts.
      if (ev.type === "pointercancel" || overCard(ev.clientX, ev.clientY)) return;
      onLaunch?.(l.source, { x: ev.clientX, y: ev.clientY });
      return;
    }
    const d = drag.current;
    const e = engine.current;
    if (!d || !e || d.id !== ev.pointerId) return;
    drag.current = null;
    if (!d.moved) return;
    e.setDrag(d.key, null);
    if (preview?.swap) trade(...preview.swap);
    else if (preview && preview.list.join() !== d.list.join()) setOrder(withOrder(order, preview.parent, [...preview.list, ...d.others]));
    setPreview(null);
    // The drag ends in a click on the card; swallow it.
    const swallow = (c: MouseEvent) => {
      c.stopPropagation();
      c.preventDefault();
    };
    window.addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
  };

  /** ⌥↑ / ⌥↓ (⌥← / ⌥→ for siblings side by side) on a focused card. */
  const nudge = useCallback(
    (key: string, by: number) => {
      const { parent, list, others } = siblingsOf(key);
      const i = list.indexOf(key);
      if (i < 0 || i + by < 0 || i + by >= list.length) return;
      if (tiles.has(key)) return trade(key, list[i + by]);
      setOrder(withOrder(order, parent, [...moveTo(list, key, i + by), ...others]));
    },
    [siblingsOf, order, setOrder, tiles, trade],
  );

  const tidy = () => setOrder({});

  // ── moving between cards from the keyboard ──

  const slotOf = useCallback((key: string) => world.current?.querySelector<HTMLElement>(`[data-card][data-key="${CSS.escape(key)}"]`) ?? null, []);

  // One tab stop for the canvas (WAI-ARIA's roving tabindex): the card last focused, else the
  // first in reading order. Tab goes on into that card's own controls, then out of the canvas; the
  // arrows go from card to card. Every other card's controls are out of the tab order (they took
  // 39 Tabs before the first conversation).
  const [current, setCurrent] = useState<string | null>(null);
  const entry = useMemo(() => {
    if (current && positions.has(current)) return current;
    let best: string | null = null;
    for (const [k, p] of positions) {
      const b = best ? positions.get(best)! : null;
      if (!b || p.y < b.y - 0.5 || (Math.abs(p.y - b.y) <= 0.5 && p.x < b.x)) best = k;
    }
    return best;
  }, [current, positions]);
  useLayoutEffect(() => {
    const root = world.current;
    if (!root) return;
    const apply = (slots: Iterable<HTMLElement>) => {
      for (const slot of slots) rove(slot, slot.dataset.key === entry && !slot.hasAttribute("data-leaving"));
    };
    apply(root.querySelectorAll<HTMLElement>("[data-card]"));
    // Cards come and go and render their insides on their own (a request's answers, a terminal,
    // streamed text): keep up with the ones that changed, not every card on each mutation.
    let frame = 0;
    const dirty = new Set<HTMLElement>();
    const seen = new MutationObserver((records) => {
      for (const r of records) {
        const slot = (r.target as Element).closest?.<HTMLElement>("[data-card]");
        if (slot) dirty.add(slot);
        else for (const n of r.addedNodes) if (n instanceof HTMLElement && n.matches("[data-card]")) dirty.add(n);
      }
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        apply(dirty);
        dirty.clear();
      });
    });
    seen.observe(root, { childList: true, subtree: true });
    return () => {
      seen.disconnect();
      cancelAnimationFrame(frame);
    };
  }, [entry]);
  /** The card a focused element is the card itself of (not a control inside it). */
  const cardAt = useCallback((el: HTMLElement | null) => {
    const slot = el?.closest<HTMLElement>("[data-card]");
    return slot && world.current?.contains(slot) && (el === slot || el === focusTarget(slot)) ? slot : null;
  }, []);
  const goTo = useCallback(
    (key: string, answer = false) => {
      const slot = slotOf(key);
      if (!slot) return;
      (answer ? (slot.querySelector<HTMLElement>(ANSWER) ?? focusTarget(slot)) : focusTarget(slot)).focus({ preventScroll: true });
      reveal(key);
    },
    [slotOf, reveal],
  );
  /** Space: the request waiting on this card, else the next one waiting anywhere (in reading order, round again). */
  const requestFrom = useCallback(
    (key: string): string | null => {
      const own = graph.nodes.get(key)?.children.find((c) => graph.nodes.get(c)?.kind === "request");
      if (own) return own;
      const reading: string[] = [];
      const walk = (k: string) => {
        reading.push(k);
        for (const c of arranged.nodes.get(k)?.children ?? []) walk(c);
      };
      arranged.roots.forEach(walk);
      const requests = reading.filter((k) => graph.nodes.get(k)?.kind === "request" && k !== key);
      const at = reading.indexOf(key);
      return requests.find((k) => reading.indexOf(k) > at) ?? requests[0] ?? null;
    },
    [graph, arranged],
  );
  // Every request on the canvas in reading order: the toolbar's "next waiting on you" walks them.
  const waiting = useMemo(() => {
    const out: string[] = [];
    const walk = (k: string) => {
      if (graph.nodes.get(k)?.kind === "request") out.push(k);
      for (const c of arranged.nodes.get(k)?.children ?? []) walk(c);
    };
    arranged.roots.forEach(walk);
    return out;
  }, [graph, arranged]);
  const lastWaiting = useRef<string | null>(null);
  const nextWaiting = useCallback(() => {
    if (!waiting.length) return;
    const at = lastWaiting.current ? waiting.indexOf(lastWaiting.current) : -1;
    const to = waiting[(at + 1) % waiting.length];
    lastWaiting.current = to;
    following.current = false;
    goTo(to, true);
  }, [waiting, goTo]);
  useEffect(() => {
    if (!active) return;
    // Before the card's own Space (which would open it) and the engine's space-to-pan.
    const onSpace = (ev: KeyboardEvent) => {
      if (ev.key !== " " || ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey) return;
      const slot = cardAt(ev.target as HTMLElement | null);
      const to = slot && requestFrom(slot.dataset.key!);
      if (!to) return;
      ev.preventDefault();
      ev.stopPropagation();
      goTo(to, true);
    };
    window.addEventListener("keydown", onSpace, true);
    return () => window.removeEventListener("keydown", onSpace, true);
  }, [active, cardAt, requestFrom, goTo]);

  // Keyboard, when nothing editable has focus.
  useEffect(() => {
    const onKey = (ev: KeyboardEvent) => {
      const e = engine.current;
      const el = ev.target as HTMLElement | null;
      if (!e || !active || ev.metaKey || ev.ctrlKey) return;
      if (ev.altKey) {
        const key = el?.closest<HTMLElement>("[data-card]")?.dataset.key;
        // Along the axis its siblings are laid out on.
        const [back, on] = key && across(siblingsOf(key).parent) === true ? ["ArrowLeft", "ArrowRight"] : ["ArrowUp", "ArrowDown"];
        if (key && (ev.key === back || ev.key === on)) {
          ev.preventDefault();
          nudge(key, ev.key === back ? -1 : 1);
        }
        return;
      }
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.closest("[role=dialog], [role=menu], [role=listbox], .xterm"))) return;
      // On a card: the arrows go to the next card that way, Enter opens it.
      const slot = cardAt(el);
      if (slot && !ev.shiftKey) {
        const key = slot.dataset.key!;
        const arrow = ARROWS[ev.key];
        if (arrow) {
          ev.preventDefault();
          const rects = new Map<string, Rect>();
          for (const [k, p] of positions) rects.set(k, { ...p, ...shownSize(k) });
          const to = nextCard(rects, key, arrow);
          if (to) goTo(to);
          return;
        }
        if (ev.key === "Enter" && el === slot) {
          ev.preventDefault();
          if (!onOpen?.(key)) slot.querySelector<HTMLElement>(FOCUSABLE)?.focus();
          return;
        }
      }
      const step = 80;
      switch (ev.key) {
        case "+":
        case "=":
          e.zoomBy(1.25);
          break;
        case "-":
        case "_":
          e.zoomBy(0.8);
          break;
        case "0":
          e.zoomBy(1 / e.view.k);
          break;
        case "1":
        case "!":
          pressFit();
          break;
        case "ArrowLeft":
          e.panBy(step, 0, true);
          break;
        case "ArrowRight":
          e.panBy(-step, 0, true);
          break;
        case "ArrowUp":
          e.panBy(0, step, true);
          break;
        case "ArrowDown":
          e.panBy(0, -step, true);
          break;
        case "D":
          if (!onDirection) return;
          onDirection(direction === "vertical" ? "horizontal" : "vertical");
          break;
        case "Escape":
          onEscape?.();
          return;
        default:
          return;
      }
      ev.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [pressFit, onEscape, active, nudge, direction, onDirection, across, siblingsOf, cardAt, positions, shownSize, goTo, onOpen]);

  const arrangedByUser = Object.keys(order).length > 0;

  // Many cards arriving at once (a filter cleared, 200 threads unfolded, the first load) mount a
  // few frames apart, STAGE at a time in the graph's order: 200 at once were one ~150 ms task of
  // style, layout and paint. Their edges join them as they're placed.
  const mounted = useRef<ReadonlySet<string>>(new Set());
  // Cards that arrived with many others: they mount still (no rise, no fade in), so a hundred
  // entrances at once don't repaint the canvas for their whole length.
  const still = useRef(new Set<string>());
  const staging = useRef(false);
  // Many leaving at once (a filter's first key): they go without their exit, read by each as it leaves.
  const massExit = useRef(false);
  const [, nextStage] = useReducer((n: number) => n + 1, 0);
  const all = [...graph.nodes.values()];
  const arriving = all.filter((n) => !mounted.current.has(n.key)).length;
  let leaving = 0;
  for (const k of mounted.current) if (!graph.nodes.has(k)) leaving++;
  massExit.current = leaving > STAGE;
  let fresh = 0;
  const staged = all.filter((n) => mounted.current.has(n.key) || fresh++ < STAGE);
  // One element per node (the graph keeps a node that didn't change): its slot doesn't render again.
  const cards = useMemo(() => new WeakMap<GraphNode, ReactNode>(), [render]);
  const cardOf = (n: GraphNode) => {
    if (!cards.has(n)) cards.set(n, render(n));
    return cards.get(n);
  };
  if (arriving > STAGE || staging.current) for (const n of staged) if (!mounted.current.has(n.key)) still.current.add(n.key);
  useLayoutEffect(() => {
    mounted.current = new Set(staged.map((n) => n.key));
    staging.current = staged.length < all.length;
    for (const k of still.current) if (!graph.nodes.has(k)) still.current.delete(k);
    if (staged.length === all.length) return;
    const id = requestAnimationFrame(nextStage);
    return () => cancelAnimationFrame(id);
  });

  // A section's header row spans its cards (`--section-w`), and in the overview a grid's pills share
  // their column's width (`--cell-w`): set on the slots, so no card renders again for it.
  useLayoutEffect(() => {
    const root = world.current;
    if (!root) return;
    for (const slot of root.querySelectorAll<HTMLElement>("[data-card]")) {
      const v = shown.widths.get(slot.dataset.key!);
      const f = shown.frames.get(slot.dataset.key!);
      slot.toggleAttribute("data-framed", !!f);
      if (f) {
        slot.style.setProperty("--frame-w", `${f.w}px`);
        slot.style.setProperty("--frame-h", `${f.h}px`);
      }
      const text = v === undefined ? "" : `${Math.round(v)}px`;
      if (slot.style.getPropertyValue("--section-w") === text) continue;
      if (text) slot.style.setProperty("--section-w", text);
      else slot.style.removeProperty("--section-w");
    }
  }, [shown, staged.length]);

  // Pointing at a model access card in a fleet: the machines on it stay lit, the rest step back (a
  // line to each would cover them).
  useLayoutEffect(() => {
    const root = world.current;
    if (!root) return;
    const lit = fleet && pointed && graph.nodes.get(pointed)?.kind === "access" ? new Set([pointed, ...allLinks.filter((l) => l.to === pointed).flatMap((l) => [l.from, ...allLinks.filter((r) => r.kind === "runs" && r.to === l.from).map((r) => r.from)])]) : null;
    for (const slot of root.querySelectorAll<HTMLElement>("[data-card]")) slot.toggleAttribute("data-aside", !!lit && !lit.has(rootOf(slot.dataset.key!)));
  }, [fleet, pointed, allLinks, graph, rootOf, staged.length]);

  return (
    <div
      ref={container}
      className="relative h-full w-full touch-none overflow-clip overscroll-none bg-canvas text-fg select-none"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      onPointerLeave={() => {
        litOf.current = undefined;
        engine.current?.setLitLinks(NO_KEYS);
        if (!hoverRef.current?.asking) setPointed(null);
        if (hoverRef.current && !hoverRef.current.asking) setHover(null);
      }}
      onWheel={() => hoverRef.current && setHover(null)}
      aria-label="Agents canvas"
      role="application"
      data-connecting={wireGhost ? "" : undefined}
      data-direction={direction}
      data-density={density ?? "comfortable"}
      data-phone={screen.w < 640 || undefined}
      data-fleet={fleet || undefined}
    >
      <canvas ref={canvas} aria-hidden className="pointer-events-none absolute inset-0" />
      <div
        ref={world}
        className="absolute top-0 left-0 origin-top-left"
        style={{ willChange: "transform" }}
        onFocus={(e) => {
          const k = (e.target as HTMLElement).closest<HTMLElement>("[data-card]")?.dataset.key;
          if (k && k !== current) setCurrent(k);
        }}
      >
        {/* A card that leaves the graph fades and shrinks where it was before it unmounts (it was gone in a frame).
            The engine places cards, not motion's layout: with `presenceAffectsLayout` (the default) every
            render gave every card a new presence context, so each streamed record rendered all of them. */}
        {/* What each connection carries, in the gap before the access column. */}
        {labels.map((l) => (
          <span
            key={l.key}
            aria-hidden
            data-link-label
            className={`pointer-events-none absolute top-0 left-0 rounded-md border bg-canvas px-1.5 font-mono text-[11px] leading-[18px] whitespace-nowrap ${l.state === "failed" ? "border-danger/40 text-danger" : l.state === "on" ? "border-line-2 text-muted" : "border-accent/30 text-accent"} ${l.state === "pending" || l.state === "leaving" ? "shimmer" : ""}`}
            style={{ transform: `translate(${l.x}px, ${l.y}px) translate(-50%, -50%)` }}
          >
            {l.text}
          </span>
        ))}
        {hover && hoverAt && (
          <LinkTools
            key={hover.key}
            at={hoverAt}
            k={hover.k}
            asking={hover.asking ? (links.find((l) => l.key === hover.key)?.cut ?? null) : null}
            detail={links.find((l) => l.key === hover.key)?.detail}
            onAsk={() => setHover((h) => h && { ...h, asking: true })}
            onKeep={() => setHover(null)}
            onDisconnect={() => {
              const key = hover.key;
              setHover(null);
              onDisconnect?.(key);
            }}
          />
        )}
        <FleetContext.Provider value={inTiles}>
        <AnimatePresence initial={false} presenceAffectsLayout={false}>
          {staged.map((n) => (
            <CardSlot key={n.key} nodeKey={n.key} kind={n.kind} tiled={inTiles.tiled.has(n.key)} engine={engine} still={still.current.has(n.key)} massExit={massExit} selected={n.key === selected || !!highlighted?.includes(n.key)}>
              {cardOf(n)}
            </CardSlot>
          ))}
        </AnimatePresence>
        </FleetContext.Provider>
      </div>
      {/* The canvas ends above the prompt bar: under it and the zoom bar (and a phone's waiting
          request) it fades into its own colour, so nothing reads in the gaps between them. It
          takes presses there, so a hidden card can't be opened; a drag on it still pans. */}
      <div data-chrome-band data-fade={BAND_FADE} aria-hidden className="absolute inset-x-0 bottom-0 h-(--covered) bg-[linear-gradient(to_bottom,transparent,var(--canvas)_24px)]" />
      {overlay}
      {ghost && <LaunchGhost {...ghost} />}
      {wireGhost && <WireGhost {...wireGhost} />}
      <Minimap ref={minimap} positions={positions} sizeOf={shownSize} nodes={graph.nodes} engine={engine} framed={following} />
      {/* At the top while a phone's waiting request sits at the bottom (`data-waiting` above), so both can be reached. */}
      {/* Beside open settings the canvas can be narrower than its bar: the percentage goes, then the word "Add", by the canvas's own width. */}
      <div className="@container/zoom pointer-events-none absolute inset-x-3 bottom-3 flex justify-end [[data-waiting]_&]:top-3 [[data-waiting]_&]:bottom-auto">
      <div ref={zoomBar} data-zoom-bar className="chrome-in pointer-events-auto flex shrink-0 items-center gap-0.5 rounded-[10px] p-0.5 text-muted shadow-pop inset-shadow-highlight glass">
        {tools && (
          <>
            {tools}
            <span aria-hidden className="mx-0.5 h-4 w-px bg-line-2" />
          </>
        )}
        <ToolButton label="Zoom out (−)" onClick={() => engine.current?.zoomBy(0.8)}>
          <Minus className="size-3.5" />
        </ToolButton>
        <button
          onClick={() => engine.current?.zoomBy(1 / (engine.current?.view.k ?? 1))}
          className="h-7 w-12 rounded-md text-center font-mono text-[11px] tabular-nums @max-[300px]/zoom:hidden transition-colors duration-150 hover:bg-panel-2 hover:text-fg"
          title="Zoom to 100% (0)"
        >
          <span ref={zoomText} />
        </button>
        <ToolButton label="Zoom in (+)" onClick={() => engine.current?.zoomBy(1.25)}>
          <Plus className="size-3.5" />
        </ToolButton>
        {waiting.length > 0 && (
          <button
            onClick={nextWaiting}
            title={`Next waiting on you (${waiting.length})`}
            aria-label={`Next waiting on you, ${waiting.length} in all`}
            className="flex h-7 items-center gap-1 rounded-md px-1.5 font-mono text-[11px] text-accent tabular-nums transition-colors duration-150 hover:bg-accent/10"
          >
            <CircleDot className="size-3.5 stroke-[1.75]" />
            {waiting.length}
          </button>
        )}
        <ToolButton label="Fit (1); again for everything" onClick={pressFit}>
          <Maximize className="size-3.5" />
        </ToolButton>
        {onDirection && (
          <ToolButton
            label="Top-down (⇧D)"
            onClick={() => onDirection(direction === "vertical" ? "horizontal" : "vertical")}
            pressed={direction === "vertical"}
          >
            {direction === "vertical" ? <ArrowDownFromLine className="size-3.5" /> : <ArrowRightFromLine className="size-3.5" />}
          </ToolButton>
        )}
        {arrangedByUser && (
          <ToolButton label="Back to the default order" onClick={tidy}>
            <ListRestart className="size-3.5" />
          </ToolButton>
        )}
      </div>
      </div>
    </div>
  );
}));

/** How wide a fleet's tile is. */
const TILE = 272;
const NO_KEYS: ReadonlySet<string> = new Set();
/** A machine with more projects than this keeps its tree in a fleet: stacked, it'd be a column of its own. */
const TILE_PROJECTS = 3;

const ARROWS: Partial<Record<string, Arrow>> = { ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down" };
/** What a card's answer is: a question's options, else its primary button (Approve, Implement). */
const ANSWER = "[role=radio], [role=checkbox], [data-answer]:not([disabled])";
const FOCUSABLE = "button:not([disabled]), [href], input, textarea, select, [tabindex='0']";

/** What takes focus for a card: the button that opens it (a thread's, nodes.tsx), else its slot. */
function focusTarget(slot: HTMLElement): HTMLElement {
  return slot.querySelector<HTMLElement>("[data-card-open]") ?? slot;
}

const TABBABLE = "a[href], button, input, select, textarea, [tabindex]";

/**
 * A card in or out of the tab order: the one the canvas's tab stop is on keeps its card at 0 and
 * its controls as they are; any other is -1 throughout (the original tabindex is kept in
 * `data-roving` to put back).
 */
function rove(slot: HTMLElement, on: boolean) {
  const target = focusTarget(slot);
  const want = on ? "0" : "-1";
  if (target.getAttribute("tabindex") !== want) target.setAttribute("tabindex", want);
  if (target !== slot && slot.getAttribute("tabindex") !== "-1") slot.setAttribute("tabindex", "-1");
  for (const el of slot.querySelectorAll<HTMLElement>(TABBABLE)) {
    if (el === target) continue;
    if (on) {
      if (!el.hasAttribute("data-roving")) continue;
      const was = el.getAttribute("data-roving");
      if (was) el.setAttribute("tabindex", was);
      else el.removeAttribute("tabindex");
      el.removeAttribute("data-roving");
    } else if (!el.hasAttribute("data-roving")) {
      el.setAttribute("data-roving", el.getAttribute("tabindex") ?? "");
      el.setAttribute("tabindex", "-1");
    }
  }
}

/** Whether a point (client coordinates) is on a card. */
function overCard(x: number, y: number): boolean {
  return !!document.elementFromPoint?.(x, y)?.closest("[data-card]");
}

/** The click a drag ends in, swallowed. */
function swallowClick() {
  const swallow = (c: MouseEvent) => {
    c.stopPropagation();
    c.preventDefault();
  };
  window.addEventListener("click", swallow, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", swallow, { capture: true }), 0);
}

/**
 * The line from a launch handle to the pointer, calm: a dashed accent line, a dot where it would
 * start, and what letting go does. Over a card it fades (nothing starts there).
 */
function LaunchGhost({ source, from, to, over }: { source: string; from: Point; to: Point; over: boolean }) {
  const label = over ? "Drop on empty canvas" : source.startsWith("t:") ? "Fork here" : "New agent here";
  return (
    <>
      <svg aria-hidden className="fade-in pointer-events-none absolute inset-0 z-20 h-full w-full">
        <line x1={from.x} y1={from.y} x2={to.x} y2={to.y} stroke="var(--accent)" strokeOpacity={over ? 0.25 : 0.7} strokeWidth={1.5} strokeDasharray="4 5" strokeLinecap="round" />
        <circle cx={from.x} cy={from.y} r={3} fill="var(--accent)" fillOpacity={over ? 0.3 : 0.9} />
        <circle cx={to.x} cy={to.y} r={6} fill="var(--accent)" fillOpacity={over ? 0.05 : 0.15} stroke="var(--accent)" strokeOpacity={over ? 0.3 : 0.8} />
      </svg>
      <div
        role="status"
        className={`pointer-events-none absolute z-20 rounded-md px-2 py-1 text-[11.5px] whitespace-nowrap shadow-pop glass ${over ? "text-subtle" : "text-fg"}`}
        style={{ left: to.x + 14, top: to.y + 12 }}
      >
        {label}
      </div>
    </>
  );
}

/** The access card under a point (client coordinates), if any. */
function accessAt(x: number, y: number): HTMLElement | null {
  return document.elementFromPoint?.(x, y)?.closest<HTMLElement>('[data-card][data-kind="access"]') ?? null;
}

/**
 * The line from a machine's port to the pointer while it's dragged: a dashed accent curve leaving
 * the port level, and what letting go does. Over an access card it's firm and names it.
 */
function WireGhost({ from, to, over, name }: { from: Point; to: Point; over: string | null; name: string | null }) {
  const d = Math.max(32, Math.abs(to.x - from.x) / 2);
  return (
    <>
      <svg aria-hidden className="fade-in pointer-events-none absolute inset-0 z-20 h-full w-full">
        <path d={`M ${from.x} ${from.y} C ${from.x - d} ${from.y}, ${to.x + d} ${to.y}, ${to.x} ${to.y}`} fill="none" stroke="var(--accent)" strokeOpacity={over ? 0.9 : 0.6} strokeWidth={1.5} strokeDasharray={over ? undefined : "4 4"} strokeLinecap="round" />
        <circle cx={to.x} cy={to.y} r={4} fill="var(--accent)" fillOpacity={over ? 0.9 : 0.5} />
      </svg>
      <div role="status" className={`pointer-events-none absolute z-20 rounded-md px-2 py-1 text-[11.5px] whitespace-nowrap shadow-pop glass ${over ? "text-fg" : "text-subtle"}`} style={{ left: to.x - 14, top: to.y + 12, transform: "translateX(-100%)" }}>
        {over ? `Connect to ${name ?? "this"}` : "Drop on a model access card"}
      </div>
    </>
  );
}

/**
 * A hovered line's Disconnect, where the pointer met it (world px, kept a screen size), asking
 * once more before it goes (the machine's endpoint and its key go with it).
 */
function LinkTools({ at, k, asking, detail, onAsk, onKeep, onDisconnect }: { at: Point; k: number; asking: string | null; detail?: string; onAsk: () => void; onKeep: () => void; onDisconnect: () => void }) {
  return (
    <div
      data-link-tools
      data-nodrag
      className="fade-in absolute top-0 left-0 z-30 flex origin-top-left items-center gap-1 rounded-lg p-0.5 text-[12px] whitespace-nowrap text-fg shadow-pop inset-shadow-highlight glass"
      style={{ transform: `translate(${at.x}px, ${at.y}px) scale(${1 / k}) translate(-50%, calc(-100% - 10px))` }}
    >
      {asking ? (
        <>
          <span className="px-1.5 text-muted">{asking}</span>
          <button type="button" onClick={onDisconnect} className="h-6 rounded-md bg-danger/10 px-2 font-medium text-danger transition-colors hover:bg-danger/20">
            Disconnect
          </button>
          <button type="button" autoFocus onClick={onKeep} className="h-6 rounded-md px-2 text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
            Keep
          </button>
        </>
      ) : (
        <>
          {detail && <span className="px-1.5 text-muted">{detail}</span>}
          <button type="button" onClick={onAsk} className="flex h-6 items-center gap-1.5 rounded-md px-2 transition-colors hover:bg-fg/[0.06]">
            <Unplug className="size-3.5 stroke-[1.75] text-muted" /> Disconnect
          </button>
        </>
      )}
    </div>
  );
}

const NO_LINKS: readonly CanvasLink[] = [];
/** Two labels in the gap are at least this far apart (world px). */
const LABEL_ROW = 22;
/** How near a line the pointer has to be to pick it (screen px). */
const LINE_REACH = 8;
/** Zooms where a card's frame, tone and identity edge get a step firmer (`[data-brief]`, `[data-greek]`, `[data-far]`). */
const BRIEF = 0.55;
const GREEK = 0.4;
const FAR = 0.3;
const ZERO: Size = { w: 0, h: 0 };
/** A status group's header row in the cards' layout (StatusHeader). */
const SECTION_HEAD: Size = { w: 296, h: 40 };


/** How many new cards mount in one frame (more wait for the next). */
const STAGE = 48;
/** The zoom readout changes at most this often while the zoom moves. */
const ZOOM_TEXT_MS = 150;
/** What Fit always frames: the structure, and what waits on you. */
const FRAMED: ReadonlySet<GraphNode["kind"]> = new Set(["machine", "project", "group", "request"]);
/** Keys that pan or zoom the canvas (with no card focused). */
const VIEW_KEYS = new Set(["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "+", "=", "-", "0"]);
/** Room for a phone's zoom bar when it sits at the top (while a request waits at the bottom). */
const PHONE_TOP_BAR = 48;
/** How far above the prompt bar the canvas fades out (`data-chrome-band`; the gradient's 24px). */
const BAND_FADE = 24;

/** Whether `r` (world) shows at all in a `viewport` seen through `v`. */
function overlaps(r: { x: number; y: number; w: number; h: number }, v: View, viewport: { w: number; h: number }) {
  const x0 = r.x * v.k + v.x;
  const y0 = r.y * v.k + v.y;
  return x0 < viewport.w && y0 < viewport.h && x0 + r.w * v.k > 0 && y0 + r.h * v.k > 0;
}

function ToolButton({ label, onClick, pressed, children }: { label: string; onClick: () => void; pressed?: boolean; children: ReactNode }) {
  return (
    <button onClick={onClick} title={label} aria-label={label} aria-pressed={pressed} className="grid size-7 place-items-center rounded-md transition-colors duration-150 hover:bg-panel-2 hover:text-fg aria-pressed:bg-fg/[0.07] aria-pressed:text-fg [&>svg]:stroke-[1.75]">
      {children}
    </button>
  );
}

/**
 * A card's slot in the world layer; the engine positions it. It comes in with `.rise`; leaving the
 * graph, it stays where it was, inert and out of the pointer's way, fading and shrinking to 0.96
 * over 160 ms, then unmounts; back while it goes, it turns around.
 */
/**
 * `still`: it arrived with many others, so it mounts in place without its entrance (it still leaves as one).
 * Memoised on its key and its card (the page's `render` makes a card again only when what it shows
 * changed): a record arriving renders its own card, not every slot's wrappers (~1,700 components a
 * batch at 1000 threads).
 */
const CardSlot = memo(function CardSlot({ nodeKey, kind, tiled, engine, selected, still, massExit, children }: { nodeKey: string; kind: GraphNode["kind"]; tiled: boolean; engine: React.RefObject<CanvasEngine | null>; selected: boolean; still: boolean; massExit: React.RefObject<boolean>; children: ReactNode }) {
  const el = useRef<HTMLDivElement>(null);
  const reduced = useReducedMotion();
  const fade = useMotionValue(1);
  const scale = useMotionValue(1);
  const none: Transition = { duration: 0 };
  const present = usePresenceTracks(
    [
      { value: fade, shown: 1, hidden: 0, enter: reduced || still ? none : POPOVER_IN, leave: reduced || massExit.current ? none : CARD_OUT },
      { value: scale, shown: 1, hidden: 0.96, enter: reduced || still ? none : POPOVER_IN, leave: reduced || massExit.current ? none : CARD_OUT },
    ],
    String(reduced),
  );
  useLayoutEffect(() => {
    const e = engine.current;
    const d = el.current;
    if (!e || !d) return;
    e.register(nodeKey, d);
    return () => e.unregister(nodeKey, d);
  }, [engine, nodeKey]);
  return (
    <div
      ref={el}
      data-card
      data-key={nodeKey}
      data-kind={kind}
      data-tiled={tiled || undefined}
      data-selected={(present && selected) || undefined}
      data-leaving={!present || undefined}
      inert={!present}
      aria-hidden={!present || undefined}
      tabIndex={-1}
      onPointerDown={(e) => {
        // A tap shows this card's tools on a touch screen (globals.css, `data-tapped`): not
        // focus, which Safari doesn't move on a tap or a click.
        if (e.pointerType !== "touch") return;
        for (const t of document.querySelectorAll("[data-card][data-tapped]")) if (t !== e.currentTarget) t.removeAttribute("data-tapped");
        e.currentTarget.setAttribute("data-tapped", "");
      }}
      className={`absolute top-0 left-0 rounded-xl outline-hidden focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent/70 ${present ? "" : "pointer-events-none"}`}
      style={{ transform: "translate(-99999px, 0)" }}
    >
      <motion.div style={{ opacity: fade, scale }}>
        <div data-inner className={still ? undefined : "rise"}>{children}</div>
      </motion.div>
    </div>
  );
});
