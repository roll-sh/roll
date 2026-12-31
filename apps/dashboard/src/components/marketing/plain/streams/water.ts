import type { BotColor } from "@/lib/bot-color";
import { Head } from "../../building/head";
import { fillOf } from "../../building/palette";
import { clamp, fit, play, pointer, smooth, still } from "../../building/ticker";
import { Flow, happened, JOBS, SOLD } from "./flow";

type Point = readonly [x: number, y: number];
/** How the river runs, in shares of the scene: in from the right, round the left, and out again. The second point is where things fall in. */
const WIDE: readonly Point[] = [[1.1, 0.05], [0.915, 0.16], [0.73, 0.21], [0.52, 0.13], [0.31, 0.19], [0.14, 0.15], [0.07, 0.42], [0.13, 0.8], [0.31, 0.83], [0.52, 0.76], [0.73, 0.85], [0.91, 0.79], [1.1, 0.86]];
const NARROW: readonly Point[] = [[1.18, 0.04], [0.8, 0.12], [0.48, 0.14], [0.25, 0.13], [0.18, 0.28], [0.33, 0.44], [0.62, 0.43], [0.87, 0.53], [0.84, 0.72], [0.55, 0.78], [0.26, 0.8], [-0.14, 0.93]];
const EVERY = 4;

const INKS = ["--fg", "--bg", "--muted", "--line-2", "--panel"] as const;
type Ink = Record<(typeof INKS)[number], string>;

/** A ring to swim in, `half` of it: the back one goes behind the bot and the front one before it. `line` goes round it, or its white would be lost on a light page. */
export function ring(c: CanvasRenderingContext2D, x: number, y: number, size: number, color: BotColor, line: string, turn: number, half: "back" | "front") {
  const rx = size * 0.56;
  const ry = size * 0.2;
  c.save();
  c.beginPath();
  c.rect(x - size, half === "back" ? y - size : y, size * 2, size);
  c.clip();
  const thick = size * 0.19;
  const shown = c.globalAlpha;
  c.globalAlpha = shown * 0.4;
  c.strokeStyle = line;
  c.lineWidth = thick + 3;
  c.beginPath();
  c.ellipse(x, y, rx, ry, 0, 0, 7);
  c.stroke();
  c.globalAlpha = shown;
  c.lineWidth = thick;
  for (let k = 0; k < 8; k++) {
    c.strokeStyle = k % 2 ? fillOf(color) : "#f4f4f4";
    c.beginPath();
    c.ellipse(x, y, rx, ry, 0, turn + (k * Math.PI) / 4, turn + ((k + 1) * Math.PI) / 4 + 0.02);
    c.stroke();
  }
  c.restore();
}

/** The river: dots for water, a paper for every event, and the bots in it at the place they've each got to. */
export class Water {
  readonly flow = new Flow();
  /** Hears when a reader's place among the events changes. */
  tell: (behind: number[]) => void = () => {};
  private readonly heads = JOBS.map(({ bot }) => new Head(bot.seed, bot.color, "done"));
  /** Where each bot was drawn, for a click on it. */
  private readonly spots = JOBS.map(() => ({ x: 0, y: 0, s: 0 }));
  private told = "";
  private size = "";
  private x = new Float32Array(0);
  private y = new Float32Array(0);
  private spring = 0;
  private dots = new Float32Array(0);
  private readonly wide = new Map<string, number>();
  private inks: Ink | null = null;
  private font = "";
  /** Where the canvas is in the window. */
  private left = 0;
  private top = 0;
  private readonly stopPlaying: () => void;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement) {
    if (still()) this.flow.skip();
    this.stopPlaying = play(el, (now, dt) => this.frame(now, dt));
  }
  stop() {
    this.stopPlaying();
  }
  recolour() {
    this.inks = null;
  }
  /** The reader somebody pointed at, or -1. */
  hit(clientX: number, clientY: number) {
    const r = this.canvas.getBoundingClientRect();
    return this.spots.findIndex(({ x, y, s }) => Math.hypot(clientX - r.left - x, clientY - r.top - y) < s * 0.62);
  }

  /** The river's middle every few pixels of its length, and the dots in it. */
  private lay(w: number, h: number, half: number) {
    const points = w < 640 ? NARROW : WIDE;
    const xs: number[] = [];
    const ys: number[] = [];
    let carry = 0;
    for (let i = 0; i < points.length - 1; i++) {
      const [a, b, d, e] = [points[Math.max(0, i - 1)], points[i], points[i + 1], points[Math.min(points.length - 1, i + 2)]];
      if (i === 1) this.spring = xs.length * EVERY;
      const on = (k: 0 | 1, t: number) => {
        const s = k ? h : w;
        return 0.5 * s * (2 * b[k] + (d[k] - a[k]) * t + (2 * a[k] - 5 * b[k] + 4 * d[k] - e[k]) * t * t + (3 * b[k] - a[k] - 3 * d[k] + e[k]) * t * t * t);
      };
      let [px, py] = [on(0, 0), on(1, 0)];
      for (let n = 1; n <= 200; n++) {
        const [nx, ny] = [on(0, n / 200), on(1, n / 200)];
        carry += Math.hypot(nx - px, ny - py);
        if (carry >= EVERY) {
          carry -= EVERY;
          xs.push(nx);
          ys.push(ny);
        }
        [px, py] = [nx, ny];
      }
    }
    this.x = Float32Array.from(xs);
    this.y = Float32Array.from(ys);
    const many = Math.round((xs.length * EVERY * half * 2) / (w < 640 ? 34 : 46));
    this.dots = new Float32Array(many * 3);
    for (let i = 0; i < many; i++) {
      this.dots[i * 3] = Math.random();
      // A third of them run along the banks, which is what makes it a river.
      this.dots[i * 3 + 1] = i % 3 ? Math.random() * 2 - 1 : (0.9 + Math.random() * 0.16) * (i % 2 ? 1 : -1);
      this.dots[i * 3 + 2] = 0.35 + Math.random() * 0.65;
    }
  }
  /** `along` pixels down the river and `side` of its half width off its middle. */
  private place(along: number, side: number, out: { x: number; y: number }) {
    const last = this.x.length - 1;
    const i = clamp(along / EVERY, 0, last - 1);
    const a = i | 0;
    const t = i - a;
    const dx = this.x[a + 1] - this.x[a];
    const dy = this.y[a + 1] - this.y[a];
    out.x = this.x[a] + dx * t - (dy / EVERY) * side;
    out.y = this.y[a] + dy * t + (dx / EVERY) * side;
  }

  private frame(now: number, dt: number) {
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    const c = w && h ? fit(this.canvas, w, h) : null;
    const { flow } = this;
    const calm = still();
    if (!calm) flow.step(dt);
    const behind = JOBS.map((_, i) => flow.behind(i));
    if (String(behind) !== this.told) {
      this.told = String(behind);
      this.tell(behind);
    }
    if (!c) return;
    const small = w < 640;
    const half = small ? 35 : clamp(w * 0.04, 44, 70);
    if (this.size !== `${w} ${h}`) {
      this.size = `${w} ${h}`;
      this.lay(w, h, half);
    }
    if (!this.inks) {
      const style = getComputedStyle(this.canvas);
      this.inks = Object.fromEntries(INKS.map((k) => [k, style.getPropertyValue(k)])) as Ink;
      this.font = style.fontFamily;
    }
    const ink = this.inks;
    const gap = small ? 74 : clamp(w * 0.088, 92, 140);
    const size = small ? 58 : clamp(w * 0.068, 74, 112);
    const long = this.x.length * EVERY;
    const p = { x: 0, y: 0 };
    c.clearRect(0, 0, w, h);

    const swims = JOBS.map((_, i) => {
      // One left behind for long stays at the river's end, where there's still something to click.
      const along = Math.min(this.spring + (flow.head - flow.at[i]) * gap, long - (small ? 90 : 170));
      this.place(along, (i - 1) * 0.2 * half, p);
      const bob = calm ? 0 : Math.sin(now / 620 + i * 2) * size * 0.025;
      Object.assign(this.spots[i], { x: p.x, y: p.y + bob, s: size });
      return this.spots[i];
    });

    // The water, a little faster in the middle, and round whoever is in it.
    const ran = flow.head * gap;
    c.fillStyle = ink["--fg"];
    for (let i = 0; i < this.dots.length; i += 3) {
      const u = this.dots[i + 1];
      const along = (this.dots[i] * long + ran * (1 - u * u * 0.22)) % long;
      this.place(along, u * half, p);
      let { x, y } = p;
      for (const s of swims) {
        const dx = x - s.x;
        const dy = y - (s.y + size * 0.25);
        const d = Math.hypot(dx, dy * 1.7);
        const r = size * 0.95;
        if (d < r && d > 0) {
          const push = ((r - d) / d) * 0.34;
          x += dx * push;
          y += dy * push;
        }
      }
      if (pointer.x !== null && pointer.y !== null) {
        const dx = x - pointer.x + this.left;
        const dy = y - pointer.y + this.top;
        const d = Math.hypot(dx, dy);
        if (d < 60 && d > 0) {
          x += (dx / d) * (60 - d) * 0.3;
          y += (dy / d) * (60 - d) * 0.3;
        }
      }
      const wave = 0.55 + 0.45 * Math.sin(along * 0.028 + u * 2.4);
      c.globalAlpha = this.dots[i + 2] * wave * (Math.abs(u) > 0.88 ? 0.85 : 0.6);
      const r = this.dots[i + 2] > 0.8 ? 2 : 1.5;
      c.fillRect(x, y, r, r);
    }
    c.globalAlpha = 1;

    // What happened, newest first, each with a dot for everybody who has read it.
    const tall = small ? 24 : 32;
    c.font = `500 ${small ? 11 : 13}px ${this.font}`;
    c.textBaseline = "middle";
    const newest = Math.floor(flow.head);
    const many = Math.min(70, Math.ceil((long - this.spring) / gap) + 1);
    for (let n = many; n >= 0; n--) {
      const id = newest - n;
      const since = flow.head - id;
      const made = flow.made.has(id);
      const text = made ? SOLD : happened(id);
      if (!this.wide.has(text + tall)) this.wide.set(text + tall, c.measureText(text).width);
      const wide = this.wide.get(text + tall)! + (small ? 42 : 56);
      this.place(this.spring + since * gap, (id % 2 ? 0.44 : -0.44) * half, p);
      const fall = calm ? 1 : clamp(since / 0.3, 0, 1);
      const X = p.x - wide / 2;
      const Y = p.y - tall / 2 - (1 - fall) ** 2 * 80 + (calm ? 0 : Math.sin(now / 700 + id * 1.7) * 1.5);
      if (!calm && since > 0.22 && since < 1.1) {
        const t = (since - 0.22) / 0.88;
        c.strokeStyle = ink["--muted"];
        c.lineWidth = 1.5;
        for (const lag of [0, 0.3]) {
          const u = clamp((t - lag) / (1 - lag), 0, 1);
          if (!u) continue;
          c.globalAlpha = (1 - u) * 0.8;
          c.beginPath();
          c.ellipse(p.x, p.y, wide * (0.4 + u * 0.5), tall * (0.5 + u * 1.1), 0, 0, 7);
          c.stroke();
        }
      }
      // It goes under whoever swims over it.
      const over = Math.min(...swims.map((s) => Math.hypot((p.x - s.x) / (wide / 2 + size * 0.5), (p.y - s.y - size * 0.1) / (tall / 2 + size * 0.42))));
      c.globalAlpha = smooth(fall * 1.6) * (0.1 + 0.9 * smooth((over - 0.62) / 0.36));
      c.beginPath();
      c.roundRect(X, Y, wide, tall, tall / 3.4);
      c.fillStyle = made ? ink["--fg"] : ink["--panel"];
      c.fill();
      c.strokeStyle = made ? ink["--fg"] : ink["--line-2"];
      c.lineWidth = 1;
      c.stroke();
      c.fillStyle = made ? ink["--bg"] : ink["--fg"];
      c.fillText(text, X + (small ? 8 : 11), Y + tall / 2 + 0.5);
      JOBS.forEach(({ bot }, i) => {
        const read = flow.read(i, id);
        const r = small ? 2.4 : 3.2;
        c.beginPath();
        c.arc(X + wide - (small ? 24 : 32) + i * (r * 2 + 3), Y + tall / 2, r, 0, 7);
        c.fillStyle = read ? fillOf(bot.color) : ink["--line-2"];
        c.fill();
      });
      c.globalAlpha = 1;
    }

    const box = this.canvas.getBoundingClientRect();
    this.left = box.left;
    this.top = box.top;
    JOBS.forEach(({ bot }, i) => {
      const { x, y } = swims[i];
      const head = this.heads[i];
      const asleep = flow.stopped[i];
      head.set(asleep ? "asleep" : behind[i] > 1 ? "running" : "done");
      if (pointer.x !== null && pointer.y !== null) head.sense(pointer.x - box.left - x, pointer.y - box.top - y, size);
      else head.sense(null);
      head.step(now, dt);
      const turn = calm ? 0.4 : flow.at[i] * 0.5 + (asleep ? Math.sin(now / 1400) * 0.12 : 0);
      ring(c, x, y + size * 0.24, size, bot.color, ink["--fg"], turn, "back");
      head.draw(c, x, y - size * 0.12, size);
      ring(c, x, y + size * 0.24, size, bot.color, ink["--fg"], turn, "front");
      if (!asleep) return;
      c.fillStyle = ink["--fg"];
      for (let k = 0; k < 3; k++) {
        const t = calm ? 0.3 + k * 0.2 : (now / 2400 + k / 3) % 1;
        c.globalAlpha = Math.sin(t * Math.PI);
        c.font = `${size * (0.15 + k * 0.035)}px ${this.font}`;
        c.fillText("z", x + size * (0.42 + t * 0.4), y - size * (0.45 + t * 0.45));
      }
      c.globalAlpha = 1;
    });
  }
}
