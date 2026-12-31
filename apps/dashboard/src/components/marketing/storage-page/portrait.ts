import { Head } from "../building/head";
import { clamp, lerp, still } from "../building/ticker";
import { BOTS } from "./bots";
import { disc, inOut, MONO, oval, sheetOf, TAU, txt, unit, type G } from "./draw";
import type { Placed } from "./sprite";
import { Stage, type Listen } from "./stage";

/** The picture, in its own units. */
const PW = 560;
const PH = 690;
const NAME = "kit-portrait.png";
/** Room around it for its shadow. */
const ROOM = 90;
/** How far the big one is turned. */
const TILT = 0.02;
/** The most older ones that lie under it. */
const KEPT = 6;

type Point = [x: number, y: number];

/** The picture as it was saved once: what was drawn on it. */
interface Version extends Placed {
  ink: HTMLCanvasElement;
  scale: number;
  /** When it was saved over, on the scene's clock and on the wall's. */
  at: number;
  gone: number;
  first: boolean;
}

const curl = (side: number, drop: number): Point[] => {
  const k: Point[] = [[4, 428 + drop], [40, 446 + drop * 0.7], [84, 442 + drop * 0.4], [122, 412], [136, 384], [120, 372], [110, 386]];
  return Array.from({ length: 25 }, (_, i) => {
    const t = (i / 24) * (k.length - 1);
    const j = Math.min(k.length - 2, Math.floor(t));
    const f = t - j;
    const p = (n: number) => k[clamp(n, 0, k.length - 1)];
    const on = (c: 0 | 1) => {
      const [a, b, d, e] = [p(j - 1)[c], p(j)[c], p(j + 1)[c], p(j + 2)[c]];
      return 0.5 * (2 * b + (d - a) * f + (2 * a - 5 * b + 4 * d - e) * f * f + (3 * b - a - 3 * d + e) * f * f * f);
    };
    return [280 + side * on(0), on(1)];
  });
};
const lens = (cx: number): Point[] =>
  Array.from({ length: 30 }, (_, i) => {
    const a = -0.4 + (i / 28) * TAU;
    return [cx + Math.cos(a) * 56, 346 + Math.sin(a) * 58];
  });
/** What draws itself on Kit when somebody asks. */
const DOODLES: Point[][][] = [
  [curl(-1, 0), curl(1, 0), curl(1, 13).slice(0, 13), curl(-1, 13).slice(0, 13)],
  [lens(215), lens(345), [[270, 336], [280, 330], [290, 336]], [[160, 334], [102, 306]], [[400, 334], [458, 306]]],
  [[[190, 426], [230, 452], [280, 462], [330, 452], [370, 426]], [[226, 450], [238, 484], [254, 458]], [[306, 458], [322, 484], [334, 450]]],
];
interface Stroke {
  x: number;
  y: number;
  /** The pen is on the paper on its way here. */
  on: boolean;
}

/** A picture you draw on. Lifting the pen saves over it, and the one before stays underneath. */
export class Portrait extends Stage {
  private tall = false;
  private k = 1;
  private px = 0;
  private py = 0;
  private small = 0.27;
  /** The print with everything on it but Kit's face and the ink. */
  private base: HTMLCanvasElement | null = null;
  private readonly ink = this.blank();
  private first = true;
  private pile: Version[] = [];
  private fly: { v: Version; t: number } | null = null;
  private cur: Point | null = null;
  private saveAt = 0;
  private hot: Version | null = null;
  private auto: { path: Stroke[]; i: number; wait: number } | null = null;
  private nth = 0;
  private next: "draw" | "back" | "done" = "draw";
  private aloneAt = 2.2;
  private leaveAt = 0;
  private readonly pen = { x: 0, y: 0, on: false };
  private readonly kit = new Head(BOTS.kit.seed, BOTS.kit.color, "idle");
  /** Kit as every older one has it. */
  private readonly posed = new Head(BOTS.kit.seed, BOTS.kit.color, "idle");

  constructor(
    canvas: HTMLCanvasElement,
    private readonly tell: (said: string) => void,
  ) {
    super(canvas);
  }

  private blank() {
    const [c, g] = sheetOf(PW * 1.5, PH * 1.5);
    g?.scale(1.5, 1.5);
    return c;
  }
  private copy() {
    const c = this.blank();
    c.getContext("2d")?.drawImage(this.ink, 0, 0, PW, PH);
    return c;
  }

  protected build() {
    const { W, H, D } = this;
    const tall = (this.tall = W < 900);
    this.k = tall ? Math.min((W - 48) / PW, (H - 190) / PH) : Math.min((H - 96) / PH, (W * 0.5) / PW);
    this.px = tall ? W / 2 : W * 0.71;
    this.py = tall ? 20 + (PH * this.k) / 2 : H / 2;
    this.small = tall ? 0.19 * Math.min(W / 390, 1.4) : 0.27;
    const s = this.k * D;
    const [c, g] = sheetOf((PW + ROOM * 2) * s, (PH + ROOM * 2) * s);
    this.base = c;
    if (!g) return;
    g.scale(s, s);
    g.translate(ROOM, ROOM);
    g.shadowColor = this.look.dark ? "rgba(0,0,0,.6)" : "rgba(0,0,0,.25)";
    g.shadowBlur = 60 * D;
    g.shadowOffsetY = 24 * D;
    g.fillStyle = "#fbfaf6";
    g.fillRect(0, 0, PW, PH);
    g.shadowColor = "transparent";
    g.save();
    g.beginPath();
    g.rect(16, 16, PW - 32, PH - 66);
    g.clip();
    g.fillStyle = "#3a3a3a";
    g.fillRect(0, 0, PW, PH);
    g.fillStyle = "#323232";
    for (let x = 16; x < PW; x += 44) g.fillRect(x, 0, 22, PH);
    g.fillStyle = "#141414";
    g.beginPath();
    g.moveTo(30, PH);
    g.bezierCurveTo(40, 560, 150, 520, 280, 520);
    g.bezierCurveTo(410, 520, 520, 560, 530, PH);
    g.fill();
    for (const y of [592, 628]) disc(g, 280, y, 8, "#bdbdbd");
    g.restore();
    for (let r = 0; r < 2; r++) {
      for (let i = 0; i < 17; i++) {
        const a = Math.PI * (0.02 + (i / 16) * 0.96);
        oval(g, 280 - Math.cos(a) * (206 - r * 40), 476 + Math.sin(a) * (76 - r * 20), 27, 21, 0, r ? "#fbfbfb" : i % 2 ? "#dedede" : "#efefef");
        g.lineWidth = 2;
        g.strokeStyle = "rgba(60,60,60,.28)";
        g.stroke();
      }
    }
    txt(g, NAME, 18, PH - 20, 19, { f: MONO, c: "#5d5f5c" });
  }

  protected ready() {
    if (!still()) return;
    // A still has a history already.
    for (const n of [0, 1]) this.scribble(DOODLES[n]);
    this.nth = 2;
  }

  /** Where the `i`th of `n` older ones lies. */
  private slot(i: number, n: number): Placed {
    const { W, H, small, tall } = this;
    const w = PW * small;
    const r = (((i * 7) % 5) - 2) * (tall ? 0.03 : 0.035);
    const x0 = tall ? 24 : 48;
    const room = tall ? W - 48 - w : W * 0.71 - (PW * this.k) / 2 - 90 - w;
    return { x: x0 + w * 0.5 + i * Math.min(w * (tall ? 0.82 : 0.74), room / Math.max(1, n - 1)), y: H - (PH * small) / 2 - (tall ? 30 : 76), r };
  }

  // ── saving, and putting back ──

  private save() {
    this.saveAt = 0;
    this.keep(this.under);
    this.under = this.copy();
    this.first = false;
    const n = this.pile.length;
    this.tell(`Saved. ${n === 1 ? "The old one is" : `${n} older ones are`} still here.`);
  }
  /** The saved one, that's on top now. */
  private under = this.blank();
  private keep(ink: HTMLCanvasElement) {
    this.pile.push({ ink, first: this.first, x: this.px, y: this.py, r: TILT, scale: this.k, at: this.clock, gone: Date.now() });
    if (this.pile.length > KEPT) this.pile.splice(this.pile.findIndex((v) => !v.first), 1);
  }
  private restore(v: Version | undefined) {
    if (this.saveAt) this.save();
    if (this.cur || this.fly || !v || !this.pile.includes(v)) return;
    this.pile.splice(this.pile.indexOf(v), 1);
    this.keep(this.under);
    this.under = v.ink;
    this.first = v.first;
    this.hot = null;
    this.fly = { v: { ...v }, t: 0 };
    this.tell(`$ roll storage restore assets/${NAME} --at ${v.gone}`);
    this.change();
  }
  private landed(v: Version) {
    const g = this.ink.getContext("2d");
    g?.clearRect(0, 0, PW, PH);
    g?.drawImage(v.ink, 0, 0, PW, PH);
    this.fly = null;
  }

  // ── the pen ──

  private stroke(a: Point, b: Point) {
    const g = this.ink.getContext("2d");
    if (!g) return;
    g.lineCap = "round";
    g.lineWidth = 15;
    g.strokeStyle = "#15101d";
    g.beginPath();
    g.moveTo(...a);
    g.lineTo(b[0] + 0.01, b[1]);
    g.stroke();
  }
  private scribble(strokes: Point[][]) {
    for (const s of strokes) s.forEach((p, i) => this.stroke(s[i - 1] ?? p, p));
    this.save();
    this.change();
  }
  private scrawl(n: number) {
    const strokes = DOODLES[n % DOODLES.length];
    if (still()) return this.scribble(strokes);
    const path = strokes.flatMap((s) =>
      s.flatMap((p, i): Stroke[] => {
        const a = s[i - 1] ?? p;
        return [1, 2, 3].map((j) => ({ x: lerp(a[0], p[0], j / 3), y: lerp(a[1], p[1], j / 3), on: i > 0 }));
      }),
    );
    this.leaveAt = 0;
    this.auto = { path, i: 0, wait: 0.5 };
  }
  private local(x: number, y: number): Point {
    const c = Math.cos(TILT);
    const s = Math.sin(TILT);
    const dx = x - this.px;
    const dy = y - this.py;
    return [(dx * c + dy * s) / this.k + PW / 2, (dy * c - dx * s) / this.k + PH / 2];
  }
  private outer([x, y]: Point): Point {
    const c = Math.cos(TILT);
    const s = Math.sin(TILT);
    const a = (x - PW / 2) * this.k;
    const b = (y - PH / 2) * this.k;
    return [this.px + a * c - b * s, this.py + a * s + b * c];
  }
  private inside(x: number, y: number) {
    const [a, b] = this.local(x, y);
    return a > 16 && b > 16 && a < PW - 16 && b < PH - 50;
  }
  private face(x: number, y: number) {
    const [a, b] = this.local(x, y);
    return Math.hypot(a - 280, (b - 330) * 0.9) < 225;
  }

  private autoTick(dt: number) {
    const { auto, pen, clock } = this;
    if (auto) {
      pen.on = true;
      this.dirty = true;
      if (auto.wait > 0) {
        const to = auto.path[Math.min(auto.i, auto.path.length - 1)];
        const [x, y] = this.outer([to.x, to.y]);
        auto.wait -= dt;
        pen.x += (x - pen.x) * Math.min(1, dt * 9);
        pen.y += (y - pen.y) * Math.min(1, dt * 9);
        return;
      }
      for (let n = Math.max(1, Math.round(dt * 150)); n > 0 && auto.i < auto.path.length; n--) {
        const p = auto.path[auto.i];
        const was = auto.path[auto.i - 1];
        if (p.on && was) this.stroke([was.x, was.y], [p.x, p.y]);
        [pen.x, pen.y] = this.outer([p.x, p.y]);
        const next = auto.path[++auto.i];
        if (next && !next.on && Math.hypot(next.x - p.x, next.y - p.y) > 14) {
          auto.wait = 0.16;
          break;
        }
      }
      if (auto.i < auto.path.length) return;
      this.auto = null;
      this.saveAt = clock + 0.7;
      this.leaveAt = clock + 0.5;
      this.aloneAt = clock + 3.8;
      return;
    }
    if (this.leaveAt && clock > this.leaveAt) {
      pen.on = false;
      this.leaveAt = 0;
    }
    if (!this.alone) this.aloneAt = Math.max(this.aloneAt, clock + 1.2);
    if (clock < this.aloneAt || this.next === "done" || this.saveAt || this.fly) return;
    if (this.next === "draw") {
      this.next = "back";
      this.from(PW * this.k * 0.62, 60);
      this.scrawl(this.nth++);
    } else {
      this.next = "done";
      this.restore(this.pile[0]);
    }
  }
  /** The pen comes in from beside the picture. */
  private from(dx: number, dy: number) {
    this.pen.x = this.px + dx;
    this.pen.y = this.py + dy;
  }
  private mine() {
    this.touched = true;
    if (this.auto) {
      this.auto = null;
      this.saveAt = this.clock + 0.7;
    }
    this.leaveAt = 0;
  }

  // ── what the page's own buttons do ──

  doodle() {
    if (!this.open || this.auto || this.cur || this.fly) return;
    this.touched = true;
    if (this.saveAt) this.save();
    this.from(200, 0);
    this.scrawl(this.nth++);
    this.change();
  }
  putBack() {
    if (!this.open || this.auto || this.cur) return;
    this.touched = true;
    if (this.saveAt) this.save();
    if (this.first && this.pile.length === 0) return this.tell("This is the first one. Draw on it.");
    if (this.first) return this.tell("The first one is back already.");
    this.restore(this.pile.find((v) => v.first));
  }

  // ── drawing ──

  protected tick(dt: number, now: number) {
    this.autoTick(dt);
    if (this.saveAt && this.clock > this.saveAt) this.save();
    const { pen, kit, px, py, k, pile } = this;
    const dx = (pen.on ? pen.x : px - 30) - px;
    const dy = (pen.on ? pen.y : py) - (py - 30 * k);
    const q = Math.hypot(dx, dy) || 1;
    const f = Math.min(1, q / (200 * k));
    // Kit watches the pen.
    kit.gaze = { x: (dx / q) * f, y: (dy / q) * f };
    kit.step(now, dt);
    pile.forEach((v, i) => {
      const s = this.slot(i, pile.length);
      const e = still() ? 1 : Math.min(1, dt * 8);
      v.x += (s.x - v.x) * e;
      v.y += (s.y - (v === this.hot ? 14 : 0) - v.y) * e;
      v.r += (s.r - v.r) * e;
      v.scale += (this.small - v.scale) * e;
    });
    if (this.fly) {
      this.fly.t += still() ? 1 : dt / 0.6;
      if (this.fly.t >= 1) this.landed(this.fly.v);
    }
    this.dirty = true;
  }

  private picture(g: G, ink: HTMLCanvasElement, at: Placed, scale: number, kit: Head) {
    if (!this.base) return;
    g.save();
    g.translate(at.x, at.y);
    g.rotate(at.r);
    g.scale(scale, scale);
    g.translate(-PW / 2, -PH / 2);
    g.drawImage(this.base, -ROOM, -ROOM, PW + ROOM * 2, PH + ROOM * 2);
    kit.draw(g, 280, 316, 440);
    g.beginPath();
    g.rect(16, 16, PW - 32, PH - 66);
    g.clip();
    g.drawImage(ink, 0, 0, PW, PH);
    g.restore();
  }
  protected draw(g: G) {
    const { W, H, D, px, py, k, pile, fly, tall } = this;
    g.setTransform(D, 0, 0, D, 0, 0);
    g.clearRect(0, 0, W, H);
    // The one that's being replaced is on its way to the pile already.
    if (!fly) this.picture(g, this.ink, { x: px, y: py, r: TILT }, k, this.kit);
    for (const v of pile) this.picture(g, v.ink, v, v.scale, this.posed);
    pile.forEach((v, i) => {
      if (Math.abs(v.x - this.slot(i, pile.length).x) > 14 || Math.abs(v.scale - this.small) > 0.02) return;
      const s = Math.round(this.clock - v.at);
      txt(g, s < 3 ? "just now" : s < 60 ? `${s} s ago` : `${Math.floor(s / 60)} min ago`, v.x, H - (tall ? 4 : 42), tall ? 10.5 : 12.5, { f: MONO, c: v === this.hot ? this.look.fg : this.look.muted, a: "center" });
    });
    if (fly) {
      const e = inOut(unit(fly.t));
      const { v } = fly;
      this.picture(g, v.ink, { x: lerp(v.x, px, e), y: lerp(v.y, py, e) - Math.sin(e * Math.PI) * 60, r: lerp(v.r, TILT, e) }, lerp(v.scale, k, e), this.kit);
    }
    if (this.pen.on) this.drawPen(g);
  }
  private drawPen(g: G) {
    const up = this.cur || (this.auto && this.auto.wait <= 0) ? 0 : 1;
    const s = Math.max(0.7, this.k);
    const bar = (x: number, y: number, w: number, h: number, r: number, color: string) => {
      g.fillStyle = color;
      g.beginPath();
      g.roundRect(x, y, w, h, r);
      g.fill();
    };
    g.save();
    g.translate(this.pen.x + up * 5, this.pen.y - up * 8);
    g.rotate(0.62);
    g.scale(s, s);
    g.fillStyle = "#15101d";
    g.beginPath();
    for (const [x, y] of [[-5, -2], [5, -6], [7, -22], [-7, -22]]) g.lineTo(x, y);
    g.fill();
    bar(-11, -46, 22, 26, 4, "#ededed");
    bar(-14, -170, 28, 128, 6, "#4c8dff");
    bar(-9, -162, 5, 112, 0, "rgba(255,255,255,.3)");
    bar(-14, -178, 28, 16, 5, "#15101d");
    g.restore();
  }

  // ── input ──

  protected listen(on: Listen) {
    const { canvas, pen } = this;
    const older = (x: number, y: number) => [...this.pile].reverse().find((v) => Math.abs(x - v.x) < (PW * v.scale) / 2 && Math.abs(y - v.y) < (PH * v.scale) / 2) ?? null;
    // A finger on Kit's face draws; anywhere else it scrolls the page.
    on(
      "touchstart",
      (e) => {
        if (this.face(...this.at(e.touches[0]))) e.preventDefault();
      },
      { passive: false },
    );
    on("pointerdown", (e) => {
      if (e.button) return;
      const [x, y] = this.at(e);
      const v = older(x, y);
      if (v) {
        this.mine();
        return this.restore(v);
      }
      if (this.fly || !this.inside(x, y) || (e.pointerType !== "mouse" && !this.face(x, y))) return;
      this.mine();
      Object.assign(pen, { x, y, on: true });
      this.saveAt = 0;
      this.cur = this.local(x, y);
      this.stroke(this.cur, this.cur);
      canvas.setPointerCapture(e.pointerId);
      this.change();
    });
    on("pointermove", (e) => {
      const [x, y] = this.at(e);
      if (this.cur) {
        for (const c of e.getCoalescedEvents?.() ?? [e]) {
          const to = this.local(...this.at(c));
          this.stroke(this.cur, to);
          this.cur = to;
        }
        Object.assign(pen, { x, y });
        this.change();
        return;
      }
      if (e.pointerType !== "mouse" || this.auto) return;
      this.hot = older(x, y);
      pen.on = !this.hot && this.inside(x, y);
      if (pen.on) Object.assign(pen, { x, y });
      canvas.style.cursor = this.hot ? "pointer" : pen.on ? "none" : "default";
      this.change();
    });
    const up = (e: PointerEvent) => {
      if (!this.cur) return;
      this.cur = null;
      if (e.pointerType !== "mouse") pen.on = false;
      if (still()) this.save();
      else this.saveAt = this.clock + 0.8;
      this.change();
    };
    on("pointerup", up);
    on("pointercancel", up);
    on("pointerleave", () => {
      this.hot = null;
      if (!this.cur && !this.auto) pen.on = false;
      this.change();
    });
  }
}
