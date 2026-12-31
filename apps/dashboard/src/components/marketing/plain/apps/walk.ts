import { BOTS } from "../../bots";
import { Head } from "../../building/head";
import { clamp, fit, lerp, play, still } from "../../building/ticker";
import { EACH, FULL, running, SLOTS } from "./visits";

/** Seconds the bot takes to walk the week, and the room over the bars for its head. */
const WALK = 34;

/** The drawn week as blocks, one for every app running, and a bot that walks over them and sleeps where there are none. */
export class Walk {
  private readonly high: number[];
  private readonly head = new Head(BOTS.zed.seed, BOTS.zed.color, "asleep");
  private x = 0.13;
  private y = 0;
  private readonly stopPlaying: () => void;
  /** Where somebody is drawing, or -1. */
  touched = -1;

  constructor(private readonly el: HTMLElement, private readonly canvas: HTMLCanvasElement, public week: readonly number[]) {
    this.high = [...week];
    this.stopPlaying = play(el, (now, dt) => this.frame(now, dt));
  }
  stop() {
    this.stopPlaying();
  }

  /** The room a head takes over the tallest bar. */
  static size = (w: number) => clamp(w * 0.075, 46, 92);

  private frame(now: number, dt: number) {
    const w = this.el.clientWidth;
    const h = this.el.clientHeight;
    const c = w && h ? fit(this.canvas, w, h) : null;
    if (!c) return;
    const calm = still();
    const s = Walk.size(w);
    const tall = h - s - 6;
    const slot = w / SLOTS;
    const gap = slot > 12 ? 3 : 1;
    const up = (people: number) => (people / FULL) * tall;
    const ink = getComputedStyle(this.canvas);
    const bar = ink.color;
    const empty = ink.borderTopColor;
    c.clearRect(0, 0, w, h);

    this.x = calm ? 0.55 : (this.x + dt / WALK) % 1;
    const on = Math.min(SLOTS - 1, Math.floor(this.x * SLOTS));
    for (let i = 0; i < SLOTS; i++) {
      this.high[i] = calm ? this.week[i] : lerp(this.high[i], this.week[i], 1 - Math.exp(-dt * 12));
      const people = this.high[i];
      const n = running(this.week[i]);
      // The room each running app has, and the people in it.
      c.fillStyle = empty;
      for (let k = 0; k < n; k++) c.fillRect(i * slot, h - up((k + 1) * EACH) + 2, slot - gap, up(EACH) - 2);
      c.fillStyle = bar;
      c.globalAlpha = i === on || i === this.touched ? 1 : 0.42;
      for (let k = 0; k * EACH < people - 0.5; k++) {
        const part = Math.min(EACH, people - k * EACH);
        c.fillRect(i * slot, h - up(k * EACH + part) + (part === EACH ? 2 : 0), slot - gap, up(part) - (part === EACH ? 2 : 0));
      }
      if (this.week[i] === 0) c.fillRect(i * slot, h - 2, slot - gap, 2);
      c.globalAlpha = 1;
    }

    const ground = up(Math.max(this.high[on], 0));
    this.y = calm ? ground : lerp(this.y, ground, 1 - Math.exp(-dt * 9));
    const asleep = this.week[on] === 0;
    this.head.set(asleep ? "asleep" : "done");
    this.head.sense(null);
    this.head.step(now, dt);
    const X = clamp(this.x * w, s / 2, w - s / 2);
    const hop = asleep || calm ? 0 : Math.abs(Math.sin(now / 170)) * s * 0.05;
    const Y = h - this.y - s * 0.46 - hop;
    this.head.draw(c, X, Y, s);
    if (asleep) {
      c.fillStyle = ink.outlineColor;
      for (let k = 0; k < 3; k++) {
        const t = calm ? 1 : (now / 1700 + k / 3) % 1;
        c.globalAlpha = calm ? 1 : Math.sin(t * Math.PI);
        c.font = `${s * (0.17 + k * 0.04)}px ${ink.fontFamily}`;
        c.fillText("z", X + s * (0.3 + (calm ? k * 0.14 : t * 0.4)), Y - s * (0.3 + (calm ? k * 0.16 : t * 0.4)));
      }
      c.globalAlpha = 1;
    }
  }
}
