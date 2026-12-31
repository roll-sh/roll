import { clamp, paint, play, still } from "../building/ticker";
import type { Copy } from "./copies";

/** One copy on the desk. `t` is how far it has flown: under 0 it hasn't been made yet, at 1 it has landed. */
interface Paper extends Copy {
  el: HTMLElement;
  i: number;
  t: number;
  /** Where it is and how fast it goes, in px and px a second, and where it wants to lie. */
  x: number;
  y: number;
  vx: number;
  vy: number;
  toX: number;
  toY: number;
  scale: number;
  half: number;
  hand: { dx: number; dy: number; x: number; y: number; at: number } | null;
}

const FLIGHT_SECONDS = 0.56;
/** As in secrets-page.css: under this the copies lie as they do on a phone. */
const PHONE = 760;

/** The desk every copy of the file lands on. Each one can be picked up and thrown. */
export class Desk {
  private readonly papers: Paper[];
  private from = { x: 0, y: 0 };
  private readonly gone = new AbortController();
  private readonly stopFrames: () => void;

  constructor(private readonly desk: HTMLElement, els: readonly HTMLElement[], copies: readonly Copy[]) {
    this.papers = copies.map((c, i) => ({ ...c, el: els[i], i, t: -1, x: 0, y: 0, vx: 0, vy: 0, toX: 0, toY: 0, scale: 1, half: 0, hand: null }));
    const { signal } = this.gone;
    for (const p of this.papers) this.hold(p, signal);
    window.addEventListener("resize", () => this.lay(), { signal });
    this.lay();
    this.stopFrames = play(desk, (now, dt) => this.frame(now, dt));
  }

  stop() {
    this.gone.abort();
    this.stopFrames();
  }

  /** Clears the desk. The next copies start from `file`, the one you're about to send. */
  clear(file?: Element) {
    for (const p of this.papers) {
      p.t = -1;
      p.hand = null;
      delete p.el.dataset.on;
    }
    if (!file) return;
    const f = file.getBoundingClientRect();
    const d = this.desk.getBoundingClientRect();
    this.from = { x: f.left + f.width / 2 - d.left, y: f.top - d.top };
  }

  /** Makes copy `i`: it flies out of the one it was made from. */
  launch(i: number) {
    const p = this.papers[i];
    p.t = 0;
    p.vx = p.vy = 0;
    this.draw(p, 0);
    p.el.dataset.on = "";
    paint();
  }

  /** All of them at once, where they'd come to lie. */
  spread() {
    for (const p of this.papers) {
      p.t = 1;
      p.x = p.toX;
      p.y = p.toY;
      p.vx = p.vy = 0;
      p.el.dataset.on = "";
      this.draw(p, 0);
    }
  }

  /** Something heavy lands on the desk: whatever lies near it is thrown aside, and settles back. */
  shove(by: Element) {
    if (still()) return;
    const b = by.getBoundingClientRect();
    const d = this.desk.getBoundingClientRect();
    const cx = b.left + b.width / 2 - d.left;
    const cy = b.top + b.height / 2 - d.top;
    for (const p of this.papers) {
      const dx = p.x - cx;
      const dy = p.y - cy;
      const far = Math.hypot(dx, dy) || 1;
      const push = 1500 * Math.max(0, 1 - far / 900);
      p.vx += (dx / far) * push;
      p.vy += (dy / far) * push;
    }
    this.desk.animate([{ translate: "0 0" }, { translate: "0 9px", offset: 0.25 }, { translate: "0 -4px", offset: 0.6 }, { translate: "0 0" }], 160);
  }

  /** Where every copy belongs on a desk this big. */
  private lay() {
    const w = this.desk.clientWidth;
    const h = this.desk.clientHeight;
    const phone = window.innerWidth <= PHONE;
    for (const p of this.papers) {
      const [x, y] = phone ? p.phone : p.at;
      p.toX = (w * x) / 100;
      p.toY = (h * y) / 100;
      p.scale = phone ? 0.66 : clamp(w / 1440, 0.72, 1.12) * 1.24;
      p.half = p.el.offsetHeight / 2;
    }
    paint();
  }

  private frame(now: number, dt: number) {
    for (const p of this.papers) {
      if (p.t < 0) continue;
      if (still()) {
        p.t = 1;
        if (!p.hand) [p.x, p.y] = [p.toX, p.toY];
      } else if (p.t < 1) p.t = Math.min(1, p.t + dt / FLIGHT_SECONDS);
      else if (p.hand) {
        p.vx *= 0.92;
        p.vy *= 0.92;
      } else {
        p.vx += ((p.toX - p.x) * 90 - p.vx * 13) * dt;
        p.vy += ((p.toY - p.y) * 90 - p.vy * 13) * dt;
        p.x += p.vx * dt;
        p.y += p.vy * dt;
      }
      this.draw(p, now);
    }
  }

  private draw(p: Paper, now: number) {
    let scale = p.scale;
    let turn = p.tilt;
    if (p.t < 1) {
      const k = 1 - (1 - p.t) ** 3;
      const from = p.from === null ? this.from : this.papers[p.from];
      p.x = from.x + (p.toX - from.x) * k;
      p.y = from.y + (p.toY - from.y) * k - Math.sin(Math.PI * k) * 90;
      scale *= 0.25 + 0.75 * k;
      turn += (1 - k) * (p.i % 2 ? 50 : -50);
    }
    let { x, y } = p;
    if (p.hand) {
      turn += clamp(p.vx / 90, -14, 14);
      scale *= 1.04;
    } else if (p.t === 1 && !still()) {
      x += Math.sin(now / 1900 + p.i * 1.7) * 2.2;
      y += Math.cos(now / 2300 + p.i) * 2.2;
    }
    p.el.style.transform = `translate(${x.toFixed(1)}px, ${(y - p.half).toFixed(1)}px) rotate(${turn.toFixed(2)}deg) scale(${scale.toFixed(3)})`;
  }

  /** Lets a copy be picked up, carried and thrown. */
  private hold(p: Paper, signal: AbortSignal) {
    const { el } = p;
    el.addEventListener(
      "pointerdown",
      (e) => {
        if (p.t < 1 || e.button) return;
        el.setPointerCapture(e.pointerId);
        el.dataset.held = "";
        p.hand = { dx: p.x - e.clientX, dy: p.y - e.clientY, x: e.clientX, y: e.clientY, at: e.timeStamp };
      },
      { signal },
    );
    el.addEventListener(
      "pointermove",
      (e) => {
        if (!p.hand) return;
        const ms = Math.max(8, e.timeStamp - p.hand.at);
        p.vx += (((e.clientX - p.hand.x) / ms) * 1000 - p.vx) * 0.4;
        p.vy += (((e.clientY - p.hand.y) / ms) * 1000 - p.vy) * 0.4;
        Object.assign(p.hand, { x: e.clientX, y: e.clientY, at: e.timeStamp });
        p.x = e.clientX + p.hand.dx;
        p.y = e.clientY + p.hand.dy;
        paint();
      },
      { signal },
    );
    const drop = () => {
      if (!p.hand) return;
      p.hand = null;
      delete el.dataset.held;
      p.toX = clamp(p.x + p.vx * 0.14, 30, this.desk.clientWidth - 30);
      p.toY = clamp(p.y + p.vy * 0.14, 30, this.desk.clientHeight - 20);
      paint();
    };
    el.addEventListener("pointerup", drop, { signal });
    el.addEventListener("pointercancel", drop, { signal });
  }
}
