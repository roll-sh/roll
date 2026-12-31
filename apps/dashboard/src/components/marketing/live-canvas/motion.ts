import type { RefObject } from "react";
import type { BoardField } from "../../workspace/board-field";
import { drawView } from "../../workspace/canvas/camera";
import type { Point, Positions, Sizes } from "../../workspace/canvas/geometry";
import { arrow, linesOf, type Line } from "../../workspace/canvas/lines";
import { land, type View } from "../../workspace/canvas/place";
import { DOWN, SENT, UP, type Scene } from "./scene";
import { CANVAS, FRAME } from "./story";

/**
 * How the live canvas moves: one loop for everything on it, on transforms and opacity (and the few lines'
 * own paths while a card is dragged), which stops when nothing moves. It keeps the clock too: `t` is how far into its
 * step the scene is, told to React a dozen times a second, while what travels is placed on every frame.
 */

type Spring = { x: number; v: number };
const spring = (x = 0): Spring => ({ x, v: 0 });
/** One step of a damped spring towards `to`: `w` is how quick, `z` how little it swings. True while it moves. */
function pull(s: Spring, to: number, w: number, z: number, dt: number, still = 0.02) {
  const n = Math.max(1, Math.ceil(dt / 0.008));
  const h = dt / n;
  for (let i = 0; i < n; i++) {
    s.v += (w * w * (to - s.x) - 2 * z * w * s.v) * h;
    s.x += s.v * h;
  }
  if (Math.abs(to - s.x) < still && Math.abs(s.v) < still * 10) {
    s.x = to;
    s.v = 0;
    return false;
  }
  return true;
}
const inOut = (p: number) => (p < 0.5 ? 4 * p * p * p : 1 - (-2 * p + 2) ** 3 / 2);
const smooth = (p: number) => p * p * (3 - 2 * p);
const clamp = (n: number, least: number, most: number) => Math.min(most, Math.max(least, n));

type Body = {
  el: HTMLElement;
  home: Point;
  /** From its home, in the world's px. */
  x: Spring;
  y: Spring;
  turn: Spring;
  /** Over the ground: 1 while it's pointed at. */
  lift: Spring;
  /** What lands in it gives it a small push. */
  size: Spring;
  /** Where it hangs before it comes down. */
  from: Point | null;
  since: number;
  /** Where somebody has put it. */
  moved: Point;
};
const POINTS = 33;
type Wire = { g: SVGGElement; line: Line; ends: readonly [string, string]; x: Float32Array; y: Float32Array; vx: Float32Array; vy: Float32Array; base: Float32Array; bent: boolean; drawn: number };
type Walker = { el: HTMLElement; x: Spring; y: Spring };

const size = { w: 308, h: 140 };
const sizes: Sizes = () => size;

/** The same line in points as far apart as each other. */
function even(points: readonly Point[]): Point[] {
  const far = [0];
  for (let i = 1; i < points.length; i++) far.push(far[i - 1] + Math.hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y));
  const all = far[far.length - 1] || 1;
  let j = 1;
  return Array.from({ length: POINTS }, (_, i) => {
    const at = (all * i) / (POINTS - 1);
    while (j < points.length - 1 && far[j] < at) j++;
    const p = (at - far[j - 1]) / (far[j] - far[j - 1] || 1);
    return { x: points[j - 1].x + (points[j].x - points[j - 1].x) * p, y: points[j - 1].y + (points[j].y - points[j - 1].y) * p };
  });
}

/** So many seconds into any step, nothing more happens in it. */
export const SETTLED = 20;

export type Tells = {
  /** The scene is this far on. */
  tick: (t: number) => void;
  /** The step is over. */
  end: () => void;
};

export class Motion {
  /** Seconds into the step, how long that is, and how fast it goes. */
  t = 0;
  ends = 0;
  rate = 1;
  /** The show goes on; `held`: only until what's in the air has landed. */
  playing = false;
  held = false;
  scene: Scene | null = null;
  field: BoardField | null = null;
  /** The middle of each box's lower edge, in the window's px. */
  seats: number[] = [];

  private bodies = new Map<string, Body>();
  private wires = new Map<string, Wire>();
  private walkers = new Map<string, Walker>();
  private run: HTMLElement | null = null;
  private world: HTMLElement | null = null;
  private raf = 0;
  private last = 0;
  private told = 0;
  private hovered = "";
  private held_ = "";
  private landed = new Set<string>();
  private pan = { x: spring(), y: spring(), to: { x: 0, y: 0 } };
  private ground: { x: Spring; y: Spring; k: Spring } | null = null;
  private window = { w: 0, h: 0, stage: 0 };
  private cam: { x: Spring; y: Spring } | null = null;
  /** Somebody looks elsewhere in a window too small for all of it. */
  private looks: Point | null = null;
  private cursor: { x: Spring; y: Spring } | null = null;
  private chat = spring();
  private talked = false;

  constructor(
    private parts: { camera: HTMLElement; stage: HTMLElement; cursor: HTMLElement; talk: RefObject<HTMLElement | null> },
    private tells: Tells,
  ) {}

  destroy() {
    cancelAnimationFrame(this.raf);
    this.raf = 0;
    this.parts.camera.style.transform = "";
  }

  // ── what React has drawn ──

  /** The window's size, and the stage's in it. The camera starts where the picture's is. */
  fit(w: number, h: number, stage: number, from?: Point) {
    const first = !this.cam;
    this.window = { w, h, stage };
    this.parts.stage.style.transform = `scale(${stage / FRAME.width})`;
    if (from) this.cam = { x: spring(from.x), y: spring(from.y) };
    else if (!first && this.scene) {
      const to = this.looking();
      this.cam = { x: spring(to.x), y: spring(to.y) };
    }
    this.write();
    this.wake();
  }

  /** A window too narrow for all of it leaves the sidebar out, as the dashboard does. */
  private get left() {
    const { w, stage } = this.window;
    return stage - w > CANVAS.x * this.scale ? (8 - CANVAS.x) * this.scale : 0;
  }
  private get scale() {
    return this.window.stage / FRAME.width || 1;
  }

  /** A new scene is on the page, in `run`: finds what's new in it and puts it where it starts. */
  sync(scene: Scene, run: HTMLElement) {
    const fresh = run !== this.run;
    if (fresh) {
      this.run = run;
      this.world = run.querySelector<HTMLElement>(".pc-world");
      this.bodies.clear();
      this.wires.clear();
      this.walkers.clear();
      this.landed.clear();
      this.pan.to = { x: 0, y: 0 };
      this.hovered = "";
    }
    this.scene = scene;
    this.ground ??= { x: spring(scene.story.view.x), y: spring(scene.story.view.y), k: spring(scene.story.view.k) };
    this.cursor ??= { x: spring(scene.pointer.x), y: spring(scene.pointer.y) };
    for (const { key } of scene.cards) {
      if (this.bodies.has(key)) continue;
      const el = run.querySelector<HTMLElement>(`[data-card-key="${CSS.escape(key)}"]`);
      if (!el) continue;
      const home = scene.at[key];
      const down = scene.letting.find((l) => l.key === key);
      const body: Body = { el, home, x: spring(), y: spring(), turn: spring(), lift: spring(), size: spring(1), from: null, since: 0, moved: { x: 0, y: 0 } };
      if (down) {
        const a = this.anchor(down.by);
        body.from = { x: a.x - home.x, y: a.y - 24 - size.h / 2 - home.y };
        body.since = down.since;
      }
      this.bodies.set(key, body);
    }
    const lines = linesOf(scene.lines, this.places(), sizes);
    for (const line of lines) {
      if (this.wires.has(line.key)) continue;
      const g = run.querySelector<SVGGElement>(`[data-line="${CSS.escape(line.key)}"]`);
      if (!g) continue;
      this.wires.set(line.key, { g, line, ends: line.edge, x: new Float32Array(POINTS), y: new Float32Array(POINTS), vx: new Float32Array(POINTS), vy: new Float32Array(POINTS), base: new Float32Array(POINTS * 2), bent: false, drawn: fresh ? 1 : 0 });
    }
    for (const v of scene.visitors) {
      const el = this.walkers.has(v.id) ? null : run.querySelector<HTMLElement>(`[data-visitor="${v.id}"]`);
      if (!el) continue;
      const to = this.placeOf(v.place, scene);
      this.walkers.set(v.id, { el, x: spring(to.x + (v.place === 0 ? 70 : 0) / scene.story.view.k), y: spring(v.place === "in" || v.place === "gone" ? to.y : this.below(scene)) });
    }
    for (const id of [...this.walkers.keys()]) if (!scene.visitors.some((v) => v.id === id)) this.walkers.delete(id);
    this.write();
    this.wake();
  }

  private get said() {
    return this.parts.talk.current?.querySelector<HTMLElement>(".lc-talk > div") ?? null;
  }
  /** The chat got taller by so much: it glides up to there. */
  grew(by: number) {
    this.chat.x += by;
    this.write();
    this.wake();
  }

  /** The app's card, where the website comes out of and goes back into. */
  app() {
    const key = this.scene && Object.keys(this.scene.at)[0];
    return (key && this.bodies.get(key)?.el.getBoundingClientRect()) || null;
  }

  // ── where things are ──

  private view(): View {
    const v = this.scene!.story.view;
    return { x: v.x + this.pan.x.x, y: v.y + this.pan.y.x, k: v.k };
  }
  /** A point of the stage, in the world. */
  private inWorld(p: Point): Point {
    const v = this.view();
    return { x: (p.x - CANVAS.x - CANVAS.w / 2 - v.x) / v.k, y: (p.y - CANVAS.y - CANVAS.h / 2 + 26 - v.y) / v.k };
  }
  /** Where a rope hangs from: the lower edge of a box, over the window's top. */
  private anchor(by: number): Point {
    const x = this.seats[by] ?? this.window.w / 2;
    return this.inWorld({ x: (x - (this.cam?.x.x ?? 0)) / this.scale, y: -(this.cam?.y.x ?? 0) / this.scale - 4 });
  }
  private below(scene: Scene) {
    return (FRAME.height - CANVAS.y - CANVAS.h / 2 + 26 - scene.story.view.y + 60) / scene.story.view.k;
  }
  /** Before the app's card, one after the other; behind it; or down where they came from. */
  private placeOf(place: number | "in" | "gone", scene: Scene): Point {
    const key = Object.keys(scene.at)[0];
    const body = this.bodies.get(key);
    const app = { x: scene.at[key].x + (body?.x.x ?? 0), y: scene.at[key].y + (body?.y.x ?? 0) };
    const { k } = scene.story.view;
    if (place === "in") return { x: app.x, y: app.y + 20 };
    if (place === "gone") return { x: app.x - 130 / k, y: this.below(scene) };
    return { x: app.x + (place * 84) / k, y: app.y + size.h / 2 + 52 / k };
  }
  private places(): Positions {
    const all: Positions = {};
    for (const [key, b] of this.bodies) all[key] = { x: b.home.x + b.x.x, y: b.home.y + b.y.x };
    return all;
  }
  private looking(): Point {
    const { w, h, stage } = this.window;
    const f = this.scene!.focus;
    const s = this.scale;
    return { x: clamp(w / 2 - f.x * s, w - stage, this.left), y: clamp(h / 2 - f.y * s, h - stage / 2, 0) };
  }

  // ── somebody's hand ──

  hover(key: string) {
    if (this.hovered === key) return;
    this.hovered = key;
    this.wake();
  }
  /** Picks up a card, or the ground (""). What's returned moves it by so much of the screen, and lets go. */
  grab(key: string) {
    const b = this.bodies.get(key);
    const from = b ? { ...b.moved } : { x: this.pan.x.x, y: this.pan.y.x };
    const cam = this.cam && { x: this.cam.x.x, y: this.cam.y.x };
    // Narrower than the stage, the window itself looks elsewhere.
    const through = !b && this.window.stage > this.window.w + 1 && cam;
    this.held_ = key;
    let speed = { x: 0, y: 0 };
    let was = { x: 0, y: 0, at: performance.now() };
    return {
      move: (dx: number, dy: number) => {
        const now = performance.now();
        const dt = Math.max(1, now - was.at) / 1000;
        speed = { x: speed.x * 0.6 + ((dx - was.x) / dt) * 0.4, y: speed.y * 0.6 + ((dy - was.y) / dt) * 0.4 };
        was = { x: dx, y: dy, at: now };
        const s = this.scale;
        if (b) {
          const by = s * this.scene!.story.view.k;
          b.moved = this.kept(b, { x: from.x + dx / by, y: from.y + dy / by });
        } else if (through) {
          const { w, h, stage } = this.window;
          this.looks = { x: clamp(through.x + dx, w - stage, this.left), y: clamp(through.y + dy, h - stage / 2, 0) };
        } else this.pan.to = { x: soft(from.x + dx / s, 300), y: soft(from.y + dy / s, 170) };
        this.wake();
      },
      drop: () => {
        this.held_ = "";
        if (performance.now() - was.at > 80) speed = { x: 0, y: 0 };
        if (b) {
          const all: Positions = {};
          for (const [k, o] of this.bodies) all[k] = { x: o.home.x + o.moved.x, y: o.home.y + o.moved.y };
          const to = land([key], all, sizes)[key];
          b.moved = this.kept(b, { x: to.x - b.home.x, y: to.y - b.home.y });
        } else if (through && this.looks) {
          const { w, stage } = this.window;
          this.looks = { x: clamp(this.looks.x + speed.x * 0.18, w - stage, this.left), y: this.looks.y };
        } else if (!b) this.pan.to = { x: clamp(this.pan.to.x + speed.x * 0.12, -240, 240), y: clamp(this.pan.to.y + speed.y * 0.12, -130, 130) };
        this.wake();
      },
    };
  }
  /** Not off the canvas. */
  private kept(b: Body, moved: Point): Point {
    const least = this.inWorld({ x: CANVAS.x + 40, y: CANVAS.y + 40 });
    const most = this.inWorld({ x: CANVAS.x + CANVAS.w - 40, y: CANVAS.y + CANVAS.h - 70 });
    return { x: clamp(b.home.x + moved.x, least.x, most.x) - b.home.x, y: clamp(b.home.y + moved.y, least.y, most.y) - b.home.y };
  }
  tidy() {
    for (const b of this.bodies.values()) b.moved = { x: 0, y: 0 };
    this.back();
  }
  /** The show goes on: it looks at it again. */
  back() {
    this.pan.to = { x: 0, y: 0 };
    this.looks = null;
    this.wake();
  }

  // ── the loop ──

  wake() {
    if (this.raf || !this.scene) return;
    this.last = 0;
    this.raf = requestAnimationFrame(this.frame);
  }

  /** What's in the air lands, also when somebody has stopped the show. */
  private get rolls() {
    const s = this.scene!;
    return this.playing && (this.t < SETTLED || this.ends < Infinity) && (!this.held || s.ropes.length > 0 || s.sends.length > 0 || s.visitors.some((v) => typeof v.place === "number"));
  }

  private frame = (now: number) => {
    this.raf = 0;
    const dt = this.last ? Math.min(0.05, (now - this.last) / 1000) : 1 / 60;
    this.last = now;
    const rolls = this.rolls;
    if (rolls) {
      // Looking at one thing after the other takes longer than seeing them all.
      this.t += dt * this.rate * (this.window.stage > this.window.w * 1.5 ? 0.8 : 1);
      if (this.t >= this.ends && !this.held) {
        this.tells.end();
        this.told = 0;
      } else if (now - this.told > 90) {
        this.told = now;
        this.tells.tick(this.t);
      }
    }
    const moves = this.step(dt);
    this.write();
    if (moves || this.rolls) this.raf ||= requestAnimationFrame(this.frame);
    else this.last = 0;
  };

  private step(dt: number) {
    const scene = this.scene!;
    let moves = false;
    const on = (still: boolean) => (moves = still || moves);
    let shifted = this.held_ !== "";

    for (const [key, b] of this.bodies) {
      if (b.from) {
        const p = clamp((this.t - b.since) / DOWN, 0, 1);
        b.x.x = b.from.x * (1 - smooth(p));
        b.y.x = b.from.y * (1 - inOut(p) * 0.55 - smooth(p) * 0.45);
        // It hangs askew, and swings a little.
        b.turn.x = (b.from.x > 0 ? -1 : 1) * Math.min(5, Math.abs(b.from.x) / 40) * (1 - p) * Math.cos(p * 5);
        if (p >= 1) {
          b.from = null;
          b.x.x = b.y.x = 0;
          b.size.v = -0.55;
          this.field?.ripple(b.home);
        }
        on(p < 1);
      } else {
        const mine = this.held_ === key;
        const going = [on(pull(b.x, b.moved.x, mine ? 42 : 15, mine ? 1 : 0.82, dt)), on(pull(b.y, b.moved.y, mine ? 42 : 15, mine ? 1 : 0.82, dt))];
        shifted ||= going[0] || going[1];
        on(pull(b.turn, 0, 14, 0.8, dt));
      }
      on(pull(b.lift, this.held_ === key ? 1.6 : this.hovered === key ? 1 : 0, 18, 0.9, dt, 0.004));
      on(pull(b.size, 1, 20, 0.55, dt, 0.0006));
    }

    for (const s of scene.sends) {
      const to = s.edge.split(" ")[1];
      if (this.t >= s.since + SENT - 0.04 && !this.landed.has(s.id)) {
        this.landed.add(s.id);
        const b = this.bodies.get(to);
        if (b) b.size.v += 0.5;
      }
      on(true);
    }

    for (const v of scene.visitors) {
      const w = this.walkers.get(v.id);
      if (!w) continue;
      const to = this.placeOf(v.place, scene);
      on(pull(w.x, to.x, 7.5, 0.95, dt, 0.1));
      on(pull(w.y, to.y, v.place === "in" ? 10 : 6.5, 0.95, dt, 0.1));
    }

    const g = this.ground!;
    const v = scene.story.view;
    for (const axis of ["x", "y"] as const) {
      const loose = this.held_ === "" && this.pan.to[axis] === 0;
      on(pull(this.pan[axis], this.pan.to[axis], loose ? 9 : 26, 1, dt));
      on(pull(g[axis], v[axis], 8, 1, dt));
    }
    on(pull(g.k, v.k, 8, 1, dt, 0.0005));
    on(pull(this.chat, 0, 13, 1, dt));
    if (this.cursor) {
      on(pull(this.cursor.x, scene.pointer.x, 8, 1, dt, 0.1));
      on(pull(this.cursor.y, scene.pointer.y, 7, 1, dt, 0.1));
    }
    if (this.cam) {
      const to = this.looks ?? this.looking();
      const quick = this.looks ? 24 : 3.6;
      on(pull(this.cam.x, to.x, quick, 1, dt, 0.1));
      on(pull(this.cam.y, to.y, quick, 1, dt, 0.1));
    }
    this.bend(shifted, dt, on);
    return moves;
  }

  /** The lines hang on to their cards, and come after them a little. */
  private bend(shifted: boolean, dt: number, on: (moves: boolean) => boolean) {
    const some = [...this.wires.values()];
    for (const w of some)
      if (w.drawn < 1) {
        w.drawn = Math.min(1, w.drawn + dt / 0.5);
        on(true);
      }
    if (!shifted && !some.some((w) => w.bent)) return;
    const at = this.places();
    const lines = new Map(linesOf(this.scene!.lines, at, sizes, shifted ? Object.keys(at) : []).map((l) => [l.key, l]));
    for (const w of some) {
      const line = lines.get(w.line.key);
      if (!line) continue;
      const to = even(line.points);
      const [a, b] = [at[w.ends[0]], at[w.ends[1]]];
      const starts = !w.bent;
      if (starts) even(w.line.points).forEach((p, i) => ((w.x[i] = p.x), (w.y[i] = p.y)));
      let far = 0;
      for (let i = 0; i < POINTS; i++) {
        const u = i / (POINTS - 1);
        const bx = a.x + (b.x - a.x) * u,
          by = a.y + (b.y - a.y) * u;
        if (starts) {
          w.base[2 * i] = bx;
          w.base[2 * i + 1] = by;
          w.vx[i] = w.vy[i] = 0;
        }
        const slack = Math.sin(Math.PI * u) * 0.55;
        // Its ends go with the cards, its middle stays behind and swings after them.
        w.x[i] += (bx - w.base[2 * i]) * (1 - slack);
        w.y[i] += (by - w.base[2 * i + 1]) * (1 - slack);
        w.base[2 * i] = bx;
        w.base[2 * i + 1] = by;
        const k = 30 - 20 * Math.sin(Math.PI * u);
        const n = Math.ceil(dt / 0.008);
        for (let j = 0; j < n; j++) {
          const h = dt / n;
          w.vx[i] += (k * k * (to[i].x - w.x[i]) - 1.35 * k * w.vx[i]) * h;
          w.vy[i] += (k * k * (to[i].y - w.y[i]) - 1.35 * k * w.vy[i]) * h;
          w.x[i] += w.vx[i] * h;
          w.y[i] += w.vy[i] * h;
        }
        far = Math.max(far, Math.abs(to[i].x - w.x[i]) + Math.abs(to[i].y - w.y[i]) + (Math.abs(w.vx[i]) + Math.abs(w.vy[i])) * 0.05);
      }
      w.line = line;
      w.bent = shifted || far > 0.15;
      if (w.bent) on(true);
      const [hit, path, head] = w.g.children;
      let d = line.d;
      if (w.bent) {
        d = `M${w.x[0].toFixed(1)},${w.y[0].toFixed(1)}`;
        for (let i = 1; i < POINTS; i++) d += `L${w.x[i].toFixed(1)},${w.y[i].toFixed(1)}`;
      }
      hit.setAttribute("d", d);
      path.setAttribute("d", d);
      head.setAttribute("d", arrow(w.bent ? { ...line, to: { x: w.x[POINTS - 1], y: w.y[POINTS - 1] } } : line));
    }
  }

  /** Where a line is, `u` of the way along it. */
  private along(w: Wire, u: number): Point {
    if (w.bent) {
      const at = u * (POINTS - 1);
      const i = Math.min(POINTS - 2, Math.floor(at));
      return { x: w.x[i] + (w.x[i + 1] - w.x[i]) * (at - i), y: w.y[i] + (w.y[i + 1] - w.y[i]) * (at - i) };
    }
    const all = w.line.points;
    const at = u * (all.length - 1);
    const i = Math.min(all.length - 2, Math.floor(at));
    return { x: all[i].x + (all[i + 1].x - all[i].x) * (at - i), y: all[i].y + (all[i + 1].y - all[i].y) * (at - i) };
  }

  private write() {
    const scene = this.scene;
    if (!scene || !this.run || !this.world) return;
    drawView(this.world, this.view());
    if (this.ground && this.field) {
      const g = this.ground;
      this.field.setView({ x: CANVAS.w / 2 + g.x.x + this.pan.x.x, y: CANVAS.h / 2 - 26 + g.y.x + this.pan.y.x, k: g.k.x });
    }
    for (const b of this.bodies.values()) {
      if (b.from && this.t < b.since + 0.001) b.x.x = b.from.x, (b.y.x = b.from.y);
      const s = b.size.x + b.lift.x * 0.014;
      const still = !b.x.x && !b.y.x && !b.turn.x && !b.lift.x && s === 1;
      b.el.style.transform = still ? "" : `translate(${b.x.x.toFixed(2)}px,${(b.y.x - b.lift.x * 4).toFixed(2)}px) rotate(${b.turn.x.toFixed(3)}deg) scale(${s.toFixed(4)})`;
    }
    for (const w of this.wires.values()) {
      const [, path, head] = w.g.children as unknown as SVGPathElement[];
      if (w.drawn < 1) {
        path.setAttribute("pathLength", "1");
        path.style.strokeDasharray = "1 1";
        path.style.strokeDashoffset = String(1 - smooth(w.drawn));
        path.style.opacity = w.drawn > 0.02 ? "" : "0";
        head.style.opacity = String(clamp((w.drawn - 0.8) * 5, 0, 1));
      } else if (path.style.strokeDasharray) {
        path.removeAttribute("pathLength");
        path.style.strokeDasharray = path.style.strokeDashoffset = path.style.opacity = head.style.opacity = "";
      }
    }
    for (const r of scene.ropes) {
      const g = this.run.querySelector<SVGGElement>(`[data-rope="${CSS.escape(r.key)}"]`);
      const b = this.bodies.get(r.key);
      if (!g || !b) continue;
      const a = this.anchor(r.by);
      const back = clamp((this.t - r.since - DOWN) / UP, 0, 1);
      const top = { x: b.home.x + b.x.x + Math.sin((b.turn.x * Math.PI) / 180) * (size.h / 2), y: b.home.y + b.y.x - size.h / 2 };
      const e = back * back;
      const end = { x: top.x + (a.x - top.x) * e, y: top.y + (a.y - top.y) * e };
      // Let go of, it swings on its way up.
      const slack = Math.sin(back * Math.PI) * 26 * (a.x > top.x ? 1 : -1);
      g.children[0].setAttribute("d", `M${a.x.toFixed(1)},${a.y.toFixed(1)}Q${((a.x + end.x) / 2 + slack).toFixed(1)},${((a.y + end.y) / 2 + 6).toFixed(1)} ${end.x.toFixed(1)},${end.y.toFixed(1)}`);
      g.children[1].setAttribute("transform", `translate(${end.x.toFixed(1)} ${end.y.toFixed(1)})`);
    }
    for (const s of scene.sends) {
      const el = this.run.querySelector<SVGGElement>(`[data-send="${s.id}"]`);
      const w = this.wires.get(s.edge);
      if (!el || !w) continue;
      const p = clamp((this.t - s.since) / SENT, 0, 1);
      const at = this.along(w, smooth(p));
      // It comes out of one card and goes into the other.
      const grown = Math.min(1, p * 7, (1 - p) * 7);
      el.setAttribute("transform", `translate(${at.x.toFixed(1)} ${at.y.toFixed(1)}) scale(${(grown / scene.story.view.k).toFixed(3)})`);
    }
    for (const w of this.walkers.values()) {
      // They hop as they go.
      const speed = Math.hypot(w.x.v, w.y.v) * scene.story.view.k;
      const hop = Math.abs(Math.sin((w.x.x + w.y.x) / 24)) * Math.min(1, speed / 260) * 9;
      w.el.style.transform = `translate(${w.x.x.toFixed(1)}px,${(w.y.x - hop).toFixed(1)}px) scale(${(1 / scene.story.view.k).toFixed(3)}) rotate(${clamp(w.x.v / 60, -9, 9).toFixed(1)}deg)`;
    }
    if (this.cursor) this.parts.cursor.style.transform = `translate(${this.cursor.x.x.toFixed(1)}px,${this.cursor.y.x.toFixed(1)}px)`;
    const said = this.chat.x || this.talked ? this.said : null;
    if (said) said.style.transform = this.chat.x ? `translateY(${this.chat.x.toFixed(1)}px)` : "";
    this.talked = !!this.chat.x;
    if (this.cam) this.parts.camera.style.transform = this.window.stage > this.window.w + 1 || this.window.stage / 2 > this.window.h + 1 ? `translate(${this.cam.x.x.toFixed(2)}px,${this.cam.y.x.toFixed(2)}px)` : "";
  }
}

/** Follows the hand up to about `most`, ever less. */
const soft = (n: number, most: number) => most * Math.tanh(n / most);
