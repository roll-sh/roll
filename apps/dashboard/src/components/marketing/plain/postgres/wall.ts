import { clamp, fit, play, still } from "../../building/ticker";
import { ORDERS } from "./orders";

/** How long an order takes to drop out or to come back, in ms. */
const FALL = 620;
const TIERS = 4;

/** The table as a wall: one dot for every order, all of them, filled up column by column. */
export class Wall {
  /** From 0 (gone) to 1 (there), and when each is told to change. */
  private readonly there = new Float32Array(ORDERS);
  private readonly wait = new Float32Array(ORDERS);
  private readonly tier = Uint8Array.from({ length: ORDERS }, (_, i) => (Math.imul(i + 7, 2654435761) >>> 24) % TIERS);
  private count = 0;
  private moving = true;
  private w = 0;
  private stopPlaying: () => void;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement, first: number) {
    this.count = first;
    this.there.fill(1, 0, first);
    this.stopPlaying = play(el, (_, dt) => this.frame(dt * 1000));
  }
  stop() {
    this.stopPlaying();
  }

  /** The table holds this many from now on. */
  hold(count: number) {
    if (count === this.count) return;
    // A handful comes and goes at once; the whole table does it in a wave.
    const wave = Math.abs(count - this.count) > ORDERS / 2;
    for (let i = Math.min(count, this.count); i < Math.max(count, this.count); i++) this.wait[i] = wave ? (Math.imul(i + 3, 2654435761) >>> 22) * 0.42 : 0;
    this.count = count;
    this.moving = true;
  }
  /** The theme changed. */
  again() {
    this.moving = true;
  }

  private frame(ms: number) {
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    if (!w || !h || (!this.moving && w === this.w)) return;
    this.w = w;
    const c = fit(this.canvas, w, h);
    if (!c) return;
    const { there, wait, tier, count } = this;
    let pitch = Math.sqrt((w * h) / ORDERS);
    while (Math.ceil(ORDERS / Math.floor(h / pitch)) * pitch > w) pitch *= 0.995;
    const rows = Math.floor(h / pitch);
    const across = w / Math.ceil(ORDERS / rows);
    const size = Math.max(1.5, pitch * 0.62);
    const step = still() ? 1 : ms / FALL;
    this.moving = false;
    c.clearRect(0, 0, w, h);
    c.fillStyle = getComputedStyle(this.canvas).color;
    // Where there's none, its empty place.
    c.globalAlpha = 0.13;
    for (let i = 0; i < ORDERS; i++) if (there[i] < 1) c.fillRect(Math.floor(i / rows) * across, h - ((i % rows) + 1) * pitch, size, size);
    for (let k = 0; k < TIERS; k++) {
      c.globalAlpha = 0.42 + (0.58 * k) / (TIERS - 1);
      for (let i = 0; i < ORDERS; i++) {
        const to = i < count ? 1 : 0;
        if (k === tier[i] && there[i] !== to) {
          if (wait[i] > 0 && !still()) wait[i] -= ms;
          else there[i] = clamp(there[i] + (to ? step : -step), 0, 1);
          this.moving = true;
        }
        if (k !== tier[i] || there[i] === 0) continue;
        const y = h - ((i % rows) + 1) * pitch;
        const gone = (1 - there[i]) ** 2;
        const s = size * Math.min(1, there[i] * 3);
        c.fillRect(Math.floor(i / rows) * across, y + gone * (h - y + 12), s, s);
      }
    }
    c.globalAlpha = 1;
  }
}
