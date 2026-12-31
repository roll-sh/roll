import { clamp, lerp, still } from "../building/ticker";
import { inOut, lg, outCubic, SANS, sheetOf, txt, unit, type G } from "./draw";
import { FILES, type FileId } from "./files";
import { dashed, drawShadow, drawSprite, mat, sprite, type Sprite } from "./sprite";
import { Stage, type Listen } from "./stage";

/** The sheet under the last of seven: what's older. Today's is 0. */
const OLDER = 7;
const DAY = 86_400_000;

/** The days' names here and now: Today, Yesterday, then weekdays. */
export const dayNames = (width: "long" | "short") => Array.from({ length: OLDER }, (_, i) => (i === 0 ? "Today" : i === 1 && width === "long" ? "Yesterday" : new Date(Date.now() - i * DAY).toLocaleDateString("en-GB", { weekday: width })));

/** `from` is the youngest sheet it's still on: 0 was never deleted. */
type Spot = readonly [id: FileId, x: number, y: number, turn: number, from: number];
const WIDE: Spot[] = [
  ["egg", 0.075, 0.2, -0.08, 0], ["beach", 0.27, 0.19, 0.05, 0], ["report", 0.63, 0.22, 0.05, 0], ["csv", 0.13, 0.52, 0.06, 0], ["logo", 0.455, 0.2, -0.06, 1],
  ["cat", 0.725, 0.55, 0.07, 2], ["contract", 0.545, 0.56, -0.05, 3], ["film", 0.82, 0.83, -0.06, 4], ["lemons", 0.865, 0.38, 0.06, 5], ["moon", 0.345, 0.5, 0.09, 6],
];
const TALL: Spot[] = [
  ["egg", 0.16, 0.19, -0.08, 0], ["report", 0.8, 0.22, 0.05, 0], ["csv", 0.24, 0.6, 0.06, 0], ["logo", 0.47, 0.17, -0.06, 1], ["cat", 0.72, 0.44, 0.07, 2],
  ["contract", 0.2, 0.4, -0.05, 3], ["film", 0.42, 0.29, 0.07, 4], ["lemons", 0.46, 0.49, 0.05, 5], ["moon", 0.8, 0.63, 0.09, 6],
];

interface Kept {
  id: FileId;
  name: string;
  x: number;
  y: number;
  r: number;
  from: number;
  back: boolean;
  sp: Sprite;
  /** What was saved over it, where that's what happened to it. */
  over: Sprite | null;
}
interface XY {
  x: number;
  y: number;
}
type Pt = [x: number, y: number];

/** The part of a sheet on one side of the fold. */
function cutAt(pts: Pt[], m: Pt, n: Pt, side: 1 | -1): Pt[] {
  const far = (p: Pt) => ((p[0] - m[0]) * n[0] + (p[1] - m[1]) * n[1]) * side;
  return pts.flatMap((a, i) => {
    const b = pts[(i + 1) % pts.length];
    const da = far(a);
    const db = far(b);
    const out: Pt[] = da >= 0 ? [a] : [];
    if (da * db < 0) out.push([lerp(a[0], b[0], da / (da - db)), lerp(a[1], b[1], da / (da - db))]);
    return out;
  });
}
const trace = (g: G, pts: Pt[]) => {
  g.beginPath();
  for (const p of pts) g.lineTo(...p);
  g.closePath();
};
/** Seven days of the same desk, one sheet on top of the other. Turn back to one and bring a file to today. */
export class Week extends Stage {
  private S = 1;
  private tall = false;
  private files: Kept[] = [];
  private sheets = new Map<number, HTMLCanvasElement>();
  private readonly days = dayNames("long");
  /** The sheet on top. */
  private age = 0;
  private turning: { dir: 1 | -1; t: number; dur: number; from: XY } | null = null;
  /** Where the lifted corner is. */
  private corner: XY | null = null;
  private drag: { x0: number; y0: number; x: number; vx: number; file: Kept | null; from: XY; on: boolean; dir: 1 | -1 } | null = null;
  private jobs: (() => void)[] = [];
  private drop: { f: Kept; t: number } | null = null;
  private hot: Kept | null = null;
  private near = 0;
  private aloneAt = 2.6;
  private steps = 0;

  constructor(
    canvas: HTMLCanvasElement,
    private readonly tell: (said: string) => void,
    /** The day on top, 0 today; 7 is what's older. */
    private readonly day: (age: number) => void,
  ) {
    super(canvas, 1.75);
  }

  protected build() {
    const { W, H, D } = this;
    const tall = (this.tall = W < 720);
    const S = (this.S = tall ? clamp(W / 390, 0.8, 1.6) * 0.58 : clamp(Math.sqrt((W * H) / (1440 * 836)), 0.62, 1.6) * 0.98);
    const back = new Set(this.files.filter((f) => f.back).map((f) => f.id));
    this.files = (tall ? TALL : WIDE).map(([id, x, y, r, from]) => ({
      id, x: x * W, y: y * H, r, from, back: back.has(id), name: FILES[id].name,
      sp: sprite(FILES[id], S, D),
      over: id === "logo" ? sprite(FILES.logo, S, D, "#e0457c") : null,
    }));
    this.sheets.clear();
    this.corner = this.turning = this.drag = this.drop = this.hot = null;
    this.jobs = [];
  }

  // ── the sheets ──

  private sheet(a: number): HTMLCanvasElement {
    const kept = this.sheets.get(a);
    if (kept) return kept;
    const { W, H, D } = this;
    const [c, g] = sheetOf(W * D, H * D);
    if (g) {
      g.scale(D, D);
      if (a >= OLDER) this.drawOlder(g);
      else this.drawDay(g, a);
    }
    this.sheets.set(a, c);
    return c;
  }
  private drawOlder(g: G) {
    const { W, H, tall } = this;
    const { bg, fg, muted } = this.look;
    g.fillStyle = bg;
    g.fillRect(0, 0, W, H);
    const px = tall ? W * 0.096 : Math.min(W * 0.068, H * 0.125);
    const x = tall ? 20 : 48;
    const y = H * 0.36;
    ["Older than seven days", "is really gone. You can", "set it to 30."].forEach((s, i) => txt(g, s, x, y + i * px * 1.04, px * 0.94, { w: 650, c: fg, ls: -0.05 }));
    const small = tall ? 14.5 : 17;
    const more = tall ? ["Files count as storage until", "they’re gone. Set it to 0 to keep none."] : ["Files count as storage until they’re gone. Set it to 0 to keep none."];
    more.forEach((s, i) => txt(g, s, x + 2, y + px * 2.9 + i * small * 1.45, small, { c: muted, ls: -0.01 }));
  }
  private drawDay(g: G, a: number) {
    const { W, H, D, S, tall, files, days } = this;
    const { dark, fg, muted } = this.look;
    // Every other sheet is a shade off, so you can tell one from the one under it.
    const paper = dark ? ["#0a0a0a", "#131313"] : ["#ffffff", "#f1f1f1"];
    g.drawImage(mat(W, H, D, tall ? S * 1.4 : S, this.look, paper[a % 2]), 0, 0, W, H);
    const big = Math.min(tall ? W * 0.225 : W * 0.19, H * 0.325) * (days[a].length > 7 ? 0.86 : 1);
    const x = tall ? 16 : 40;
    const y = H - big * 0.2 - (tall ? 10 : 6);
    txt(g, days[a], x, y, big, { w: 700, c: fg, ls: -0.06 });
    txt(g, this.says(a), x + (tall ? 2 : 10), y - big * 0.75 - (tall ? 10 : 18), tall ? 13.5 : 21, { w: 450, c: muted, ls: -0.015 });
    const there = (f: Kept) => f.back || a >= f.from;
    for (const f of [...files].sort((p, q) => Number(there(p) || !!p.over) - Number(there(q) || !!q.over))) {
      const sp = there(f) ? f.sp : f.over;
      if (sp) {
        drawShadow(g, sp, f.x, f.y, f.r, 1, 0, 0.5);
        drawSprite(g, sp, f.x, f.y, f.r, 1);
        continue;
      }
      g.save();
      g.translate(f.x, f.y);
      g.rotate(f.r);
      dashed(g, f.sp.w, f.sp.h, this.look.subtle);
      g.restore();
    }
    for (const f of files) if (f.from === a && this.lost(f, a)) this.drawTag(g, f, false);
  }
  private says(a: number) {
    if (a === 0) {
      if (this.files.every((f) => !f.from || f.back)) return "Everything is back.";
      return `Some files are missing. ${this.tall ? "Pull the corner." : "Take the corner and look underneath."}`;
    }
    const f = this.files.find((f) => f.from === a);
    if (!f) return "";
    return f.back ? `${f.name} is back on today’s desk.` : f.over ? `${f.name} was still the right one.` : `${f.name} was still here.`;
  }
  /** On this old sheet, and not on today's. */
  private lost(f: Kept, a: number) {
    return !f.back && f.from > 0 && a >= f.from;
  }
  private drawTag(g: G, f: Kept, on: boolean) {
    const h = this.tall ? 30 : 36;
    const px = this.tall ? 12 : 14;
    g.save();
    g.font = `600 ${px}px ${SANS}`;
    const w = g.measureText("Bring it back").width + h;
    g.translate(f.x, f.y + f.sp.h * 0.31);
    if (on) g.scale(1.06, 1.06);
    g.fillStyle = this.look.fg;
    g.beginPath();
    g.roundRect(-w / 2, -h / 2, w, h, h / 2);
    g.fill();
    txt(g, "Bring it back", 0, px * 0.35, px, { w: 600, c: this.look.bg, a: "center", ls: -0.01 });
    g.restore();
  }

  // ── turning ──

  private turn(dir: 1 | -1, dur = 0.85) {
    if (this.turning || (dir > 0 ? this.age >= OLDER : this.age < 1)) return;
    if (still()) {
      this.age += dir;
      this.day(this.age);
      this.tidy();
      return this.change();
    }
    if (dir < 0) this.age--;
    this.turning = { dir, t: 0, dur, from: this.corner && dir > 0 ? { ...this.corner } : { x: this.W, y: this.H } };
    this.day(dir > 0 ? this.age + 1 : this.age);
  }
  /** Turns a sheet at a time to a day, then does what's next. */
  private go(to: number, then?: () => void) {
    const from = this.turning && this.turning.dir > 0 ? this.age + 1 : this.age;
    const dir = to > from ? 1 : -1;
    const n = Math.abs(to - from);
    this.jobs = Array.from({ length: n }, () => () => this.turn(dir, n > 1 ? 0.42 : 0.8));
    if (then) this.jobs.push(then);
    if (still()) for (const job of this.jobs.splice(0)) job();
    this.change();
  }
  /** Only the sheets about to be seen are kept. */
  private tidy() {
    for (const k of this.sheets.keys()) if (Math.abs(k - this.age) > 1) this.sheets.delete(k);
  }

  // ── bringing one back ──

  private get missing() {
    return this.files.filter((f) => f.from && !f.back).sort((a, b) => a.from - b.from);
  }
  private bring(f: Kept) {
    if (f.back || this.drop) return;
    this.hot = null;
    // Some time on the day it was deleted: the one after the last that still had it.
    this.tell(`$ roll storage restore assets/${f.name} --at ${Date.now() - f.from * DAY + 31_200_000 + f.name.length * 917}`);
    this.go(0, () => {
      this.drop = { f, t: 0 };
      if (still()) this.dropped();
    });
  }
  private dropped() {
    if (!this.drop) return;
    this.drop.f.back = true;
    this.drop = null;
    this.sheets.clear();
  }

  // ── what the page's own buttons do ──

  show(day: number) {
    if (!this.open || this.drop) return;
    this.touched = true;
    this.go(day);
  }
  bringNext() {
    if (!this.open || this.drop) return;
    this.touched = true;
    const [f] = this.missing;
    if (f) return this.go(f.from, () => this.after(still() ? 0 : 500, () => this.bring(f)));
    this.files.forEach((k) => (k.back = false));
    this.sheets.clear();
    this.go(0);
    this.tell("Deleted them again. Have another go.");
  }

  // ── frames ──

  protected tick(dt: number) {
    const { W, H, clock } = this;
    if (!this.turning && !this.drag && this.jobs.length) this.jobs.shift()!();
    if (this.turning) {
      const t = this.turning;
      t.t += dt / t.dur;
      const e = inOut(unit(t.t));
      this.corner = this.path(t.dir > 0 ? e : 1 - e, t.dir > 0 ? t.from : { x: W, y: H });
      this.dirty = true;
      if (t.t >= 1) {
        if (t.dir > 0) this.age++;
        this.turning = this.corner = null;
        this.tidy();
      }
    } else if (!this.drag && this.age < OLDER) {
      // The corner breathes until somebody has found it.
      const s = Math.min(W, H) * (this.tall ? 0.17 : 0.12) * (1 + this.near * 0.6 + (still() || this.touched ? 0 : 0.09 * Math.sin(clock * 1.7)));
      const to = { x: W - s * 1.1, y: H - s * 0.72 };
      const at = (this.corner ??= { x: W, y: H });
      const e = still() ? 1 : Math.min(1, dt * 9);
      const move = (to.x - at.x) * e;
      if (Math.abs(move) > 0.04) this.dirty = true;
      at.x += move;
      at.y += (to.y - at.y) * e;
    }
    if (this.drop) {
      this.drop.t += dt / 0.45;
      this.dirty = true;
      if (this.drop.t >= 1) this.dropped();
    }
    this.playAlone();
  }
  /** Two sheets back, and the cat from there. */
  private playAlone() {
    const { clock } = this;
    if (!this.alone) this.aloneAt = Math.max(this.aloneAt, clock + 2.6);
    if (this.steps > 2 || clock < this.aloneAt || this.turning || this.drag || this.jobs.length || this.drop) return;
    this.steps++;
    if (this.steps < 3) {
      this.turn(1, 1.15);
      this.aloneAt = clock + 2.9;
    } else this.bring(this.files.find((f) => f.from === 2)!);
  }
  /** The corner's way across the sheet, up and out. */
  private path(t: number, b: XY): XY {
    const { W, H } = this;
    const u = 1 - t;
    return { x: u * u * b.x + 2 * u * t * W * 0.2 + t * t * W * 0.98, y: u * u * b.y + 2 * u * t * H * 0.3 - t * t * H * 1.32 };
  }

  protected draw(g: G) {
    const { W, H, D, age, corner } = this;
    g.setTransform(D, 0, 0, D, 0, 0);
    if (corner && age < OLDER) {
      g.drawImage(this.sheet(age + 1), 0, 0, W, H);
      this.drawFold(g, age, corner);
    } else g.drawImage(this.sheet(age), 0, 0, W, H);
    if (this.hot && !this.turning && !this.drag && this.hot.from <= age) this.drawTag(g, this.hot, true);
    if (this.drop) {
      const { f, t } = this.drop;
      const l = 1 - outCubic(unit(t));
      drawShadow(g, f.sp, f.x, f.y, f.r, 1, l * 1.2, 0.42);
      drawSprite(g, f.sp, f.x, f.y - l * 26, f.r + l * 0.06, 1 + l * 0.16);
    }
  }
  /** The sheet with its corner taken from the bottom right to `p`: the paper bends along the line halfway. */
  private drawFold(g: G, a: number, p: XY) {
    const { W, H, D } = this;
    const far = Math.hypot(W - p.x, H - p.y);
    if (far < 3) return void g.drawImage(this.sheet(a), 0, 0, W, H);
    const n: Pt = [(W - p.x) / far, (H - p.y) / far];
    const m: Pt = [(W + p.x) / 2, (H + p.y) / 2];
    const all: Pt[] = [[0, 0], [W, 0], [W, H], [0, H]];
    const off = ([x, y]: Pt) => (x - m[0]) * n[0] + (y - m[1]) * n[1];
    const stay = cutAt(all, m, n, -1);
    const gone = cutAt(all, m, n, 1);
    const back = gone.map((q): Pt => [q[0] - 2 * off(q) * n[0], q[1] - 2 * off(q) * n[1]]);
    const depth = Math.max(1, ...gone.map(off));
    const along = (d: number, ...stops: Parameters<typeof lg>[5][]) => lg(g, m[0], m[1], m[0] + n[0] * d, m[1] + n[1] * d, ...stops);
    if (stay.length > 2) {
      g.save();
      trace(g, stay);
      g.clip();
      g.drawImage(this.sheet(a), 0, 0, W, H);
      g.restore();
    }
    if (gone.length < 3) return;
    // The lifted sheet's shadow on the one below.
    g.save();
    trace(g, gone);
    g.clip();
    g.fillStyle = along(Math.min(150, depth * 0.8), "rgba(0,0,0,.5)", "rgba(0,0,0,0)");
    g.fillRect(0, 0, W, H);
    g.restore();
    g.save();
    g.shadowColor = "rgba(0,0,0,.45)";
    g.shadowBlur = 40 * D;
    g.shadowOffsetX = -10 * D;
    g.shadowOffsetY = 12 * D;
    trace(g, back);
    g.fillStyle = this.look.dark ? "#333" : "#f4f4f4";
    g.fill();
    g.restore();
    g.save();
    trace(g, back);
    g.clip();
    g.fillStyle = along(-Math.min(depth, 260), [0, "rgba(0,0,0,.4)"], [0.12, "rgba(0,0,0,.08)"], [0.28, `rgba(255,255,255,${this.look.dark ? 0.12 : 0.6})`], [0.55, "rgba(255,255,255,0)"], [1, "rgba(0,0,0,.12)"]);
    g.fillRect(-W, -H * 2, W * 3, H * 4);
    g.restore();
  }

  // ── input ──

  protected listen(on: Listen) {
    const { canvas } = this;
    const pick = (x: number, y: number) => (this.age >= OLDER ? null : ([...this.files].reverse().find((f) => this.lost(f, this.age) && f !== this.drop?.f && Math.abs(x - f.x) < f.sp.w / 2 && Math.abs(y - f.y) < f.sp.h / 2) ?? null));
    on("pointerdown", (e) => {
      if (e.button) return;
      this.touched = true;
      if (this.turning || this.jobs.length) return;
      const [x, y] = this.at(e);
      this.drag = { x0: x, y0: y, x, vx: 0, file: pick(x, y), from: { ...(this.corner ?? { x: this.W, y: this.H }) }, on: false, dir: 1 };
      canvas.setPointerCapture(e.pointerId);
    });
    on("pointermove", (e) => {
      const [x, y] = this.at(e);
      const d = this.drag;
      const { W, H } = this;
      if (d) {
        const dx = x - d.x0;
        const dy = y - d.y0;
        d.vx = d.vx * 0.7 + (x - d.x) * 0.3;
        d.x = x;
        if (!d.on && Math.hypot(dx, dy) > 7) Object.assign(d, { on: true, dir: dx > 5 && d.x0 < W * 0.6 ? -1 : 1, file: null });
        if (!d.on || d.dir < 0 || this.age >= OLDER || still()) return;
        // The corner follows the hand, a little ahead of it the further in it started.
        const f = 1 - unit(Math.hypot(dx, dy) / 260) * 0.9;
        this.corner = { x: Math.min(W - 2, x + (d.from.x - d.x0) * f), y: Math.min(H - 2, y + (d.from.y - d.y0) * f) };
        this.change();
        return;
      }
      if (e.pointerType !== "mouse") return;
      const hot = this.turning ? null : pick(x, y);
      this.near = Math.hypot(W - x, H - y) < Math.min(W, H) * 0.42 ? 1 : 0;
      canvas.style.cursor = hot ? "pointer" : this.age < OLDER ? "grab" : "default";
      if (hot === this.hot) return;
      this.hot = hot;
      this.change();
    });
    const up = (e: PointerEvent) => {
      const d = this.drag;
      this.drag = null;
      if (!d || e.type === "pointercancel") return;
      const { W, H, corner } = this;
      if (!d.on) {
        if (d.file) this.bring(d.file);
        else if (Math.hypot(W - d.x0, H - d.y0) < Math.min(W, H) * 0.4) this.turn(1);
      } else if (d.dir < 0) this.turn(-1);
      else if (still() || (corner && (Math.hypot(W - corner.x, H - corner.y) > Math.min(W, H * 1.6) * 0.42 || d.vx < -9))) this.turn(1, 0.6);
    };
    on("pointerup", up);
    on("pointercancel", up);
    on("pointerleave", () => {
      this.near = 0;
      this.hot = null;
      this.change();
    });
  }
}
