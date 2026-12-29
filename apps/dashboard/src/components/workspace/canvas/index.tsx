import { LayoutGrid, Maximize, Minus, Plus, Search, X } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { startTransition, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type MouseEvent, type PointerEvent, type ReactNode } from "react";
import { formatBytes } from "@/lib/roll-api";
import { keyTaken, opened } from "@/lib/opened";
import { useShutBy } from "@/lib/shut-by";
import { useNarrow } from "@/lib/use-narrow";
import { trafficWidth, type TrafficLine } from "@/lib/workspace-resources";
import { colourOf } from "../../resource/face";
import type { SecretsSummary } from "../secrets-say";
import { Node, type Asks, type Linked, type Marks } from "./card";
import { cardWidth, saysOf, sizeOf, type Says } from "./facts";
import { Find } from "./find";
import { inOrder, neighbor, SMALL, type Edge, type Point, type Positions, type Size, type Sizes } from "./geometry";
import { Ground } from "./ground";
import { arrow, keyOf, labelsOf, linesOf, type Line } from "./lines";
import { LinePanel } from "./line-panel";
import type { CardMenu, MenuAt } from "./menu";
import type { Card } from "./cards";
import { drawnAt, keptAs, land, SCALE, snap, type Guide } from "./place";
import { usePlaces } from "./places";
import { Rest, type RestAt } from "./rest";
import { arrange } from "./tidy";
import { useCamera } from "./camera";
import { useVars } from "./vars";
import { onDemand } from "../../on-demand";
import "./canvas.css";

/** Not in the page's first load. */
export const CardMenuAt = onDemand(() => import("./menu").then((m) => m.CardMenuAt));

type Spot = { x: number; y: number };
/** Where a card's corner is kept. */
export type Move = { key: string } & Spot;
/** What the last thing did, under its card, or in the place of a card that's gone, with a way back. */
/** What the page and ⌘K can have it do. */
export type Hands = {
  find: () => void;
  tidy?: () => void;
  /** Where the middle of what's in view is kept; a phone's list has none. */
  middle?: () => Spot;
  /** The card the keyboard is on, or was. */
  on: () => string;
};
export type { Marks };
/** Puts a note under its card, or above or beside it where it would lie on another one, and whole into the canvas. */
function moveIn(note: HTMLElement | null, card?: Size) {
  const stage = note?.closest(".pc-stage")?.getBoundingClientRect();
  if (!note || !stage) return;
  note.style.setProperty("--in", "0px, 0px");
  const at = note.getBoundingClientRect();
  const k = Number(getComputedStyle(note).getPropertyValue("--k")) || 1;
  const spots = [[0, 0]];
  if (card) {
    const side = (card.w * k + at.width) / 2 + 8;
    const level = -8 * k - (card.h * k + at.height) / 2;
    spots.push([0, -at.height - 8 - (card.h + 8) * k], [side, level], [-side, level]);
  }
  const within = (from: number, to: number, least: number, most: number) => Math.max(least + 12 - from, 0) || Math.min(most - 12 - to, 0);
  const all = [...note.closest(".pc-stage")!.querySelectorAll(".pc-card")].map((c) => c.getBoundingClientRect());
  let best = { x: 0, y: 0, covers: Infinity };
  for (const [a, b] of spots) {
    const x = a + within(at.left + a, at.right + a, stage.left, stage.right);
    const y = b + within(at.top + b, at.bottom + b, stage.top, stage.bottom);
    const covers = all.reduce((sum, c) => sum + Math.max(0, Math.min(at.right + x, c.right) - Math.max(at.left + x, c.left)) * Math.max(0, Math.min(at.bottom + y, c.bottom) - Math.max(at.top + y, c.top)), 0);
    if (covers < best.covers - 1) best = { x, y, covers };
  }
  note.style.setProperty("--in", `${best.x}px, ${best.y}px`);
}
export type Note = { key?: string; gone?: Spot; text: string; /** What that lets happen from now on. */ means?: string; /** The names it gave. */ names?: string; undo?: () => void; /** Lets it do more than that. */ also?: { name: string; run: () => void }; more?: { name: string; run: () => void }; /** Something is half done: it's there until somebody closes it or does the rest. */ stays?: boolean; /** Nothing was done, it's only said: until somebody closes it. */ close?: () => void };

const pointer = (e: MouseEvent) => ({ x: e.clientX, y: e.clientY });
/** The card at a point of the screen. */
const cardAt = (p: Point) => document.elementFromPoint(p.x, p.y)?.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey;
const directions = ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"];
const none: readonly string[] = [];
const nobody: readonly Linked[] = [];
const pair = (a: string, b: string) => (a < b ? a + " " + b : b + " " + a);

type Drag = {
  source: string;
  type: "pan" | "move" | "connect" | "choose";
  /** Every card that moves, and where each was. */
  from: Positions;
  /** The cards picked before it. */
  chosen: readonly string[];
  start: Point;
  last: Point;
  speed: Point;
  time: number;
  original: Point;
  active: boolean;
};

/**
 * The project's canvas: what it has, what uses what, and how it is, on the moving dots. Dragging
 * its ground moves it, dragging a card moves the card, and nothing else ever does but Tidy.
 */
export function Canvas({
  project,
  name,
  cards,
  edges,
  traffic,
  secrets,
  spend,
  busy,
  cover,
  selected,
  moves,
  waits,
  removes,
  connects,
  open,
  clear,
  move,
  joins,
  link,
  unlink,
  connect,
  addAt,
  make,
  drop,
  menu,
  note,
  forget,
  asked,
  marks,
  about: told,
  hands,
  joined,
  files,
  children,
}: {
  project: string;
  name: string;
  cards: readonly Card[];
  /** What uses what, by the cards' keys. */
  edges: readonly Edge[];
  traffic: readonly TrafficLine[];
  secrets: SecretsSummary | null;
  spend: ReadonlyMap<string, number | null>;
  busy: boolean;
  /** What's open on its right takes of it. */
  cover: number;
  /** What's open beside it. */
  selected: string | null;
  /** They may move cards, for everybody. Whoever can't has nothing to take hold of: a drag from a card moves the canvas. */
  moves: boolean;
  /** Some products haven't answered: how large every card is and what uses what isn't known yet, and Tidy goes by that. */
  waits?: boolean;
  /** They may take a card off it. */
  removes: boolean;
  /** This card can be joined to another, by them. */
  connects: (key: string) => boolean;
  /** The apps here were read, so a card without a line has none. */
  joined?: boolean;
  /** What an app may do with the files of the bucket it's connected to, and where that's changed. */
  files?: (app: string, bucket: string) => ReactNode;
  open: (key: string, more?: { env?: string; add?: boolean; place?: string; item?: string }) => void;
  /** A click on the ground: nothing is open any more. */
  clear: () => void;
  /** Keeps where cards are now; false when they went back. */
  move: (to: Move[]) => Promise<boolean>;
  /** Whether a line from one card may end on the other: these stay lit while it's drawn. */
  joins: (from: string, to: string) => boolean;
  link: (from: string, to: string) => void;
  unlink: (from: string, to: string) => void;
  /** What a card can be joined to, at a point of the screen. */
  connect: (key: string, at: Point) => void;
  /** Something new, here: where it's kept, and the point of the screen. */
  addAt?: (at: Spot, screen: Point) => void;
  make: (key: string) => void;
  drop: (key: string) => void;
  menu: Omit<CardMenu, "open" | "connect">;
  note?: Note;
  forget: () => void;
  /** A card the header asks for; `n` makes asking again a new one. */
  asked?: { key: string; n: number };
  /** What others have to say on a card: over its corner, and in its foot. */
  marks?: ReadonlyMap<string, Marks>;
  /** The cards something beside the canvas is about: the others step back until one is pointed at. */
  about?: readonly string[];
  hands: { current: Hands | null };
  children?: (box: (key: string) => { x: number; y: number; w: number; h: number } | undefined) => ReactNode;
}) {
  const reduce = useReducedMotion();
  const phone = useNarrow();
  const all = useMemo(() => cards.flatMap((c) => saysOf(c, secrets) ?? []), [cards, secrets]);
  const say = useMemo(() => new Map(all.map((s) => [s.key, s])), [all]);
  const tall = all.map((s) => sizeOf(s).h).join();
  const sizes: Sizes = useMemo(() => {
    const by = new Map(all.map((s) => [s.key, sizeOf(s)]));
    return (id) => by.get(id) ?? { w: cardWidth, h: 140 };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- by what it says
  }, [tall, cards.map((c) => c.key).join()]);
  const base = useMemo(() => Object.fromEntries(cards.filter((c) => say.has(c.key)).map((c) => [c.key, drawnAt(c, sizes(c.key))])), [cards, sizes, say]);
  const places = usePlaces(base, reduce);
  const { at: positions, moving } = places;
  const camera = useCamera(project, sizes, positions, reduce, phone, cover);

  const [hover, setHover] = useState("");
  /** Reached with the keyboard, or by Find. */
  const [picked, setPicked] = useState("");
  /** Several cards picked together. */
  const [chosen, setChosen] = useState(none);
  const [menuAt, setMenuAt] = useState<MenuAt>();
  const shut = useShutBy();
  // Kept from its first opening on, so it closes as it opened.
  const menued = useRef(false);
  if (menuAt) menued.current = true;
  const [finding, setFinding] = useState(false);
  const [drawing, setDrawing] = useState<{ of: string; from: Point; to: Point; /** The card it would end on. */ onto?: string }>();
  const [dragging, setDragging] = useState("");
  const [marquee, setMarquee] = useState<{ from: Point; to: Point }>();
  const [guides, setGuides] = useState<Guide[]>([]);
  const [zoomTools, setZoomTools] = useState(false);
  /** Tidy moved everybody's cards: the way back stays in sight for a while. None: they were in order. */
  const [tidied, setTidied] = useState<(() => void) | null>();
  /** The names a card had no room for. */
  const [rest, setRest] = useState<RestAt>();
  const restTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  /** They come and go after a moment: a pointer only passing by opens nothing. */
  const restIn = (ms: number, to?: RestAt) => {
    clearTimeout(restTimer.current);
    if (ms) restTimer.current = setTimeout(() => setRest(to), ms);
    else setRest(to);
  };
  useEffect(() => () => clearTimeout(restTimer.current), []);
  const drag = useRef<Drag | null>(null);
  const suppress = useRef(false);
  /** Held down, the pointer moves the canvas. */
  const space = useRef(false);
  /** The keyboard brought the focus where it is. */
  const keyed = useRef(false);
  /** Tab was pressed last, so the focus comes from there. */
  const tabbed = useRef(false);
  const mouse = useRef<Point>(undefined);
  /** Whether the pointer moved, not the canvas under it. */
  const moved = (e: MouseEvent) => e.clientX !== mouse.current?.x || e.clientY !== mouse.current.y;

  // ── the lines ──
  const declared = useMemo(() => new Set(edges.map(([a, b]) => pair(a, b))), [edges]);
  // Services that talk without being connected have a line too, and it's a dashed one.
  const drawnEdges = useMemo(() => [...edges, ...traffic.filter((t) => !declared.has(pair(t.from, t.to))).map((t): Edge => [t.from, t.to])], [edges, traffic, declared]);
  const flow = useMemo(() => new Map(traffic.map((t) => [pair(t.from, t.to), t])), [traffic]);
  const settled = useRef<Line[]>([]);
  // A repository's lines are drawn for as long as somebody asks: every service has one.
  const resting = useMemo(() => drawnEdges.filter(([a]) => say.get(a)?.kind !== "repo"), [drawnEdges, say]);
  const drawn = useMemo(() => (phone ? [] : linesOf(resting, positions, sizes, moving, settled.current)), [phone, resting, positions, sizes, moving]);
  useEffect(() => {
    if (!moving.length) settled.current = drawn;
  }, [drawn, moving]);
  const [pointed, setPointed] = useState("");
  const [line, setLine] = useState<{ key: string; at: Point }>();
  // A pointer passing over changes nothing: what's under it comes forward once it stays a moment.
  const [stayed, setStayed] = useState({ card: "", line: "" });
  const [under, along] = drag.current ? ["", ""] : [hover, pointed];
  useEffect(() => {
    // A name on a card is that one line, not all of the card's.
    const id = setTimeout(() => setStayed(along ? { card: "", line: along } : { card: under, line: "" }), 120);
    return () => clearTimeout(id);
  }, [under, along]);
  // What's in front: one line and both its ends, or a card with everything it's connected to.
  const about = menuAt?.key ?? rest?.key ?? (picked || (chosen.length ? "" : stayed.card));
  const one = line?.key ?? (about ? "" : stayed.line);
  const lines = useMemo(() => {
    const mine = one || about ? drawnEdges.filter((e) => !resting.includes(e) && (one ? keyOf(e) === one : e.includes(about))) : [];
    return mine.length && !phone ? [...drawn, ...linesOf(mine, positions, sizes, moving, [], drawn)] : drawn;
  }, [drawn, drawnEdges, resting, positions, sizes, moving, one, about, phone]);
  const front = lines.filter((l) => (one ? l.key === one : !!about && l.edge.includes(about)));
  const lit = new Set(front.map((l) => l.key));
  // While a line is drawn: the cards it may end on.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- once a line
  const mayEnd = useMemo(() => drawing && [drawing.of, ...all.flatMap((s) => (joins(drawing.of, s.key) ? [s.key] : []))], [drawing?.of]);
  const near = new Set((mayEnd ?? (one || about ? [...front.flatMap((l) => l.edge), one ? "" : about] : (told ?? []))).filter((key) => say.has(key)));
  const dimmed = !phone && near.size > 0;
  const vars = useVars(front.map((l) => l.edge), one ? undefined : about);
  const labels = drag.current
    ? []
    : labelsOf(
        front.flatMap((l) => {
          const rate = flow.get(pair(...l.edge))?.rate;
          const names = vars(l.edge);
          const text = names?.length ? names[0] + (names.length > 1 ? " +" + (names.length - 1) : "") : rate ? formatBytes(rate) + "/s" : "";
          return text ? [{ line: l, text, card: !one && l.edge[1] === about ? l.edge[0] : l.edge[1] }] : [];
        }),
        lines,
        positions,
        sizes,
        camera.view.current.k,
      );

  // What each card uses, or what uses it.
  const linked = useMemo(() => {
    const by = new Map<string, Linked[]>();
    const add = (id: string, other: string) => {
      const s = say.get(other);
      if (s) by.set(id, [...(by.get(id) ?? []), s]);
    };
    for (const [a, b] of edges) {
      add(a, b);
      // An app says what it uses; who calls it is on its page. A repository only names what it deploys.
      if (say.get(b)?.kind !== "service" && say.get(a)?.kind !== "ci") add(b, a);
    }
    return by;
  }, [edges, say]);
  const graph = useMemo(() => ({ nodes: all.map((s) => ({ id: s.key, kind: s.kind })), edges: edges.filter(([a, b]) => say.has(b) && say.has(a) && say.get(a)!.kind !== "repo") }), [all, edges, say]);
  /** What's wrong with it, or it waits for somebody. */
  const needs = (s: Says) => {
    const m = marks?.get(s.key);
    return s.tone === "bad" || !!s.wrong || !!m?.wrong || !!m?.foot;
  };
  /** What was put here a moment ago, with nothing wrong yet. */
  const [stays, setStays] = useState("");
  const listed = useMemo(() => {
    if (!phone) return all;
    const order = inOrder(graph);
    // What's wrong or waits for somebody comes first: nobody scrolls a whole project to look for it. What fails in front of whoever just made it doesn't leave them for that.
    const first = (s: Says) => Number(s.key !== stays && needs(s));
    return [...all].sort((a, b) => first(b) - first(a) || order.indexOf(a.key) - order.indexOf(b.key));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `needs` reads `marks`
  }, [phone, all, graph, marks, stays]);

  // ── what it shows ──
  const keys = all.map((s) => s.key).join("\n");
  const shown = useRef(false);
  // All of it, until somebody chose what to look at.
  useLayoutEffect(() => {
    if (!keys || phone) return;
    if (!camera.touched.current) camera.fit(shown.current ? 280 : 0);
    shown.current = true;
    // eslint-disable-next-line react-hooks/exhaustive-deps -- when cards come and go, and not as they move
  }, [keys, phone]);
  // One card opened, or what's beside the canvas is about one: it's never under that.
  const sought = selected || (told?.length === 1 ? told[0] : undefined);
  useEffect(() => {
    if (sought && !phone) camera.reveal(sought);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- when something opens beside it, and when that changes its size
  }, [sought, cover, phone]);
  const seen = useRef<Set<string>>(undefined);
  useEffect(() => {
    const now = new Set(cards.map((c) => c.key));
    const before = seen.current;
    seen.current = now;
    if (!before) return;
    // Put here a moment ago, and not only read just now: the dots answer it.
    const fresh = cards.filter((c) => !before.has(c.key) && (c.type === "staged" || (c.type === "placed" && !!c.addedAt && Date.now() - c.addedAt < 10_000)));
    if (fresh.length <= 2) for (const c of fresh) if (base[c.key]) camera.field.current?.ripple(base[c.key]);
  }, [cards, base, camera.field]);
  useEffect(() => {
    hands.current = {
      find: () => setFinding(true),
      on: () => held.current,
      tidy: phone || waits ? undefined : tidy,
      middle: phone
        ? undefined
        : () => {
            const p = camera.middle();
            return { x: p.x / SCALE, y: p.y / SCALE };
          },
    };
    return () => void (hands.current = null);
  });

  const nodeOf = (key: string) => camera.stage.current?.querySelector<HTMLElement>(`[data-card-key="${CSS.escape(key)}"]`);
  function select(key: string) {
    setPicked(key);
    setChosen(none);
    setHover("");
    setLine(undefined);
    const el = nodeOf(key);
    el?.querySelector("button")!.focus({ preventScroll: true });
    if (phone) el?.scrollIntoView({ block: "center" });
    else camera.reveal(key);
  }
  // What was just made is asked for a moment before its card is here.
  const answered = useRef(asked);
  const arrived = !!asked && say.has(asked.key);
  useEffect(() => {
    if (!arrived || answered.current === asked) return;
    answered.current = asked;
    if (!needs(say.get(asked!.key)!)) setStays(asked!.key);
    select(asked!.key);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once each time it's asked
  }, [asked, arrived]);
  /** The card the keyboard is on, or was as it went. */
  const held = useRef("");
  const stood = useRef(cards);
  // What was being made is another card once it's made: whoever was on it goes along. Before anybody else finds the keyboard a new place.
  useLayoutEffect(() => {
    const was = stood.current;
    stood.current = cards;
    const now = (key: string) => {
      if (!key || say.has(key)) return key;
      const c = was.find((c) => c.key === key);
      return (c && cards.find((n) => say.has(n.key) && Math.hypot(n.x - c.x, n.y - c.y) < 8)?.key) ?? "";
    };
    if (now(picked) !== picked) setPicked(now(picked));
    if (chosen.some((key) => !say.has(key))) setChosen(chosen.map(now).filter(Boolean));
    const on = now(held.current);
    if (on === held.current) return;
    held.current = on;
    if (on && (!document.activeElement || document.activeElement === document.body)) nodeOf(on)?.querySelector("button")!.focus({ preventScroll: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- as cards come and go
  }, [cards, say]);
  const letGo = () => {
    setPicked("");
    setChosen(none);
    setHover("");
  };

  // ── moving cards ──
  /** The ways back from what was done here, by its Undo or by ⌘Z, each once. */
  const past = useRef<(() => void)[]>([]);
  function did(undo: () => void) {
    const back = () => {
      if (!past.current.includes(back)) return;
      past.current = past.current.filter((b) => b !== back);
      undo();
    };
    past.current = [...past.current.slice(-40), back];
    return back;
  }
  /** Moves cards, with the way back while there's something to go back from. */
  function settle(to: Move[], undo: () => void) {
    const back = did(undo);
    void move(to).then((fine) => {
      if (fine) return;
      past.current = past.current.filter((b) => b !== back);
      setTidied((now) => (now === back ? undefined : now));
    });
    return back;
  }
  const kept = (to: Positions): Move[] => Object.entries(to).map(([key, p]) => ({ key, ...keptAs(p, sizes(key)) }));
  /** The only thing that moves cards nobody took hold of. */
  function tidy() {
    letGo();
    forget();
    const tidy = arrange(graph, sizes, camera.room(), positions);
    // It starts where the cards start now.
    const corner = (p: Positions) => Object.entries(p).map(([id, { x, y }]) => ({ x: x - sizes(id).w / 2, y: y - sizes(id).h / 2 }));
    const least = (all: Point[]) => ({ x: Math.min(...all.map((p) => p.x)), y: Math.min(...all.map((p) => p.y)) });
    const [a, b] = [least(corner(positions)), least(corner(tidy))];
    const next = Object.fromEntries(Object.entries(tidy).map(([id, p]) => [id, { x: p.x + a.x - b.x, y: p.y + a.y - b.y }]));
    camera.fit(240, next, SMALL);
    const before = kept(positions);
    const to = kept(next).filter((m, i) => Math.hypot(m.x - before[i].x, m.y - before[i].y) > 1);
    if (!to.length) return setTidied(null);
    const back = settle(to, () => {
      setTidied(undefined);
      void move(before);
      camera.fit(240, positions);
    });
    setTidied(() => back);
  }
  useEffect(() => {
    if (tidied === undefined) return;
    const id = setTimeout(() => setTidied(undefined), tidied ? 20_000 : 3_000);
    return () => clearTimeout(id);
  }, [tidied]);
  /** The last card taken off, and the way back: ⌘Z knows it for longer than it's said. */
  const off = useRef<{ note?: Note; back?: () => void }>({});
  useEffect(() => {
    if (note?.gone && note.undo && off.current.note !== note) off.current = { note, back: did(note.undo) };
  }, [note]);

  const quiet = !!menuAt || finding || !!line;
  function startDrag(e: PointerEvent<HTMLDivElement>) {
    keyed.current = false;
    if (phone || quiet || e.button > 1) return;
    const target = e.target as HTMLElement;
    if (target.closest(".pc-more,.pc-asked,.pc-marks :is(button,a),.pc-note,.pc-chips")) return;
    if (!moves && e.shiftKey) return;
    const source = target.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey ?? "";
    // The ground moves with the pointer, and picks cards with Shift. The wheel's button and a held space move it from anywhere.
    const reach = e.button === 1 || space.current;
    const type = !reach && target.closest(".pc-port") ? "connect" : reach || !moves || (!source && !e.shiftKey) ? "pan" : source ? "move" : "choose";
    if (e.button === 1) e.preventDefault();
    suppress.current = false;
    camera.stop();
    setZoomTools(false);
    const p = pointer(e);
    const ids = chosen.includes(source) ? chosen : [source];
    drag.current = {
      type,
      source,
      from: type === "move" ? Object.fromEntries(ids.map((id) => [id, positions[id]])) : {},
      chosen,
      start: p,
      last: p,
      time: e.timeStamp,
      speed: { x: 0, y: 0 },
      original: type === "pan" ? camera.view.current : type === "choose" ? camera.local(p) : positions[source],
      active: false,
    };
    if (!source) {
      setHover("");
      setPicked("");
      if (type === "pan") setChosen(none);
    }
  }
  function moveDrag(e: PointerEvent<HTMLDivElement>) {
    const d = drag.current;
    if (!d) return;
    const p = pointer(e);
    const dx = p.x - d.start.x,
      dy = p.y - d.start.y;
    if (!d.active && Math.hypot(dx, dy) < 4) return;
    const ids = Object.keys(d.from);
    if (!d.active) {
      d.active = true;
      suppress.current = true;
      e.currentTarget.setPointerCapture(e.pointerId);
      setPicked("");
      const card = d.type === "move" || d.type === "connect";
      setHover(card ? d.source : "");
      setDragging(card ? d.source : d.type);
      if (d.type === "move") {
        if (!chosen.includes(d.source)) setChosen(none);
        forget();
        places.hold(ids);
      }
    }
    const dt = Math.max(5, e.timeStamp - d.time);
    d.speed = { x: (p.x - d.last.x) / dt, y: (p.y - d.last.y) / dt };
    d.time = e.timeStamp;
    d.last = p;
    const k = camera.view.current.k;
    if (d.type === "pan") {
      camera.touched.current = true;
      camera.move({ x: d.original.x + dx, y: d.original.y + dy, k }, 0);
    }
    if (d.type === "connect") {
      const over = cardAt(p);
      setDrawing({ of: d.source, from: { x: d.original.x + cardWidth / 2, y: d.original.y }, to: camera.local(p), onto: over && joins(d.source, over) ? over : undefined });
    }
    if (d.type === "choose") {
      const area = { from: d.original, to: camera.local(p) };
      setMarquee(area);
      const [l, r] = [area.from.x, area.to.x].sort((a, b) => a - b),
        [t, b] = [area.from.y, area.to.y].sort((a, b) => a - b);
      const inside = Object.entries(positions).filter(([id, c]) => c.x + sizes(id).w / 2 > l && c.x - sizes(id).w / 2 < r && c.y + sizes(id).h / 2 > t && c.y - sizes(id).h / 2 < b).map(([id]) => id);
      setChosen([...new Set([...d.chosen, ...inside])]);
    }
    if (d.type === "move") {
      const { by, guides } = snap(ids, d.from, { x: dx / k, y: dy / k }, positions, sizes, k);
      setGuides(guides);
      const to = Object.fromEntries(ids.map((id) => [id, { x: d.from[id].x + by.x, y: d.from[id].y + by.y }]));
      places.drag(to);
      for (const id of ids) camera.field.current?.hold(id, to[id]);
    }
  }
  function endDrag(e: PointerEvent<HTMLDivElement>) {
    const d = drag.current;
    drag.current = null;
    if (!d) return;
    // Let go of without moving: a click on the ground.
    if (!d.active) return void (e.type === "pointerup" && e.button === 0 && !d.source && clear());
    const ids = Object.keys(d.from);
    for (const id of [d.source, ...ids]) camera.field.current?.hold(id, null);
    setDrawing(undefined);
    setMarquee(undefined);
    setGuides([]);
    setDragging("");
    setHover("");
    if (e.type === "pointercancel") return void (d.type === "move" && places.release(d.from));
    const p = pointer(e);
    if (d.type === "move") {
      const next = land(ids, positions, sizes);
      const to = Object.fromEntries(ids.map((id) => [id, next[id]]));
      const before = kept(d.from);
      settle(kept(to), () => void move(before));
      places.release(to);
      if (ids.length === 1) camera.reveal(d.source, next);
    }
    if (d.type === "pan" && e.timeStamp - d.time < 60 && !reduce) {
      const { x, y, k } = camera.view.current;
      const fling = (s: number) => Math.sign(s) * Math.min(230, Math.abs(s) * 80);
      camera.move({ x: x + fling(d.speed.x), y: y + fling(d.speed.y), k }, 360);
    }
    if (d.type === "connect") {
      const to = cardAt(p);
      if (to && to !== d.source) link(d.source, to);
      else if (!to) connect(d.source, p);
    }
  }

  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (opened()) return;
      const typing = e.target instanceof HTMLElement && !!e.target.closest("input,textarea,select,[contenteditable]");
      if ((e.metaKey || e.ctrlKey) && e.key === "z" && !e.shiftKey && past.current.length && !typing) {
        e.preventDefault();
        return past.current.at(-1)!();
      }
      if (keyTaken(e)) return;
      if (e.key === "Escape") {
        if (!picked && !chosen.length && !note) return;
        e.preventDefault();
        letGo();
        return forget();
      }
      tabbed.current = e.key === "Tab";
      if (tabbed.current || directions.includes(e.key)) keyed.current = true;
      if (!all.length) return;
      // A card reached with the keyboard opens with Space; one that was only clicked lets it move the canvas.
      if (e.key === " " && !phone && !(keyed.current && e.target instanceof HTMLElement && e.target.closest("button,a"))) {
        e.preventDefault();
        space.current = true;
        camera.stage.current!.dataset.space = "";
      }
      if (e.key === "/") {
        e.preventDefault();
        setFinding(true);
      }
      if (directions.includes(e.key)) {
        e.preventDefault();
        const id = (document.activeElement as HTMLElement)?.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey || picked;
        if (phone) {
          const i = listed.findIndex((s) => s.key === id);
          select(listed[Math.max(0, Math.min(listed.length - 1, i + (e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 1)))].key);
        } else select(neighbor(positions, id, e.key));
      }
      if (e.key === "m" && !e.repeat) {
        const key = (document.activeElement as HTMLElement)?.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey || picked;
        const more = nodeOf(key)?.querySelector(".pc-more");
        if (more) {
          e.preventDefault();
          // From far away it isn't drawn: the card's own corner then.
          const { left: x, bottom: y } = nodeOf(key)!.getBoundingClientRect();
          setMenuAt({ key, at: more.getClientRects().length ? more : { x, y } });
        }
      }
      if (e.key === "0" && !phone) camera.fit();
      if (["+", "=", "-"].includes(e.key) && !phone) camera.zoom(e.key === "-" ? 0.8 : 1.25);
    }
    function up(e: Event) {
      if (!space.current || (e instanceof KeyboardEvent && e.key !== " ")) return;
      e.preventDefault();
      space.current = false;
      delete camera.stage.current?.dataset.space;
    }
    window.addEventListener("keydown", key);
    window.addEventListener("keyup", up);
    window.addEventListener("blur", up);
    return () => {
      window.removeEventListener("keydown", key);
      window.removeEventListener("keyup", up);
      window.removeEventListener("blur", up);
    };
  });

  // The cards are drawn again only when something about them changed.
  const does = useRef<Asks>(undefined);
  does.current = {
    open: (key) => {
      restIn(0);
      setHover("");
      setPointed("");
      setPicked("");
      open(key);
    },
    rest: (key, title, all, at, now) => {
      if (!all || !at) restIn(180);
      else if (!drag.current) restIn(now ? 0 : 140, { key, title, all, at: at.getBoundingClientRect() });
    },
    menu: (key, at) => !("nodeType" in at && shut.by(at)) && setMenuAt({ key, at }),
    connect: (key, at) => {
      const r = at.getBoundingClientRect();
      connect(key, { x: r.right + 8, y: r.top - 8 });
    },
    make,
    drop,
  };
  const [asks] = useState<Asks>(() => ({
    open: (...a) => does.current!.open(...a),
    rest: (...a) => does.current!.rest(...a),
    menu: (...a) => does.current!.menu(...a),
    connect: (...a) => does.current!.connect(...a),
    make: (...a) => does.current!.make(...a),
    drop: (...a) => does.current!.drop(...a),
  }));

  /** Something new, where the pointer is. */
  const here = (e: MouseEvent) => {
    const p = camera.local(pointer(e));
    addAt?.({ x: p.x / SCALE, y: p.y / SCALE }, pointer(e));
  };
  const panel = line && lines.find((l) => l.key === line.key);
  const ends = panel && ([say.get(panel.edge[0]), say.get(panel.edge[1])] as const);
  const current = line ? "" : (menuAt?.key ?? rest?.key ?? (hover || picked));
  const together = dragging && chosen.includes(dragging);
  const boxOf = (key: string) => (positions[key] ? { x: positions[key].x - sizes(key).w / 2, y: positions[key].y - sizes(key).h / 2, ...sizes(key) } : undefined);
  const noteAt = note?.key ? boxOf(note.key) : note?.gone && { x: note.gone.x * SCALE, y: note.gone.y * SCALE, w: cardWidth, h: 140 };
  const noted = useRef<HTMLDivElement>(null);
  const placeNote = () => camera.there(() => moveIn(noted.current, phone || note?.gone ? undefined : noteAt));
  camera.aimed.current = placeNote;
  useLayoutEffect(placeNote, [note, noteAt?.x, noteAt?.y, noteAt?.h, phone]);
  return (
    <div className="pc" data-canvas="" data-drag={dragging || undefined} data-viewer={!moves || undefined} style={{ "--cover": cover + "px" } as CSSProperties}>
      <div
        className="pc-stage"
        tabIndex={-1}
        ref={camera.stage}
        onMouseMove={(e) => (mouse.current = pointer(e))}
        onFocus={(e) => {
          const key = e.target.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey;
          held.current = key ?? "";
          if (tabbed.current && key && !phone) camera.reveal(key);
          tabbed.current = false;
        }}
        onPointerDown={startDrag}
        onPointerMove={moveDrag}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onClickCapture={(e) => {
          if (suppress.current && e.detail) {
            e.stopPropagation();
            suppress.current = false;
            return;
          }
          const id = (e.target as HTMLElement).closest<HTMLElement>("[data-card-key]")?.dataset.cardKey;
          if (e.shiftKey && id && !phone && moves) {
            e.stopPropagation();
            setChosen((all) => (all.includes(id) ? all.filter((o) => o !== id) : [...all, id]));
          } else if (id) setChosen(none);
        }}
        onDoubleClick={(e) => {
          if (!phone && !(e.target as HTMLElement).closest("[data-card-key],button,.pc-hit")) here(e);
        }}
        onContextMenu={(e) => {
          if (phone) return;
          e.preventDefault();
          const key = (e.target as HTMLElement).closest<HTMLElement>("[data-card-key]")?.dataset.cardKey;
          if (key) return say.get(key)?.staged ? undefined : setMenuAt({ key, at: pointer(e) });
          here(e);
        }}
      >
        <div className="pc-inner">
          {!phone && <Ground stage={camera.stage} field={camera.field} ready={camera.dots} busy={busy} reduce={reduce} />}
          <div className="pc-world" ref={camera.world}>
            {!phone && (
              <svg width="1" height="1" className="pc-edges" aria-hidden="true">
                {[...lines]
                  .sort((a, b) => Number(lit.has(a.key)) - Number(lit.has(b.key)))
                  .map((l) => {
                    const t = flow.get(pair(...l.edge));
                    const to = say.get(l.edge[1])?.kind;
                    return (
                      <g
                        key={l.key}
                        style={{ "--kind": to === "service" || !to ? "var(--soft)" : colourOf(to), "--wide": t ? trafficWidth(t.rate) : undefined } as CSSProperties}
                        className={lit.has(l.key) ? "pc-hot" : dimmed ? "pc-quiet" : ""}
                        data-loose={(!declared.has(pair(...l.edge)) || say.get(l.edge[1])?.staged) || undefined}
                        data-bad={!!t?.resets || undefined}
                        onMouseMove={(e) => pointed !== l.key && moved(e) && !drag.current && !quiet && setPointed(l.key)}
                        onMouseLeave={() => setPointed("")}
                        onClick={(e) => {
                          letGo();
                          setLine({ key: l.key, at: pointer(e) });
                        }}
                      >
                        <path className="pc-hit" d={l.d} />
                        <path d={l.d} />
                        <path className="pc-arrow" d={arrow(l)} />
                      </g>
                    );
                  })}
                {drawing && <path d={`M${drawing.from.x},${drawing.from.y}L${drawing.to.x},${drawing.to.y}`} stroke="var(--accent)" strokeWidth="1.5" strokeDasharray="4 3" />}
              </svg>
            )}
            {!phone &&
              labels.map(({ line: l, text, x, y, w, h }) => (
                <code key={l.key} className="pc-label" style={{ "--kind": colourOf(say.get(l.edge[1])!.kind), left: x - w / 2, top: y - h / 2, width: w, height: h, fontSize: h / 1.8 } as CSSProperties}>
                  {text}
                </code>
              ))}
            {!phone && guides.length > 0 && (
              <svg width="1" height="1" className="pc-guides" aria-hidden="true">
                <path d={guides.map(([a, b]) => `M${a.x},${a.y}L${b.x},${b.y}`).join("")} />
              </svg>
            )}
            {marquee && (
              <div
                className="pc-marquee"
                style={{ left: Math.min(marquee.from.x, marquee.to.x), top: Math.min(marquee.from.y, marquee.to.y), width: Math.abs(marquee.to.x - marquee.from.x), height: Math.abs(marquee.to.y - marquee.from.y) }}
              />
            )}
            <div
              className="pc-cards"
              onMouseMove={(e) => {
                const at = e.target as HTMLElement;
                const key = at.closest<HTMLElement>("[data-card-key]")?.dataset.cardKey ?? "";
                const to = at.closest<HTMLElement>("[data-to]")?.dataset.to;
                const edge = to && drawnEdges.find((l) => l.includes(key) && l.includes(to));
                const name = edge ? keyOf(edge) : "";
                if ((hover !== key || pointed !== name) && moved(e) && !drag.current && !quiet && !phone) {
                  setHover(key);
                  setPointed(name);
                }
              }}
              // Nobody waits for this one.
              onMouseLeave={() => !drag.current && startTransition(() => (setHover(""), setPointed("")))}
            >
              {listed.map((s) => (
                <Node
                  key={s.key}
                  says={s}
                  linked={linked.get(s.key) ?? nobody}
                  spent={spend.get(s.key)}
                  at={phone ? undefined : positions[s.key]}
                  size={sizes(s.key)}
                  look={[dimmed && !near.has(s.key) && "quiet", current === s.key && "active", (picked === s.key || selected === s.key || chosen.includes(s.key) || drawing?.onto === s.key) && "selected", (dragging === s.key || (together && chosen.includes(s.key))) && "moving"].filter(Boolean).join(" ")}
                  current={selected === s.key}
                  removes={removes}
                  connects={connects(s.key)}
                  alone={joined && !linked.has(s.key)}
                  marks={marks?.get(s.key)}
                  asks={asks}
                />
              ))}
            </div>
            {/* The place it left, and what's said about it in the middle of that. */}
            {note?.gone && noteAt && !phone && <div className="pc-gone" aria-hidden="true" style={{ width: noteAt.w, height: noteAt.h, left: noteAt.x, top: noteAt.y }} />}
            {note && noteAt && (
              <div ref={noted} className="pc-note pop" data-long={note.stays || !!note.means || !!note.names || undefined} role="status" style={phone ? undefined : { left: noteAt.x + noteAt.w / 2, top: note.gone ? `calc(${noteAt.y + noteAt.h / 2}px - 17px / var(--k, 1))` : noteAt.y + noteAt.h + 8 }}>
                <span>
                  {note.text}
                  {note.means && <span>{note.means}</span>}
                  {note.names && <small>{note.names}</small>}
                </span>
                {note.also && <button type="button" onClick={note.also.run}>{note.also.name}</button>}
                {note.more && <button type="button" onClick={note.more.run}>{note.more.name}</button>}
                {note.undo && <button type="button" onClick={note.gone ? () => off.current.back?.() : note.undo}>Undo</button>}
                {(note.stays || note.close) && (
                  <button type="button" aria-label="Close" onClick={note.close ?? forget}>
                    <X size={14} strokeWidth={1.5} />
                  </button>
                )}
              </div>
            )}
            {phone && traffic.length > 0 && <Calls all={traffic} say={say} />}
            {!phone && children?.(boxOf)}
          </div>
        </div>
      </div>
      {!!all.length && !phone && (
        <footer>
          <button type="button" onClick={() => setFinding(true)}>
            <Search size={15} strokeWidth={1.5} /> Find <kbd>/</kbd>
          </button>
          <span className="pc-right" />
          {tidied !== undefined ? (
            <span className="pc-tidied" role="status">
              {tidied ? "Tidied" : "Already tidy"} {tidied && <button type="button" onClick={tidied}>Undo</button>}
            </span>
          ) : (
            moves && !waits && (
              <button type="button" className="pc-tidy" onClick={tidy}>
                <LayoutGrid size={14} strokeWidth={1.5} /> Tidy
              </button>
            )
          )}
          <div className="pc-zoom" data-show={zoomTools || undefined} onMouseEnter={() => setZoomTools(true)} onMouseLeave={() => setZoomTools(false)}>
            <div>
              <button type="button" aria-label="Zoom out" onClick={() => camera.zoom(0.8)}>
                <Minus size={14} />
              </button>
              <button type="button" className="pc-scale" title="Back to 100%" onClick={() => camera.zoom(1 / camera.view.current.k)}>
                <span ref={camera.scale} />
              </button>
              <button type="button" aria-label="Zoom in" onClick={() => camera.zoom(1.25)}>
                <Plus size={14} />
              </button>
            </div>
            <button type="button" aria-label="Fit" title="Show every card (0)" onClick={() => camera.fit()}>
              <Maximize size={15} strokeWidth={1.5} />
            </button>
          </div>
        </footer>
      )}
      {panel && ends?.[0] && ends[1] && (
        <LinePanel
          from={ends[0]}
          to={ends[1]}
          at={line.at}
          vars={vars(panel.edge)}
          traffic={flow.get(pair(...panel.edge))}
          linked={declared.has(pair(...panel.edge))}
          files={files?.(...panel.edge)}
          close={() => setLine(undefined)}
          go={select}
          disconnect={
            connects(panel.edge[0]) && declared.has(pair(...panel.edge)) && ends[0].kind === "service" && !ends[1].staged
              ? () => {
                  setLine(undefined);
                  unlink(...panel.edge);
                }
              : undefined
          }
        />
      )}
      {rest && (
        <Rest
          key={rest.key + rest.all.length}
          on={rest}
          stay={() => clearTimeout(restTimer.current)}
          leave={() => restIn(180)}
          close={() => restIn(0)}
          go={(key) => {
            restIn(0);
            select(key);
          }}
        />
      )}
      {finding && (
        <Find
          all={all}
          where={name}
          go={(key) => {
            setFinding(false);
            select(key);
          }}
          close={() => {
            setFinding(false);
            camera.stage.current?.focus({ preventScroll: true });
          }}
        />
      )}
      {menued.current && (
        <Suspense fallback={null}>
          <CardMenuAt
            on={menuAt}
            of={(key) => {
              const card = cards.find((c) => c.key === key);
              const says = say.get(key);
              return says && { says, view: card?.type === "placed" ? card.view : undefined };
            }}
            connects={connects}
            close={(by) => {
              // The pointer is over the card then, which the menu had hidden from it: its button stays under the press.
              if (menuAt && shut.closed(by, "nodeType" in menuAt.at ? menuAt.at : undefined)) setHover(menuAt.key);
              setMenuAt(undefined);
            }}
            does={{
              ...menu,
              open,
              connect: (key) => {
                const r = nodeOf(key)!.getBoundingClientRect();
                connect(key, { x: r.right + 8, y: r.top });
              },
            }}
          />
        </Suspense>
      )}
    </div>
  );
}

/** A phone's list has no lines: who calls whom, under the cards. */
function Calls({ all, say }: { all: readonly TrafficLine[]; say: ReadonlyMap<string, Says> }) {
  return (
    <section className="pc-calls">
      <h2>Calls in the last 5 minutes</h2>
      {all.map((t) => (
        <p key={t.from + " " + t.to}>
          <span>{say.get(t.from)?.name} to {say.get(t.to)?.name}</span>
          <small data-bad={t.resets > 0 || undefined}>
            {formatBytes(t.rate)}/s, {t.conns.toLocaleString("en-US")} connection{t.conns !== 1 && "s"}
            {t.resets > 0 && ", " + t.resets.toLocaleString("en-US") + " refused"}
          </small>
        </p>
      ))}
    </section>
  );
}
