import { clamp, lerp, pointer, smooth } from "../building/ticker";
import { SANS } from "../building/palette";
import type { Ctx, Pose } from "./bots";
import { CRATER, css, groundAt, INK, LIT, MONO, MOON, RINGS, skyAt, sunAt, UNLIT, WHITE } from "./colours";

export const TAU = Math.PI * 2;
export const span = (v: number, a: number, b: number) => smooth((v - a) / (b - a));

/**
 * Scrolling is time: [screens scrolled, the hour]. Around the moments an hour takes longer, and
 * between them the day hurries.
 */
const KEYS: [screens: number, hour: number][] = [
  [0, 0], [1.1, 1.85], [2.2, 2.4], [3.6, 8.98], [4.7, 9.3], [5.8, 13.118], [7.5, 13.42], [8.3, 15.32], [9.1, 15.6], [10.1, 17.96], [11.6, 18.22], [13.3, 24],
];
/** Where the day is over, where the planet is far away, and all of it (tasks-day.css has it with one screen more). */
export const DAY_END = 13.3;
export const ZOOM_END = 14.5;

const between = (v: number, from: 0 | 1, to: 0 | 1) => {
  for (let i = 1; i < KEYS.length; i++) {
    const a = KEYS[i - 1];
    const b = KEYS[i];
    if (v <= b[from]) return lerp(a[to], b[to], clamp((v - a[from]) / (b[from] - a[from]), 0, 1));
  }
  return KEYS[KEYS.length - 1][to];
};
export const hourAt = (screens: number) => between(screens, 0, 1);
export const screensAt = (hour: number) => between(hour, 1, 0);

/** A place on the screen, and how far the ground is turned there. */
export interface Spot {
  x: number;
  y: number;
  a: number;
}

interface Plane {
  x: number;
  y: number;
  s: number;
  dir: 1 | -1;
}

const STARS = Array.from({ length: 74 }, (_, i) => {
  const part = (v: number) => v - Math.floor(v);
  return { a: part(Math.sin(i * 91.7) * 43758.5) * TAU, r: part(Math.sin(i * 47.3 + 9) * 23421.6), s: 0.6 + part(Math.sin(i * 12.9) * 9871.1) ** 3 * 1.7 };
});
/** [hour, kind]: a house, a tower, a long house, a tree. */
const HOUSES: [hour: number, kind: 0 | 1 | 2 | 3][] = [
  [3.05, 1], [3.5, 3], [4.05, 0], [4.5, 2], [5.1, 1], [5.55, 3], [6.05, 0], [6.5, 1], [7.1, 3], [7.55, 2], [10.35, 3], [10.8, 0], [11.3, 1], [11.85, 3],
  [16.4, 2], [16.85, 3], [19.35, 1], [19.75, 3], [20.3, 0], [20.75, 2], [21.35, 1], [21.8, 3], [22.25, 0],
];

/** The planet with its day on it: what time it is, where everything is, and the sky and the ground. */
export class World {
  w = 0;
  h = 0;
  /** A phone's layout. */
  mob = false;
  /** A phone on its side: one small column of words, and everything smaller. */
  short = false;
  /** Higher than it's wide: the day's last words go over the planet, not to its sides. */
  upright = false;
  /** Reduced motion: whatever happens has happened at once. */
  still = false;
  /** The hour, how far the planet has pulled away (0 to 1), and the hours the sky has run ahead of it. */
  T = 0;
  Z = 0;
  spin = 0;
  /** Seconds the page has run, and the same for what only idles (it stands still under reduced motion). */
  now = 0;
  vis = 0;

  // Worked out by `see` every frame.
  z = 0;
  /** The planet: its middle, its radius, its top edge, and what a pixel of the scenes' drawings is on it. */
  cx = 0;
  cy = 0;
  R = 1;
  P = 1;
  P0 = 1;
  rim = 0;
  rim0 = 0;
  /** Pixels of ground in an hour. */
  hour = 1;
  /** The sky's own time, the sun or the moon in it, and its colours. */
  t = 0;
  day = false;
  oy = 0;
  rx = 1;
  ry = 1;
  dr = 0;
  dx = 0;
  dy = 0;
  /** The top of the moon over the whole planet, at midnight. */
  moonTop = 0;
  sky = 0;
  ground = INK;

  private planes: Plane[] = [];
  private said = new Map<string, { text: string; until: number }>();

  resize(w: number, h: number) {
    this.w = w;
    this.h = h;
    this.short = h < 520 && w > h;
    this.mob = w < 768 && !this.short;
    this.upright = this.mob || h > w;
  }

  see() {
    const { w, h, mob, short } = this;
    const z = smooth(this.Z);
    const far = Math.min(w, h) * (mob ? 0.34 : 0.255);
    const near = Math.max(w * 1.04, 560);
    this.z = z;
    this.rim0 = short ? h - 150 : clamp(h - (mob ? clamp(200 + (h - 640) * 0.304, 200, 262) : 266), h * 0.52, h * 0.72);
    this.P0 = short ? h / 780 : mob ? 0.62 : clamp(Math.min(w / 1350, h / 830), 0.62, 1.25);
    this.R = near * (far / near) ** z;
    this.P = this.P0 * (((far / 234) * 0.26) / this.P0) ** z;
    this.cx = w / 2;
    const end = h * (this.upright ? 0.56 : short ? 0.57 : 0.515) - far;
    this.rim = lerp(this.rim0, end, z);
    this.cy = this.rim + this.R;
    this.hour = (this.R * TAU) / 24;
    const t = (((this.T + this.spin) % 24) + 24) % 24;
    this.t = t;
    this.day = t > 5.35 && t < 18.95;
    const along = this.day ? (t - 5.35) / 13.6 : ((t < 12 ? t + 24 : t) - 18.95) / 10.4;
    const angle = (along - 0.5) * Math.PI;
    // From far away: how high over the ground the moon goes, and its size.
    const orbit = mob ? 64 : Math.min(104, h * 0.12);
    const moon = mob ? 22 : Math.min(40, h * 0.045);
    this.moonTop = end - orbit - moon;
    this.oy = lerp(this.rim0 + h * 0.19, this.cy, z);
    this.rx = lerp(w * (mob ? 0.4 : 0.43), far + orbit, z);
    this.ry = lerp(this.oy - h * (mob ? 0.2 : 0.245), far + orbit, z);
    this.dr = lerp(mob ? 54 : Math.min(w, h) * 0.125, moon, z);
    this.dx = this.cx + this.rx * Math.sin(angle);
    this.dy = this.oy - this.ry * Math.cos(angle);
    this.sky = skyAt(t);
    this.ground = css(groundAt(t));
  }

  /**
   * How far down in the ground something tall is, from 0 to 1. It goes in from the first hour to the
   * second, or comes out of it, so nothing stands before what the sky says at the hours between.
   * A phone's words end above it, and on the whole planet everything stands.
   */
  sunk(from: number, to: number) {
    return this.mob ? 0 : span(this.T, from, to) * (1 - this.z);
  }

  /** How big something tall is on a phone that isn't: it ends under the words, which take `words` pixels. */
  fits(tall: number, words: number) {
    return this.mob ? clamp((this.rim0 - words) / this.P0 / tall, 0.5, 1) : 1;
  }

  near(from: number, to: number) {
    return this.T >= from && this.T <= to;
  }

  /** A scene says something for a moment instead of its usual line. */
  speak(id: string, text: string, seconds = 3.4) {
    this.said.set(id, { text, until: this.now + seconds });
  }
  told(id: string) {
    const s = this.said.get(id);
    return s && s.until > this.now ? s.text : null;
  }

  /** Where the eyes of someone standing there go to follow the pointer. */
  look(hour: number, x: number, y: number): Pose {
    if (pointer.x === null || pointer.y === null || this.still) return {};
    const p = this.spot(hour, x, y);
    const dx = pointer.x - p.x;
    const dy = pointer.y - p.y;
    const d = Math.hypot(dx, dy) || 1;
    const k = Math.min(1, d / 160);
    return { turn: (dx / d) * k * 0.8, eyeX: (dx / d) * k * 0.7, eyeY: (dy / d) * k * 0.8 };
  }

  /** How open its eyes are: everybody blinks at their own pace. */
  lids(seed: number) {
    if (this.still) return 1;
    const u = (this.vis + seed * 3.7) % (3.4 + (seed % 2));
    return u < 0.13 ? Math.abs(u / 0.065 - 1) : 1;
  }

  /** Where that hour of the ground is on the screen. */
  spot(hour: number, x = 0, y = 0): Spot {
    const a = ((hour - this.T) / 24) * TAU;
    const r = this.R - y * this.P;
    return { x: this.cx + Math.sin(a) * r + Math.cos(a) * x * this.P, y: this.cy - Math.cos(a) * r + Math.sin(a) * x * this.P, a };
  }

  /** The hour of the ground under a point of the screen, and how high that point is over it. */
  under(x: number, y: number) {
    const a = Math.atan2(x - this.cx, this.cy - y);
    return { hour: this.T + (a / TAU) * 24, up: (Math.hypot(x - this.cx, y - this.cy) - this.R) / this.P };
  }

  /** Draws standing at an hour: (0, 0) is the ground, up is away from the planet. Skipped where nobody sees it. */
  at(g: Ctx, hour: number, draw: () => void, reach = 420) {
    const d = ((((hour - this.T) % 24) + 36) % 24) - 12;
    if (this.z < 0.02 && Math.abs(d) * this.hour > this.w / 2 + reach * this.P) return;
    g.save();
    g.translate(this.cx, this.cy);
    g.rotate((d / 24) * TAU);
    g.translate(0, -this.R);
    g.scale(this.P, this.P);
    draw();
    g.restore();
  }

  /** The call to your address, as a paper plane. */
  send(from: Spot) {
    if (!this.still && this.planes.length < 14 && this.z < 0.5) this.planes.push({ x: from.x, y: from.y, s: 0, dir: from.x > this.w * 0.7 ? -1 : 1 });
  }

  drawPlanes(g: Ctx, dt: number) {
    const k = this.mob ? 0.8 : 1.15;
    this.planes = this.planes.filter((p) => (p.s += dt * 0.62) <= 1.3);
    for (const p of this.planes) {
      const along = (s: number) => [p.x + p.dir * (s * s * 0.55 + s * 0.35) * this.w, p.y - Math.sin(Math.min(1.35, s * 1.25)) * this.h * 0.42 + Math.sin(s * 9) * 10];
      const [x, y] = along(p.s);
      const [x2, y2] = along(p.s + 0.01);
      g.save();
      g.translate(x, y);
      g.rotate(Math.atan2(y2 - y, x2 - x));
      g.scale(k, k * p.dir);
      g.lineJoin = "round";
      g.strokeStyle = INK;
      g.lineWidth = 1.6;
      for (const [fill, a, b] of [[WHITE, [-22, -17], [-13, 0]], ["#c9c9c9", [-13, 0], [-19, 13]]] as const) {
        g.fillStyle = fill;
        g.beginPath();
        g.moveTo(30, 0);
        g.lineTo(a[0], a[1]);
        g.lineTo(b[0], b[1]);
        g.closePath();
        g.fill();
        g.stroke();
      }
      g.restore();
    }
  }

  drawSky(g: Ctx) {
    const { t, w, h } = this;
    g.fillStyle = css(this.sky);
    g.fillRect(0, 0, w, h);
    const night = 1 - span(t, 3.6, 5.4) + span(t, 19.4, 21.2);
    if (night > 0.01) {
      g.fillStyle = WHITE;
      const near = this.R + 30;
      const far = Math.max(Math.hypot(w / 2, this.cy), near + 200);
      for (const s of STARS) {
        const a = s.a - ((this.T + this.spin) / 24) * TAU * 0.35;
        const r = lerp(near, far, Math.sqrt(s.r) * 0.98 + 0.02);
        // More of the ring is on screen when the planet is small: spread them over what shows.
        const spread = this.z < 0.5 ? ((((a % TAU) + TAU) % TAU) - Math.PI) * 0.24 * (w > 900 ? 1 : 0.8) : a;
        const x = this.cx + Math.sin(spread) * r;
        const y = this.cy - Math.cos(spread) * r;
        if (x < 0 || x > w || y < 0 || y > h) continue;
        g.globalAlpha = night * (0.35 + 0.5 * Math.abs(Math.sin(s.r * 40 + this.vis * 0.35)));
        g.beginPath();
        g.arc(x, y, s.s, 0, TAU);
        g.fill();
      }
      g.globalAlpha = 1;
    }
    // First and last light: flat rings that rise off the ground and sink back.
    const dawn = span(t, 5.2, 6.5) * (1 - span(t, 7.1, 8.3));
    const dusk = span(t, 16.7, 17.9) * (1 - span(t, 18.7, 19.7));
    const lift = Math.max(dawn, dusk);
    if (lift > 0.01) {
      for (let i = 2; i >= 0; i--) {
        g.fillStyle = css(this.sky + RINGS[i] * smooth(lift * 1.4));
        g.beginPath();
        g.arc(this.cx, this.cy, this.R + [46, 118, 214][i] * this.P * lift * 1.15, 0, TAU);
        g.fill();
      }
    }
    if (this.dy > h + this.dr) return;
    g.fillStyle = this.day ? css(sunAt(t)) : MOON;
    g.beginPath();
    g.arc(this.dx, this.dy, this.dr, 0, TAU);
    g.fill();
    if (this.day) return;
    g.fillStyle = CRATER;
    for (const [x, y, r] of [[-0.36, -0.28, 0.2], [0.3, 0.34, 0.28], [0.36, -0.36, 0.1], [-0.3, 0.44, 0.11]]) {
      g.beginPath();
      g.arc(this.dx + x * this.dr, this.dy + y * this.dr, r * this.dr, 0, TAU);
      g.fill();
    }
  }

  drawHouses(g: Ctx) {
    const { t } = this;
    const lit = (t > 4.9 && t < 7.4) || (t > 17.2 && t < 23);
    for (const [i, [hour, kind]] of HOUSES.entries()) {
      this.at(g, hour, () => {
        g.fillStyle = this.ground;
        if (kind === 3) {
          // A tree, leaning a little in the wind.
          g.rotate(Math.sin(this.vis * 0.8 + i) * 0.018);
          g.fillRect(-4, -60, 8, 70);
          g.beginPath();
          g.ellipse(0, -92, 34, 46, 0, 0, TAU);
          g.fill();
          return;
        }
        const W = [96, 74, 128][kind];
        const H = [92, 142, 78][kind];
        g.beginPath();
        g.moveTo(-W / 2, 12);
        g.lineTo(-W / 2, -H);
        if (kind === 1) g.lineTo(-W / 2, -H - 26);
        else g.lineTo(0, -H - 44);
        g.lineTo(W / 2, -H);
        g.lineTo(W / 2, 12);
        g.fill();
        const cols = kind === 2 ? 3 : 2;
        for (let r = 0; r < [2, 3, 1][kind]; r++) {
          for (let c = 0; c < cols; c++) {
            const on = lit && Math.sin(i * 7.3 + r * 3.1 + c * 5.7) > (t > 21.5 || t < 5.6 ? 0.55 : -0.35);
            g.fillStyle = on ? LIT : UNLIT;
            g.fillRect(-((cols - 1) * 32) / 2 + c * 32 - 8, -H + 14 + r * 38, 16, 20);
          }
        }
      }, 120);
    }
  }

  /** The ground, which is a dial: a line for every quarter of an hour, and a number for every hour. */
  drawPlanet(g: Ctx) {
    g.fillStyle = this.ground;
    g.beginPath();
    g.arc(this.cx, this.cy, this.R, 0, TAU);
    g.fill();
    const { mob, z, T } = this;
    const reach = z > 0.05 ? 12 : Math.asin(Math.min(1, this.w / 2 / this.R + 0.05)) * (24 / TAU);
    const k = lerp(mob ? 0.86 : 1, mob ? 0.62 : 0.8, z);
    g.textAlign = "center";
    g.textBaseline = "middle";
    g.font = `600 ${lerp(mob ? 19 : 23, 14, z) * k}px ${MONO}`;
    g.fillStyle = WHITE;
    for (let q = Math.ceil((T - reach) * 4); q < (T + reach) * 4; q++) {
      const hour = q / 4;
      const whole = q % 4 === 0;
      g.save();
      g.translate(this.cx, this.cy);
      g.rotate(((hour - T) / 24) * TAU);
      g.translate(0, -this.R);
      g.globalAlpha = whole ? 0.95 : 0.34;
      g.fillRect(-1, 7 * k, 2, (whole ? 13 : 7) * k);
      if (whole) {
        g.globalAlpha = Math.abs(hour - T) < 0.13 ? 1 : 0.7;
        g.fillText(String(((hour % 24) + 24) % 24).padStart(2, "0"), 0, lerp(37, 32, z) * k);
      }
      g.restore();
    }
  }

  /** Text on the canvas in the page's own face. */
  font(g: Ctx, weight: number, size: number) {
    g.font = `${weight} ${size}px ${SANS}`;
  }
}
