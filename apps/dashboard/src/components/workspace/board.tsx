import { Maximize, Minus, Plus } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { formatBytes } from "@/lib/roll-api";
import { CARD_H, CARD_W, trafficWidth, type ResourceView, type TrafficLine } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import { BoardField, curveAt, edgeCurve } from "./board-field";

/**
 * A card on the board: a placed resource (with its view), a staged one, the project's secrets, or
 * (`ghost`) the sketch of one an empty canvas offers: clicked, never dragged or opened.
 */
export type Card =
  /** `addedAt`: when it was put on this canvas (a card placed just now ripples as it lands). */
  | { type: "placed"; key: string; x: number; y: number; view: ResourceView; addedAt?: number }
  | { type: "staged"; key: string; x: number; y: number; staged: Staged }
  | { type: "secrets"; key: string; x: number; y: number }
  | { type: "ghost"; key: string; x: number; y: number; label: string };

type Point = { x: number; y: number };
type View = { x: number; y: number; k: number };

const MIN_K = 0.4;
const MAX_K = 1.5;
/** How far the field's canvas runs past the board on the left, so the dots still show beside a panel that slid the canvas over. */
const BLEED = 320;
/** A button's zoom and a fit ease this long (ms). */
const GLIDE = 220;
const clampK = (k: number) => Math.min(MAX_K, Math.max(MIN_K, k));

/** A phone's width: the canvas is a list there. */
const NARROW = "(max-width: 639px)";

export function useNarrow() {
  const [narrow, setNarrow] = useState(false);
  useEffect(() => {
    const m = window.matchMedia(NARROW);
    setNarrow(m.matches);
    const on = () => setNarrow(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return narrow;
}

/** What a press on empty canvas shouldn't start from: a card, or anything of an overlay's that takes clicks. */
const TAKEN = "[data-card], a, button, input, textarea, select";

/**
 * The project's canvas: cards where the workspace put them, on a dot field that answers the
 * pointer (`BoardField`: it draws the lines between joined cards too). It pans (drag the
 * background, or scroll) and zooms (pinch, or ⌘/ctrl and scroll; the buttons in its corner). Drag
 * a card to move it (the position is saved on release), click one to open it. A right-click or a
 * double-click on empty canvas asks for something new there (`onAddAt`). On a phone the same
 * cards are one column in reading order (by row, then column), full width and scrolled by touch.
 */
export function Board({
  cards,
  edges = [],
  traffic = [],
  busy,
  extent,
  shift = 0,
  cover = 0,
  foot = 0,
  centre,
  selected,
  onSelect,
  onMove,
  onAddAt,
  render,
  children,
}: {
  cards: Card[];
  /** Cards joined by a line (a service and what it links), by key. */
  edges?: [string, string][];
  /** What services sent each other lately (`trafficLines`): a linked pair's line carries it, any other pair gets a dashed one; each with its numbers at its middle. */
  traffic?: TrafficLine[];
  /** Cards being made or started, by key: their lines carry a dot and the field sweeps. */
  busy?: ReadonlySet<string>;
  /** More of the canvas a fit keeps in view than the cards themselves (what's drawn around a sketch). */
  extent?: { x0: number; y0: number; x1: number; y1: number };
  /** Move the canvas right by this much (a panel open on the left), sliding with it. */
  shift?: number;
  /** How much of the board's right a panel covers: the card that's open comes out from under it. */
  cover?: number;
  /** How much of the board's bottom a bar covers (the dock): an opened card comes out from under it too. */
  foot?: number;
  /** Filled with a way to ask where the middle of what's in view is, on the canvas: where a card asked for from nowhere in particular goes. */
  centre?: { current: (() => { x: number; y: number }) | null };
  selected: string | null;
  onSelect: (key: string | null) => void;
  onMove: (card: Card, x: number, y: number) => void;
  /** Something new was asked for at a spot: `at` on the canvas, `screen` within the board. */
  onAddAt?: (at: Point, screen: Point) => void;
  /** A card's body. */
  render: (card: Card, selected: boolean) => ReactNode;
  /** Drawn with the cards, at canvas positions (the previews overlay). */
  children?: ReactNode;
}) {
  const narrow = useNarrow();
  const reduced = useReducedMotion();
  const root = useRef<HTMLDivElement>(null);
  const world = useRef<HTMLDivElement>(null);
  const ground = useRef<HTMLCanvasElement>(null);
  const field = useRef<BoardField | null>(null);
  const view = useRef<View>({ x: 0, y: 0, k: 1 });
  const glide = useRef(0);
  /** The view is the person's from their first pan or zoom: nothing reframes it after that. */
  const touched = useRef(false);
  const [zoom, setZoom] = useState(1);
  const [hovered, setHovered] = useState<string | null>(null);
  const shiftRef = useRef(shift);
  shiftRef.current = shift;
  const cardsRef = useRef(cards);
  cardsRef.current = cards;
  const extentRef = useRef(extent);
  extentRef.current = extent;

  /** Moves the canvas to `v`; `animate`: eased (a button's zoom, a fit), never under reduced motion. */
  const apply = useCallback(
    (v: View, animate = false) => {
      const put = (at: View) => {
        view.current = at;
        if (world.current) world.current.style.transform = `translate(${at.x}px, ${at.y}px) scale(${at.k})`;
        field.current?.setView(at);
        setZoom(at.k);
      };
      cancelAnimationFrame(glide.current);
      if (!animate || reduced) return put(v);
      // The cards and the field under them, on one clock (a CSS transition would leave the dots behind).
      const from = view.current;
      const t0 = performance.now();
      const step = (now: number) => {
        const u = Math.min(1, (now - t0) / GLIDE);
        const e = 1 - (1 - u) ** 5;
        put({ x: from.x + (v.x - from.x) * e, y: from.y + (v.y - from.y) * e, k: from.k + (v.k - from.k) * e });
        if (u < 1) glide.current = requestAnimationFrame(step);
      };
      glide.current = requestAnimationFrame(step);
    },
    [reduced],
  );
  useEffect(() => () => cancelAnimationFrame(glide.current), []);

  // The field lives as long as the canvas does (a phone's list has none).
  useEffect(() => {
    if (narrow || !ground.current || !root.current) return;
    const f = new BoardField(ground.current, root.current, BLEED);
    field.current = f;
    f.setView(view.current);
    // Follow light/dark switches.
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    const onTheme = () => f.refreshColors();
    mq.addEventListener("change", onTheme);
    const themed = new MutationObserver(onTheme);
    themed.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme", "class"] });
    return () => {
      mq.removeEventListener("change", onTheme);
      themed.disconnect();
      f.destroy();
      field.current = null;
    };
  }, [narrow]);
  useEffect(() => field.current?.setReducedMotion(reduced), [reduced, narrow]);

  // What the field draws: the cards' boxes and their lines, lit for the card under the pointer or
  // open, carrying a dot for one that's open or busy.
  useEffect(() => {
    // Not made yet, at either end: the line is a sketch of one.
    const ghost = new Set(cards.filter((c) => c.type === "ghost" || c.type === "staged").map((c) => c.key));
    const carried = new Map(traffic.map((t) => [pairKey(t.from, t.to), t]));
    // A line carrying calls is as wide as they're busy, red when some were refused or broken
    // off, and carries a dot while they flow.
    const load = (t: TrafficLine | undefined) => (t ? { width: trafficWidth(t.rate), danger: t.resets > 0, moving: t.rate > 0 } : { moving: false });
    field.current?.setScene({
      boxes: new Map(cards.map((c) => [c.key, { x: c.x, y: c.y, w: CARD_W, h: CARD_H }])),
      edges: [
        ...edges.map(([from, to]) => [from, to, carried.get(pairKey(from, to)), ghost.has(from) || ghost.has(to)] as const),
        ...traffic.filter((t) => !t.declared).map((t) => [t.from, t.to, t, true] as const),
      ].map(([from, to, t, dashed]) => {
        const on = (k: string | null) => k === from || k === to;
        const working = !!busy && (busy.has(from) || busy.has(to));
        const { moving, ...stroke } = load(t);
        return { from, to, lit: on(hovered) || on(selected) || working, flow: on(selected) || working || moving, dashed, ...stroke };
      }),
      busy: !!busy?.size,
    });
  }, [cards, edges, traffic, busy, hovered, selected, narrow]);

  // A card that just arrived (made, staged, attached) sends a ripple out from where it landed. A card
  // that only appears as the page loads (its data, the secrets card once the project's secrets are
  // read) didn't arrive: a ripple there drew the whole field dot by dot for its 2.5 s, as it loaded.
  const known = useRef<Set<string> | null>(null);
  useEffect(() => {
    const now = new Set(cards.filter((c) => c.type !== "ghost").map((c) => c.key));
    const before = known.current;
    known.current = now;
    if (!before) return;
    const fresh = (c: Card) => c.type === "staged" || (c.type === "placed" && !!c.addedAt && Date.now() - c.addedAt < 10_000);
    const arrived = cards.filter((c) => now.has(c.key) && !before.has(c.key) && fresh(c));
    // One or two at a time: a project's cards loading in together aren't an arrival.
    if (arrived.length <= 2) for (const c of arrived) field.current?.ripple({ x: c.x + CARD_W / 2, y: c.y + CARD_H / 2 });
  }, [cards]);

  /** The board's own box, less what a panel on its left covers. */
  const room = () => {
    const r = root.current?.getBoundingClientRect();
    return { left: (r?.left ?? 0) + shiftRef.current, top: r?.top ?? 0, w: Math.max(0, (r?.width ?? 0) - shiftRef.current), h: r?.height ?? 0 };
  };

  const zoomAt = (k: number, sx: number, sy: number, animate = false) => {
    const v = view.current;
    const nk = clampK(k);
    const f = nk / v.k;
    apply({ k: nk, x: sx - (sx - v.x) * f, y: sy - (sy - v.y) * f }, animate);
  };

  /** Every card in view, centred, never closer than life size. */
  const fit = useCallback(
    (animate = false) => {
      if (!cardsRef.current.length) return apply({ x: 0, y: 0, k: 1 }, animate);
      const { w, h } = room();
      const list = cardsRef.current;
      const more = extentRef.current;
      const x0 = Math.min(more?.x0 ?? Infinity, ...list.map((c) => c.x));
      const y0 = Math.min(more?.y0 ?? Infinity, ...list.map((c) => c.y));
      const bw = Math.max(more?.x1 ?? -Infinity, ...list.map((c) => c.x + CARD_W)) - x0;
      const bh = Math.max(more?.y1 ?? -Infinity, ...list.map((c) => c.y + CARD_H)) - y0;
      const pad = 56;
      const k = clampK(Math.min(1, (w - pad * 2) / bw, (h - pad * 2) / bh));
      apply({ k, x: (w - bw * k) / 2 - x0 * k, y: (h - bh * k) / 2 - y0 * k }, animate);
    },
    [apply],
  );
  // Framed when the board first has its size, and again when its first cards come (a project's
  // are known by then; an empty one's sketch follows the workspace), unless the view was moved.
  const any = cards.length > 0;
  useLayoutEffect(() => {
    if (!narrow && !touched.current) fit();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- not as cards move
  }, [narrow, any]);

  // Scrolling pans, a pinch or ⌘/ctrl and scroll zooms about the pointer (Figma's, and the agents canvas's).
  useEffect(() => {
    const el = root.current;
    if (!el || narrow) return;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      touched.current = true;
      const r = room();
      if (e.ctrlKey || e.metaKey) {
        const d = Math.max(-25, Math.min(25, e.deltaY));
        zoomAt(view.current.k * Math.exp(-d * 0.01), e.clientX - r.left, e.clientY - r.top);
      } else {
        const sideways = e.shiftKey && !e.deltaX;
        apply({ ...view.current, x: view.current.x - (sideways ? e.deltaY : e.deltaX), y: view.current.y - (sideways ? 0 : e.deltaY) });
      }
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the handlers read refs
  }, [narrow, apply]);

  const toWorld = (clientX: number, clientY: number) => {
    const r = room();
    const v = view.current;
    return { at: { x: (clientX - r.left - v.x) / v.k, y: (clientY - r.top - v.y) / v.k }, screen: { x: clientX - r.left + shiftRef.current, y: clientY - r.top } };
  };

  /** A press on empty canvas: a drag pans, a click clears the selection. */
  const down = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest(TAKEN)) return;
    const el = e.currentTarget;
    const start = { x: e.clientX, y: e.clientY, v: view.current };
    let moved = false;
    el.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - start.x;
      const dy = ev.clientY - start.y;
      if (!moved && Math.hypot(dx, dy) < 4) return;
      moved = true;
      touched.current = true;
      el.dataset.panning = "";
      apply({ ...start.v, x: start.v.x + dx, y: start.v.y + dy });
    };
    const up = () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", up);
      delete el.dataset.panning;
      if (!moved) onSelect(null);
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", up);
  };

  const addAt = (e: { clientX: number; clientY: number; target: EventTarget; preventDefault: () => void }) => {
    if (!onAddAt || (e.target as HTMLElement).closest(TAKEN)) return;
    e.preventDefault();
    const p = toWorld(e.clientX, e.clientY);
    onAddAt(p.at, p.screen);
  };

  /** A card the keyboard reached, or that was opened, comes into view: clear of the screen's edges and of `covered` px on the right. */
  const reveal = (c: Card, covered = 0) => {
    const { w: full, h } = room();
    const v = view.current;
    // A panel that leaves no room for a card leaves the canvas where it is.
    const w = full - covered >= CARD_W * v.k + 48 ? full - covered : full;
    const left = c.x * v.k + v.x;
    const top = c.y * v.k + v.y;
    const pad = 24;
    const dx = left < pad ? pad - left : left + CARD_W * v.k > w - pad ? w - pad - (left + CARD_W * v.k) : 0;
    const dy = top < pad ? pad - top : top + CARD_H * v.k > h - pad - foot ? h - pad - foot - (top + CARD_H * v.k) : 0;
    if (dx || dy) apply({ ...v, x: v.x + dx, y: v.y + dy }, true);
  };

  useEffect(() => {
    const open = cardsRef.current.find((c) => c.key === selected);
    if (open && !narrow) reveal(open, cover);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- when a card opens, or its panel changes size
  }, [selected, cover, narrow]);

  useEffect(() => {
    if (!centre) return;
    centre.current = narrow
      ? null
      : () => {
          const { w, h } = room();
          const v = view.current;
          return { x: ((w - cover) / 2 - v.x) / v.k, y: ((h - foot) / 2 - v.y) / v.k };
        };
  });

  if (narrow) {
    const order = [...cards].sort((a, b) => a.y - b.y || a.x - b.x);
    return (
      <div className="absolute inset-0 overflow-y-auto bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px]" onPointerDown={(e) => e.target === e.currentTarget && onSelect(null)}>
        <div className="flex flex-col gap-3 p-4 pb-20">
          {order.map((c) => (
            <Node key={c.key} card={c} selected={selected === c.key} onSelect={() => onSelect(c.key)} onMove={() => {}} scale={() => 1} flow>
              {render(c, selected === c.key)}
            </Node>
          ))}
          {/* The previews overlay is drawn at canvas positions, which a list doesn't have. */}
          {traffic.length > 0 && <TrafficList lines={traffic} cards={cards} />}
        </div>
      </div>
    );
  }

  const zoomBy = (f: number) => {
    touched.current = true;
    const { w, h } = room();
    zoomAt(view.current.k * f, w / 2, h / 2, true);
  };
  const tool = "grid size-7 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40";

  return (
    <div
      ref={root}
      className="absolute inset-0 touch-none overflow-hidden select-none data-[panning]:cursor-grabbing"
      onPointerDown={down}
      onDoubleClick={addAt}
      onContextMenu={addAt}
    >
      <div className="absolute inset-0 transition-transform duration-300 ease-drawer motion-reduce:transition-none" style={{ transform: shift ? `translateX(${shift}px)` : undefined }}>
        <canvas ref={ground} aria-hidden className="pointer-events-none absolute inset-y-0 right-0 h-full" style={{ left: -BLEED, width: `calc(100% + ${BLEED}px)` }} />
        <div ref={world} className="absolute top-0 left-0 size-0 origin-top-left will-change-transform">
          {cards.map((c) => (
            <Node
              key={c.key}
              card={c}
              selected={selected === c.key}
              onSelect={() => onSelect(c.key)}
              onMove={(x, y) => onMove(c, x, y)}
              onDrag={(at) => field.current?.hold(c.key, at)}
              onHover={(on) => setHovered((h) => (on ? c.key : h === c.key ? null : h))}
              scale={() => view.current.k}
              onFocus={() => reveal(c)}
            >
              {render(c, selected === c.key)}
            </Node>
          ))}
          {traffic.map((t) => {
            const a = cards.find((c) => c.key === t.from);
            const b = cards.find((c) => c.key === t.to);
            if (!a || !b) return null;
            const mid = curveAt(edgeCurve({ x: a.x, y: a.y, w: CARD_W, h: CARD_H }, { x: b.x, y: b.y, w: CARD_W, h: CARD_H }), 0.5);
            const at = labelAt(a, b, mid, `${formatBytes(t.rate)}/s`);
            const name = (c: Card) => (c.type === "placed" ? c.view.name : c.key);
            return <TrafficLabel key={`${t.from} ${t.to}`} line={t} pair={`${name(a)} → ${name(b)}`} x={at.x} y={at.y} />;
          })}
          {children}
        </div>
      </div>
      <div
        className="absolute bottom-3 left-3 z-10 flex items-center gap-0.5 rounded-lg border border-line-2 bg-sheet p-0.5 shadow-card inset-shadow-highlight transition-transform duration-300 ease-drawer motion-reduce:transition-none"
        style={{ transform: shift ? `translateX(${shift}px)` : undefined }}
        role="group"
        aria-label="Canvas view"
      >
        <button type="button" className={tool} onClick={() => zoomBy(1 / 1.25)} disabled={zoom <= MIN_K} aria-label="Zoom out" title="Zoom out">
          <Minus className="size-3.5" />
        </button>
        <button type="button" className="h-7 min-w-11 rounded-md px-1 font-mono text-[11px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg" onClick={() => zoomBy(1 / zoom)} title="Back to 100%">
          {Math.round(zoom * 100)}%
        </button>
        <button type="button" className={tool} onClick={() => zoomBy(1.25)} disabled={zoom >= MAX_K} aria-label="Zoom in" title="Zoom in">
          <Plus className="size-3.5" />
        </button>
        <span aria-hidden className="mx-0.5 h-4 w-px bg-line-2" />
        <button type="button" className={tool} onClick={() => fit(true)} aria-label="Fit the canvas" title="Show every card">
          <Maximize className="size-3.5" />
        </button>
      </div>
    </div>
  );
}

/** What a press on a card leaves alone: its own buttons and links. */
const OWN = "button, a, input, [data-nodrag]";

function Node({
  card,
  selected,
  onSelect,
  onMove,
  onDrag,
  onHover,
  onFocus,
  scale,
  flow = false,
  children,
}: {
  card: Card;
  selected: boolean;
  onSelect: () => void;
  onMove: (x: number, y: number) => void;
  /** Where it is mid-drag (`null` once let go). */
  onDrag?: (at: { x: number; y: number } | null) => void;
  onHover?: (on: boolean) => void;
  onFocus?: () => void;
  /** The canvas's zoom now: a drag's distance on screen is that much further on the canvas. */
  scale: () => number;
  flow?: boolean;
  children: ReactNode;
}) {
  const el = useRef<HTMLDivElement>(null);
  const ghost = card.type === "ghost";
  // In the phone's list a card is tapped, never dragged (the finger scrolls the list); a sketch is only ever clicked.
  const still = flow || ghost;

  const down = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (still) return;
    if (e.button !== 0 || !el.current || (e.target as HTMLElement).closest(OWN)) return;
    const node = el.current;
    const start = { x: e.clientX, y: e.clientY };
    const k = scale();
    let at = { x: card.x, y: card.y };
    let moved = false;
    node.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const dx = ev.clientX - start.x;
      const dy = ev.clientY - start.y;
      if (!moved && Math.hypot(dx, dy) < 4) return;
      moved = true;
      node.dataset.dragging = "";
      at = { x: Math.max(0, Math.round(card.x + dx / k)), y: Math.max(0, Math.round(card.y + dy / k)) };
      node.style.transform = `translate(${at.x - card.x}px, ${at.y - card.y}px)`;
      onDrag?.(at);
    };
    const up = () => {
      node.removeEventListener("pointermove", move);
      node.removeEventListener("pointerup", up);
      node.removeEventListener("pointercancel", up);
      delete node.dataset.dragging;
      node.style.transform = "";
      onDrag?.(null);
      if (moved) onMove(at.x, at.y);
      else onSelect();
    };
    node.addEventListener("pointermove", move);
    node.addEventListener("pointerup", up);
    node.addEventListener("pointercancel", up);
  };

  const name = card.type === "placed" ? card.view.name : card.type === "staged" ? card.staged.name : card.type === "ghost" ? card.label : "Secrets";

  return (
    <div
      ref={el}
      data-card
      data-ghost={ghost || undefined}
      onPointerDown={down}
      onPointerEnter={() => onHover?.(true)}
      onPointerLeave={() => onHover?.(false)}
      onKeyDown={(e) => e.target === e.currentTarget && (e.key === "Enter" || e.key === " ") && (e.preventDefault(), onSelect())}
      onFocus={(e) => e.target === e.currentTarget && onFocus?.()}
      onClick={still ? (e) => !(e.target as HTMLElement).closest(OWN) && onSelect() : undefined}
      tabIndex={0}
      role={ghost ? "button" : "group"}
      aria-label={name}
      aria-current={selected || undefined}
      className={`group rise rounded-xl outline-none select-none focus-visible:ring-2 focus-visible:ring-accent/60 ${flow ? "relative w-full cursor-pointer" : ghost ? "absolute cursor-pointer" : "absolute cursor-grab touch-none data-[dragging]:z-10 data-[dragging]:cursor-grabbing"}`}
      style={flow ? { minHeight: CARD_H } : { left: card.x, top: card.y, width: CARD_W, height: CARD_H }}
    >
      {children}
    </div>
  );
}

const pairKey = (a: string, b: string) => (a < b ? `${a} ${b}` : `${b} ${a}`);

/** A phone's list has no lines between cards: the calls between services as rows under them instead. */
function TrafficList({ lines, cards }: { lines: TrafficLine[]; cards: Card[] }) {
  const name = (key: string) => {
    const c = cards.find((x) => x.key === key);
    return c?.type === "placed" ? c.view.name : key.split(":")[1] ?? key;
  };
  return (
    <section aria-labelledby="board-calls" className="rounded-xl border border-line-2 bg-sheet px-3 py-2.5 shadow-card inset-shadow-highlight">
      <h2 id="board-calls" className="text-[12px] font-medium text-muted">
        Calls between services <span className="font-normal text-subtle">· last 5 minutes</span>
      </h2>
      <ul className="mt-1.5 space-y-1">
        {lines.map((t) => (
          <li key={`${t.from} ${t.to}`} className="flex items-center gap-2 text-[12.5px]">
            <span className="min-w-0 truncate">
              {name(t.from)} <span className="text-subtle">→</span> {name(t.to)}
            </span>
            <span className={`ml-auto shrink-0 font-mono text-[11.5px] tabular-nums ${t.resets ? "text-danger" : "text-muted"}`}>
              {formatBytes(t.rate)}/s · {t.conns.toLocaleString("en-US")} conn{t.conns === 1 ? "" : "s"}
              {t.resets > 0 && ` · ${t.resets.toLocaleString("en-US")} reset${t.resets === 1 ? "" : "s"}`}
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

/**
 * Where a traffic line's rate sits: its middle, unless that's on one of the two cards (cards side by
 * side leave no room between them, and the rate would cover a card's numbers). Then just outside
 * the pair: above it when they're side by side, beside it when they're stacked.
 */
function labelAt(a: { x: number; y: number }, b: { x: number; y: number }, mid: { x: number; y: number }, text: string): { x: number; y: number } {
  const w = text.length * 6.5 + 14;
  const h = 18;
  const on = (c: { x: number; y: number }) => mid.x + w / 2 > c.x && mid.x - w / 2 < c.x + CARD_W && mid.y + h / 2 > c.y && mid.y - h / 2 < c.y + CARD_H;
  if (!on(a) && !on(b)) return mid;
  return Math.abs(a.x - b.x) >= Math.abs(a.y - b.y) ? { x: mid.x, y: Math.min(a.y, b.y) - h / 2 - 6 } : { x: Math.max(a.x, b.x) + CARD_W + w / 2 + 6, y: mid.y };
}

/** A traffic line's rate at its middle; hovered or focused, its numbers. */
function TrafficLabel({ line, pair, x, y }: { line: TrafficLine; pair: string; x: number; y: number }) {
  const rate = `${formatBytes(line.rate)}/s`;
  const rows: [string, string, boolean?][] = [
    ["connections", line.conns.toLocaleString("en-US")],
    ["sent", formatBytes(line.bytesIn)],
    ["back", formatBytes(line.bytesOut)],
    ["resets", line.resets.toLocaleString("en-US"), line.resets > 0],
  ];
  return (
    <div
      data-card
      tabIndex={0}
      aria-label={`Traffic ${pair}: ${rate}, ${rows.map(([k, v]) => `${v} ${k}`).join(", ")} in the last minutes`}
      className="group absolute z-[1] -translate-x-1/2 -translate-y-1/2 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
      style={{ left: x, top: y }}
    >
      <span className={`block rounded-full border border-line-2 bg-sheet px-1.5 font-mono whitespace-nowrap text-[10px] leading-4 tabular-nums shadow-card ${line.resets ? "text-danger" : "text-muted"}`}>{rate}</span>
      <div role="tooltip" className="pointer-events-none absolute top-full left-1/2 mt-1.5 w-max -translate-x-1/2 scale-95 rounded-lg border border-line-2 bg-sheet px-2.5 py-2 opacity-0 shadow-pop inset-shadow-highlight transition-[opacity,scale] duration-150 ease-out group-hover:scale-100 group-hover:opacity-100 group-focus-visible:scale-100 group-focus-visible:opacity-100 motion-reduce:transition-none">
        <p className="text-[12px] font-medium text-fg">{pair}</p>
        <p className="mb-1 text-[11px] text-muted">{line.declared ? "Last 5 minutes" : "Last 5 minutes, no link between them"}</p>
        <dl className="grid grid-cols-[auto_auto] gap-x-4 gap-y-0.5 text-[12px]">
          {rows.map(([k, v, bad]) => (
            <div key={k} className="contents">
              <dt className="text-muted">{k}</dt>
              <dd className={`text-right font-mono tabular-nums ${bad ? "text-danger" : "text-fg"}`}>{v}</dd>
            </div>
          ))}
        </dl>
      </div>
    </div>
  );
}
