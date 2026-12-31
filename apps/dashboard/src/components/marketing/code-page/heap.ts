import type { BotColor } from "@/lib/bot-color";
import { fit, paint, play, still } from "../building/ticker";
import { fillOf, tones, tune } from "./colors";

const KEYS: readonly BotColor[] = ["teal", "violet", "pink", "blue"];
/** Merges a second while it's held, as measured (README.md, roll code: about 1,300 to 1,700). */
const RATE = [1320, 1560] as const;
/** And while nobody does anything. */
const DRIZZLE = 11;

/** One agent in sixteen has a bot's colour. */
const inkOf = (agent: number) => (agent % 16 === 5 ? fillOf(KEYS[agent >> 4]) : tones.specks[agent % 4]);

interface Speck {
  col: number;
  /** How high it comes to lie, in specks. */
  row: number;
  agent: number;
  y: number;
  v: number;
}

/** Every speck is one merge. They fall on a heap, a grey for each of sixty-four agents and a colour for a few, and it carries the words up. */
export class Heap {
  /** Merges since it was held. */
  merges = 0;
  private held = false;
  private rate = 0;
  private w = 0;
  private h = 0;
  /** A speck's size. */
  private sw = 6;
  private sh = 6;
  /** How high each column is. */
  private tops: number[] = [];
  private falling: Speck[] = [];
  /** What has landed, drawn once. */
  private readonly lying = document.createElement("canvas");
  private lie: CanvasRenderingContext2D | null = null;
  /** How far the heap has gone down, in specks. */
  private sunk = 0;
  private lifted = 0;
  private laid = 0;
  private due = 0;
  private readonly stops: (() => void)[] = [];

  constructor(
    private readonly el: { screen: HTMLElement; canvas: HTMLCanvasElement; words: HTMLElement },
    /** Every frame, with the merges so far. */
    private readonly onFrame: (dt: number) => void,
  ) {}

  start() {
    // What lies there was drawn in the other theme's greys.
    this.stops.push(tune(this.el.screen, () => {
      this.w = 0;
      this.measure();
    }));
    this.measure();
    this.stops.push(play(this.el.screen, (_, dt) => this.frame(dt)));
    const ro = new ResizeObserver(() => this.measure());
    ro.observe(this.el.screen);
    this.stops.push(() => ro.disconnect());
  }
  stop() {
    for (const stop of this.stops) stop();
  }
  hold() {
    this.held = true;
    this.merges = 0;
    this.rate = RATE[0] + Math.random() * (RATE[1] - RATE[0]);
    paint();
  }
  release() {
    this.held = false;
  }

  private measure() {
    const { offsetWidth: w, offsetHeight: h } = this.el.screen;
    if (w === this.w && Math.abs(h - this.h) < 90) return;
    this.w = w;
    this.h = h;
    const small = w < 700;
    this.sw = small ? 6 : w / 160;
    this.sh = small ? 4 : 6;
    const cols = Math.ceil(w / this.sw);
    this.lie = fit(this.lying, w, h);
    this.tops = Array<number>(cols).fill(0);
    this.falling = [];
    this.sunk = this.laid = 0;
    if (!cols || !this.lie) return;
    for (let i = 0; i < cols * (small ? 16 : 13); i++) this.settle(this.next());
    this.lift(1);
    paint();
  }

  /** The next merge falls where the heap is low, of an agent whose place drifts, so its work lies in layers. */
  private next(): Speck {
    const cols = this.tops.length;
    let col = Math.floor(Math.random() * cols);
    for (let i = 0; i < 3; i++) {
      const other = Math.floor(Math.random() * cols);
      if (this.tops[other] < this.tops[col]) col = other;
    }
    const u = col / cols;
    const v = this.laid * 0.055;
    this.laid += 1 / cols;
    const drift = (Math.sin(u * 4.1 + v * 2.3) * 0.9 + Math.sin(u * 9.3 - v * 3.7 + 1.3) * 0.5 + Math.sin(u * 2.2 + v * 7) * 0.6 + 4) * 11;
    const stray = (Math.random() - 0.5) * 4.4 + (Math.random() < 0.07 ? Math.random() * 64 : 0);
    const agent = Math.floor(v * 46 + drift + stray + 640) % 64;
    return { col, row: this.tops[col]++, agent, y: -Math.random() * 60, v: this.held ? 1100 : 420 };
  }
  private settle(s: Speck) {
    if (!this.lie) return;
    this.lie.fillStyle = inkOf(s.agent);
    this.lie.fillRect(s.col * this.sw, this.h - (s.row + 1 - this.sunk) * this.sh, this.sw - 0.6, this.sh - 0.6);
  }
  private get height() {
    return this.tops.reduce((a, b) => a + b, 0) / this.tops.length - this.sunk;
  }
  private lift(k: number) {
    this.lifted += (Math.max(0, (this.height + 1.5) * this.sh) - this.lifted) * k;
    this.el.words.style.transform = `translateY(${-this.lifted.toFixed(1)}px)`;
  }
  /** Once it's high enough, the heap goes down as fast as it grows. */
  private sink(rows: number) {
    const { lie, lying } = this;
    if (!lie) return;
    this.sunk += rows;
    lie.save();
    lie.setTransform(1, 0, 0, 1, 0, 0);
    lie.globalCompositeOperation = "copy";
    lie.drawImage(lying, 0, Math.round((rows * this.sh * lying.width) / this.w));
    lie.restore();
  }

  private frame(dt: number) {
    const c = fit(this.el.canvas, this.w, this.h);
    this.onFrame(dt);
    const calm = still();
    if (this.held || !calm) this.due += (this.held ? this.rate : DRIZZLE) * dt;
    for (; this.due >= 1; this.due--) {
      if (this.held) this.merges++;
      if (!this.lie) continue;
      const s = this.next();
      // Without motion it lies there at once.
      if (calm) this.settle(s);
      else this.falling.push(s);
    }
    this.falling = this.falling.filter((s) => {
      s.v += GRAVITY * dt;
      s.y += s.v * dt;
      if (s.y < this.h - (s.row + 1 - this.sunk) * this.sh) return true;
      this.settle(s);
      return false;
    });
    if (!c || !this.lie) return;
    const over = this.height - (this.h * (this.w < 700 ? 0.42 : 0.44)) / this.sh;
    if (over > 0) this.sink(Math.max(1, Math.floor(over * 0.06)));
    this.lift(calm ? 1 : 1 - Math.exp(-dt * 9));
    c.clearRect(0, 0, this.w, this.h);
    c.drawImage(this.lying, 0, 0, this.w, this.h);
    for (const s of this.falling) {
      c.fillStyle = inkOf(s.agent);
      c.fillRect(s.col * this.sw, s.y, this.sw - 0.6, this.sh - 0.6 + Math.min(26, s.v * 0.012));
    }
    if (calm && this.held) paint();
  }
}

const GRAVITY = 2600;
