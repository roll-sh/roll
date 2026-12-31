import type { Head } from "../../building/head";
import { Head as Face } from "../../building/head";
import { SANS } from "../../building/palette";
import { clamp, fit, lerp, play, smooth, still } from "../../building/ticker";
import { grouped, message, WHO } from "./messages";

const MONO = '"Geist Mono Variable", ui-monospace, monospace';
/** Seconds between two rows the bots write. */
const EVERY = 1.3;
/** A pour in seconds: the last rows there are run off, a blur of the new ones, and the newest of them come to rest. */
const [OFF, BLUR, REST] = [0.55, 1.5, 1.1];
const RUN = 16;

type Pour = { at: number; from: number; to: number };

/**
 * A table lying on the floor from the bottom of its canvas to the horizon. The newest row is at the
 * front, and every new one pushes the others a row further away. A row keeps its number for good,
 * and what's in it follows from that (messages.ts), so any of them can be drawn at any time.
 */
export class Floor {
  /** What somebody wrote here, by its row. */
  readonly own = new Map<number, string>();
  count: number;
  /** Hears each new number of rows, and who wrote the last one if a bot did. */
  onCount: (count: number, who?: number) => void = () => {};
  /** Told once the poured rows lie still. */
  private poured: (() => void) | null = null;
  /** The row at the front, on its way to `count`. */
  private shown: number;
  private pour: Pour | null = null;
  private phase = 0;
  private since = 0;
  private readonly faces: Head[];
  private readonly stopPlaying: () => void;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement, count: number, private readonly alone = false) {
    this.count = this.shown = count;
    this.faces = WHO.map(({ seed, color }) => new Face(seed, color, "idle"));
    this.stopPlaying = play(el, (now, dt) => this.frame(now, dt));
  }
  stop() {
    this.stopPlaying();
  }

  /** Writes one row, and answers its number. */
  write(text: string): number {
    this.settle();
    this.own.set(++this.count, text);
    this.onCount(this.count);
    if (still()) this.shown = this.count;
    return this.count;
  }
  /** Pours in `rows` more at once. */
  add(rows: number): Promise<void> {
    this.settle();
    const pour = { at: 0, from: this.count, to: this.count + rows };
    this.count = pour.to;
    this.since = 0;
    if (still()) {
      this.shown = this.count;
      this.onCount(this.count);
      return Promise.resolve();
    }
    this.pour = pour;
    return new Promise((done) => (this.poured = done));
  }
  /** Whatever is still moving is where it was going. */
  private settle() {
    this.pour = null;
    this.shown = this.count;
    this.poured?.();
    this.poured = null;
  }

  private step(dt: number) {
    const { pour } = this;
    if (pour) {
      pour.at += dt;
      const t = pour.at / (OFF + BLUR + 0.25);
      this.onCount(Math.round(lerp(pour.from, pour.to, smooth(t))));
      const rest = pour.at - OFF - BLUR;
      if (rest < 0) {
        this.shown = pour.from + RUN * (pour.at / OFF) ** 2;
        this.phase += dt * 46;
      } else this.shown = this.count - RUN * (1 - Math.min(1, rest / REST)) ** 3;
      if (rest >= REST) this.settle();
      return;
    }
    if (!this.alone && !still()) {
      this.since += dt;
      if (this.since > EVERY) {
        this.since = 0;
        this.onCount(++this.count, message(this.count).who);
      }
    }
    this.shown = still() ? this.count : lerp(this.shown, this.count, 1 - Math.exp(-dt * 9));
  }

  private frame(now: number, dt: number) {
    this.step(dt);
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    const c = w && h ? fit(this.canvas, w, h) : null;
    if (!c) return;
    const style = getComputedStyle(this.canvas);
    const ink = style.color;
    const ground = style.getPropertyValue("--bg");
    const wide = w > 720;
    const row = wide ? 50 : 44;
    const s = row / (h - row);
    /** How big things are `d` rows away, which is how far down from the horizon they are too. */
    const at = (d: number) => 1 / (1 + Math.max(d, -1.5) * s);
    const half = Math.min(w * (wide ? 0.88 : 0.94), 1180) / 2;
    const col = wide ? 230 : 130;
    const cx = w / 2;
    const { pour } = this;
    const blurred = !!pour && pour.at > OFF && pour.at < OFF + BLUR;

    c.clearRect(0, 0, w, h);
    c.strokeStyle = c.fillStyle = ink;
    c.lineWidth = 1;
    // The columns, as far as the window goes and then some.
    c.globalAlpha = 0.13;
    c.beginPath();
    const line = (x: number) => {
      c.moveTo(cx + x, h);
      c.lineTo(cx + x * 0.05, h * 0.05);
    };
    const sides = Math.ceil((w * 9) / col);
    for (let i = 0; i <= sides; i++) {
      line(half + i * col);
      line(-half - i * col);
    }
    if (wide) for (const x of [half * 0.42, half * 0.72]) line(x);
    c.stroke();

    const front = blurred ? this.phase : this.shown;
    const top = Math.floor(front) + 1;
    for (let i = 0; i < 190; i++) {
      const n = top - i;
      const near = at(front - n);
      const far = at(front - n + 1);
      const tall = (near - far) * h;
      if (tall < 0.35) break;
      c.globalAlpha = 0.14 * clamp(tall / 5, 0.15, 1);
      c.fillRect(0, far * h, w, clamp(tall / 14, 0.5, 1));
      if (near * h > h + row * 1.6 || (!blurred && (n < 1 || n > this.count))) continue;
      this.row(c, n, { y: ((near + far) / 2) * h, k: (near + far) / 2, tall, row, cx, half, w, col, wide, ink, ground, blurred });
    }
    if (blurred && pour) {
      // What somebody wrote goes all the way.
      const d = RUN + 500 * ((pour.at - OFF) / BLUR) ** 2.4;
      if (this.own.has(pour.from)) {
        c.globalAlpha = 1;
        c.fillStyle = ink;
        const k = at(d);
        c.fillRect(cx - half * k, k * h - 1, half * 2 * k, Math.max(1.5, (at(d) - at(d + 1)) * h));
      }
    }
    c.globalAlpha = 1;
    for (const f of this.faces) f.step(now, dt);
  }

  private row(c: CanvasRenderingContext2D, n: number, o: { y: number; k: number; tall: number; row: number; cx: number; half: number; w: number; col: number; wide: boolean; ink: string; ground: string; blurred: boolean }) {
    const { half, k, tall, wide } = o;
    const own = o.blurred ? undefined : this.own.get(n);
    c.save();
    c.translate(o.cx, o.y);
    c.scale(k, tall / o.row);
    if (own !== undefined) {
      c.globalAlpha = 1;
      c.fillStyle = o.ink;
      c.fillRect(-half - 6, -o.row / 2, half * 2 + 12, o.row);
    }
    c.fillStyle = own === undefined ? o.ink : o.ground;
    const clear = clamp((tall - 3) / 14, 0, 1);
    const bar = (x: number, wd: number, a: number) => {
      c.globalAlpha = a;
      c.fillRect(x, -4, wd, 8);
    };
    const seed = Math.imul(n, 2654435761) >>> 0;
    if (tall > 2.2 && !this.alone) {
      const beside = Math.min(26, Math.ceil((o.w / 2 / k - half) / o.col));
      for (let i = 0; i < beside; i++) {
        const v = (Math.imul(seed + i * 7919, 40503) >>> 8) & 255;
        if (v > 70) bar(half + i * o.col + 18, 24 + v * 0.5, 0.13);
        if (v < 190) bar(-half - (i + 1) * o.col + 18, 40 + v * 0.45, 0.13);
      }
    }
    if (o.blurred || (tall < 6.5 && own === undefined)) {
      const v = seed % 97;
      bar(-half + 52, 44 + v * 0.4, 0.3 * clamp(tall / 6, 0.2, 1));
      bar(-half + (wide ? 190 : 150), 150 + v * 2.2, 0.42 * clamp(tall / 6, 0.2, 1));
      if (wide) bar(half - 120, 96, 0.22 * clamp(tall / 6, 0.2, 1));
    } else {
      const m = message(n);
      const mid = 6;
      const x = -half + 14;
      c.globalAlpha = 0.35 + 0.65 * clear;
      if (own === undefined) this.faces[m.who].draw(c, x + 13, 0, 28, 1);
      const loud = own !== undefined ? 1 : 0.95 * (0.4 + 0.6 * clear);
      const quiet = own !== undefined ? 0.7 : 0.62 * (0.4 + 0.6 * clear);
      c.font = `500 ${wide ? 17 : 15}px ${SANS}`;
      c.globalAlpha = quiet;
      c.fillText(own === undefined ? WHO[m.who].name : "You", x + (own === undefined ? 38 : 4), mid);
      c.globalAlpha = loud;
      c.save();
      c.beginPath();
      c.rect(-half, -o.row, wide ? half * 1.4 : half * 2 - 14, o.row * 2);
      c.clip();
      c.fillText(own ?? m.text, x + (wide ? 118 : 92), mid);
      c.restore();
      if (wide) {
        c.globalAlpha = quiet;
        c.fillText(own === undefined ? m.room : "here", half * 0.42 + 18, mid);
        c.font = `400 15px ${MONO}`;
        c.fillText(grouped(n), half * 0.72 + 18, mid);
      }
    }
    c.restore();
  }
}
