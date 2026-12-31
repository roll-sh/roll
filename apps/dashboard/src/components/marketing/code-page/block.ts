import type { BotColor } from "@/lib/bot-color";
import { clamp, lerp, smooth } from "../building/ticker";
import { Body } from "./bodies";
import { fillOf, inkOf, MONO, SANS, tones } from "./colors";

/** What a block is doing: standing on main, falling freely, on its way somewhere, or in a bot's hands. */
export type Doing = "stands" | "falls" | "travels" | "held";

interface Trip {
  from: { x: number; y: number; angle: number; scale: number } | null;
  to: { x: number; y: number; angle: number; scale: number };
  seconds: number;
  arc: number;
  /** Seconds into it, under 0 while it waits. */
  t: number;
  /** How far down it is, of how far along: a block that lands falls faster and faster. */
  ease: (t: number) => number;
  done: () => void;
}

export const fallen = (t: number) => t * t;
/** The line a cracked change breaks along, in shares of its height. */
const CRACK = [[0.02, -0.5], [-0.05, -0.26], [0.05, -0.08], [-0.045, 0.14], [0.04, 0.3], [-0.02, 0.5]];

const spaced = (c: CanvasRenderingContext2D, font: string, spacing: number) => {
  c.font = font;
  c.letterSpacing = `${spacing}px`;
};

/** A block of the first screen: a word of the headline, or a change. */
export class Block extends Body {
  doing: Doing = "travels";
  scale = 1;
  /** Squashed by a landing, 1 to 0. */
  squash = 0;
  /** It just landed: it has its bot's colour for so many seconds, the last one fading. */
  glow = 0;
  shake = 0;
  /** Broken in two, 0 to 1. */
  crack = 0;
  cracking = false;
  /** How much of it the queue has tested; null when it isn't in the queue. */
  tested: number | null = null;
  failed = false;
  /** On its second try, after its bot fixed it. */
  again = false;
  /** Dropped by hand: it breaks main when it lands. */
  broken = false;
  landed = false;
  /** Its place in the queue. */
  spot = { x: 0, y: 0, scale: 1 };
  /** A word's place in the headline, and its row from the bottom. */
  home: { x: number; y: number; row: number } | null = null;
  private trip: Trip | null = null;
  private hop = { y: 0, v: 0 };
  private lines: { size: number; text: string[]; pad: number; aside: boolean } | null = null;

  /** `bot` is who pushed it; a word has none. */
  constructor(w: number, h: number, readonly text: string, readonly aside: string, readonly color: BotColor, readonly bot: string | null) {
    super(w, h);
    this.fix();
  }

  override resize(w: number, h: number) {
    super.resize(w, h);
    this.lines = null;
  }
  stand() {
    this.doing = "stands";
    this.fix();
  }
  fall() {
    this.doing = "falls";
    this.trip = null;
    this.loosen();
  }
  get travelling() {
    return !!this.trip;
  }
  jump(speed: number) {
    this.hop = { y: 0, v: -speed };
  }

  /** Sends it there. The promise waits for it to arrive, for good if it's sent elsewhere first. */
  go(to: { x: number; y: number; angle?: number; scale?: number }, seconds: number, { arc = 0, delay = 0, ease = smooth } = {}): Promise<void> {
    this.doing = "travels";
    this.fix();
    return new Promise((done) => (this.trip = { from: null, to: { angle: 0, scale: 1, ...to }, seconds, arc, t: -delay, ease, done }));
  }

  step(dt: number) {
    const { trip } = this;
    if (trip && (trip.t += dt) >= 0) {
      const from = (trip.from ??= { x: this.x, y: this.y, angle: this.angle, scale: this.scale });
      const u = Math.min(1, trip.t / trip.seconds);
      const e = trip.ease(u);
      this.x = lerp(from.x, trip.to.x, trip.ease === fallen ? smooth(u) : e);
      this.y = lerp(from.y, trip.to.y, e) - trip.arc * 4 * u * (1 - u);
      this.angle = lerp(from.angle, trip.to.angle, e);
      this.scale = lerp(from.scale, trip.to.scale, smooth(u));
      if (u >= 1) {
        this.trip = null;
        trip.done();
      }
    }
    this.squash *= Math.exp(-dt * 9);
    this.glow = Math.max(0, this.glow - dt);
    this.shake = Math.max(0, this.shake - dt * 2.2);
    if (this.cracking) this.crack = Math.min(1, this.crack + dt * 4.5);
    else if (this.again && this.crack) this.crack = Math.max(0, this.crack - dt * 3);
    const { hop } = this;
    if (hop.v) {
      hop.y += hop.v * dt * 22;
      hop.v += dt * 92;
      if (hop.y > 0) {
        this.hop = { y: 0, v: 0 };
        this.squash = 0.5;
      }
    }
  }

  draw(c: CanvasRenderingContext2D, now: number) {
    const { w, h, scale: s, squash, crack } = this;
    c.save();
    c.translate(this.x + Math.sin(now * 90) * 5 * this.shake, this.y + this.hop.y);
    c.rotate(this.angle);
    if (squash > 0.01) {
      c.translate(0, (h * s) / 2);
      c.scale(s * (1 + 0.03 * squash), s * (1 - 0.09 * squash));
      c.translate(0, -h / 2);
    } else c.scale(s, s);
    if (crack) {
      for (const side of [-1, 1]) {
        c.save();
        c.translate(side * h * 0.07 * crack, side * h * 0.05 * crack);
        c.rotate(side * 0.075 * crack);
        c.beginPath();
        c.moveTo(side * w, -h);
        for (const [x, y] of CRACK) c.lineTo(x * Math.min(w, h * 3), y * h);
        c.lineTo(side * w, h);
        c.closePath();
        c.clip();
        this.faces(c);
        c.restore();
      }
    } else this.faces(c);
    c.restore();
  }

  /** Its front: only an outline until it's tested, and red when that failed. A change has its bot's edge. */
  private faces(c: CanvasRenderingContext2D) {
    const { w, h, color, tested, glow } = this;
    const held = this.doing === "held";
    const { bg, fg, muted, danger, word, change, edge } = tones;
    if (this.home) return this.face(c, word, fg, edge);
    if (this.failed && !held) return this.face(c, bg, danger, danger, danger);
    const side = fillOf(color);
    if (held || tested === null || tested >= 1) {
      // The colour goes quickly, and the words change with it: they're readable all the way.
      const lit = Math.min(1, glow * 3);
      this.face(c, change, lit > 0.5 ? inkOf(color) : fg, edge, side, lit);
      return;
    }
    this.face(c, bg, muted, edge, side);
    if (!tested) return;
    c.save();
    c.beginPath();
    c.rect(-w / 2, -h / 2, w * tested, h);
    c.clip();
    this.face(c, change, fg, edge, side);
    c.restore();
  }

  private face(c: CanvasRenderingContext2D, fill: string, ink: string, edge: string, side?: string, lit = 0) {
    const { w, h, text } = this;
    c.beginPath();
    c.roundRect(-w / 2 + 2, -h / 2 + 2, w - 4, h - 4, this.home ? Math.min(18, h * 0.14) : Math.min(12, h * 0.18));
    c.fillStyle = fill;
    c.fill();
    if (side) {
      c.save();
      c.clip();
      c.fillStyle = side;
      c.fillRect(-w / 2, -h / 2, 6, h);
      c.globalAlpha *= lit;
      c.fillRect(-w / 2, -h / 2, w, h);
      c.restore();
    }
    c.strokeStyle = edge;
    c.lineWidth = 1;
    c.stroke();
    c.fillStyle = ink;
    c.textAlign = "left";
    c.textBaseline = "alphabetic";
    if (this.home) {
      const size = h / WORD_HEIGHT;
      spaced(c, wordFont(size), -0.05 * size);
      c.fillText(text, -w / 2 + (WORD_PAD / 2) * size, 0.275 * size);
      return;
    }
    const l = (this.lines ??= this.wrap(c));
    spaced(c, `600 ${l.size}px ${SANS}`, -0.03 * l.size);
    const line = l.size * 1.12;
    l.text.forEach((t, i) => c.fillText(t, -w / 2 + l.pad, l.size * 0.35 + (i - (l.text.length - 1) / 2) * line));
    if (!l.aside) return;
    spaced(c, `500 ${Math.max(10, l.size * 0.72)}px ${MONO}`, 0);
    c.textAlign = "right";
    c.globalAlpha *= 0.72;
    c.fillText(this.again ? "try 2" : this.aside, w / 2 - l.pad, l.size * 0.3);
    c.globalAlpha /= 0.72;
  }

  /** Its title as big as fits, on as many lines as it takes, and whether its size fits beside it. */
  private wrap(c: CanvasRenderingContext2D) {
    const { w, h } = this;
    const small = h < 44;
    const pad = small ? 13 : 18;
    let size = clamp(h * 0.3, small ? 11.5 : 14, 21);
    let text: string[] = [];
    let wide = 0;
    for (; ; size -= 0.5) {
      spaced(c, `600 ${size}px ${SANS}`, -0.03 * size);
      text = [""];
      for (const word of this.text.split(" ")) {
        const last = text[text.length - 1];
        const longer = last ? `${last} ${word}` : word;
        if (last && c.measureText(longer).width > w - 2 * pad) text.push(word);
        else text[text.length - 1] = longer;
      }
      wide = Math.max(...text.map((t) => c.measureText(t).width));
      if (size <= 9 || (text.length * size * 1.12 <= h - 12 && wide <= w - 2 * pad)) break;
    }
    spaced(c, `500 ${Math.max(10, size * 0.72)}px ${MONO}`, 0);
    return { size, text, pad, aside: text.length === 1 && wide + c.measureText("+000 −00").width + pad * 2 + 14 < w };
  }
}

/** A word's block is this much taller than its letters, and has this much room around them. */
export const WORD_HEIGHT = 1.1;
export const WORD_PAD = 0.34;
export const wordFont = (size: number) => `600 ${size}px ${SANS}`;
/** How wide a word's block is, for letters 1px tall. */
export function wordWidth(c: CanvasRenderingContext2D, text: string): number {
  spaced(c, wordFont(100), -5);
  return (c.measureText(text).width - 5) / 100 + WORD_PAD;
}
