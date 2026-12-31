import type { Bot } from "../../bots";
import { Head } from "../../building/head";
import { fillOf, SANS } from "../../building/palette";
import { clamp, lerp, smooth, still } from "../../building/ticker";
import { FULL, LAMPS, MOST, POINTS, STEP, type Evening, type Point } from "./evening";

/** The page's own graphs of the evening. Each is drawn on a canvas `w` by `h`, with the time going left. */

export type Inks = { fg: string; bg: string; panel: string; muted: string; bar: string; line: string; line2: string; accent: string };
export type Draw = (c: CanvasRenderingContext2D, w: number, h: number, evening: Evening, ink: Inks, now: number, dt: number) => void;

export function inksOf(el: Element): Inks {
  const s = getComputedStyle(el);
  const of = (name: string) => s.getPropertyValue(`--${name}`).trim();
  return { fg: of("fg"), bg: of("bg"), panel: of("panel"), muted: of("muted"), bar: of("viz-other"), line: of("line"), line2: of("line-2"), accent: of("accent") };
}

/** Where the two big graphs end on the right, so what's one above the other happened at the same time. */
export const roomFor = (w: number) => (w < 640 ? 46 : 300);

const LABEL = 13;
const font = (px: number, weight = 400) => `${weight} ${px}px ${SANS}`;

/** Where the point `i` stands: the newest is still coming in. */
const along = (evening: Evening, right: number) => {
  const last = evening.points.length - 1;
  const px = right / POINTS;
  return (i: number) => right + (i - last + 1 - evening.part) * px;
};
/** Something about the shop right now, between its last two points. */
const nowOf = (evening: Evening, of: (p: Point) => number) => {
  const { points, part } = evening;
  return lerp(of(points[points.length - 2]), of(points[points.length - 1]), part);
};

/** The end of a line: a dot with the ground around it. */
function tip(c: CanvasRenderingContext2D, x: number, y: number, fill: string, ground: string, r = 5) {
  c.beginPath();
  c.arc(x, y, r + 2.5, 0, 7);
  c.fillStyle = ground;
  c.fill();
  c.beginPath();
  c.arc(x, y, r, 0, 7);
  c.fillStyle = fill;
  c.fill();
}

/** Everybody who's in the shop. */
export const people: Draw = (c, w, h, evening, ink) => {
  const right = w - roomFor(w);
  const top = 14;
  const base = h - 7;
  const x = along(evening, right);
  const y = (n: number) => base - (n / (FULL * 1.05)) * (base - top);
  c.lineWidth = 1;
  c.font = font(LABEL);
  c.textBaseline = "middle";
  for (const n of [100, 200, 300]) {
    c.strokeStyle = ink.line;
    c.beginPath();
    c.moveTo(0, Math.round(y(n)) + 0.5);
    c.lineTo(right, Math.round(y(n)) + 0.5);
    c.stroke();
  }
  c.strokeStyle = ink.line2;
  c.beginPath();
  c.moveTo(0, base + 0.5);
  c.lineTo(w, base + 0.5);
  c.stroke();

  c.save();
  c.beginPath();
  c.rect(0, 0, right, h);
  c.clip();
  c.beginPath();
  evening.points.forEach((p, i) => (i ? c.lineTo(x(i), y(p.people)) : c.moveTo(x(i), y(p.people))));
  c.strokeStyle = ink.accent;
  c.lineWidth = w < 640 ? 2 : 2.5;
  c.lineJoin = c.lineCap = "round";
  c.stroke();
  c.lineTo(right + 9, base);
  c.lineTo(x(0), base);
  c.closePath();
  c.globalAlpha = 0.12;
  c.fillStyle = ink.accent;
  c.fill();
  c.restore();

  c.fillStyle = ink.muted;
  for (const n of [100, 200, 300]) c.fillText(String(n), right + 13, y(n));
  tip(c, right, y(nowOf(evening, (p) => p.people)), ink.accent, ink.panel);
};

/** One of the shop's copies as it is now, at the end of its bar: a small shop window, lit. */
function shopWindow(c: CanvasRenderingContext2D, x: number, y: number, s: number, ink: Inks, on: number) {
  const w = s * 1.45;
  c.fillStyle = ink.panel;
  c.fillRect(x - 3, y - 2, w + 6, s + 4);
  c.beginPath();
  c.roundRect(x, y, w, s, s * 0.2);
  c.fillStyle = on ? ink.fg : ink.panel;
  c.fill();
  c.strokeStyle = on ? ink.fg : ink.line2;
  c.lineWidth = 1.5;
  c.stroke();
  lamp(c, x + w / 2, y + s * 0.5, s * 0.72, on ? ink.accent : ink.line2);
}

/** A desk lamp `s` tall around (x, y). */
function lamp(c: CanvasRenderingContext2D, x: number, y: number, s: number, fill: string) {
  c.fillStyle = fill;
  c.beginPath();
  c.moveTo(x - s * 0.2, y - s * 0.5);
  c.lineTo(x + s * 0.2, y - s * 0.5);
  c.lineTo(x + s * 0.42, y + s * 0.08);
  c.lineTo(x - s * 0.42, y + s * 0.08);
  c.closePath();
  c.fill();
  c.fillRect(x - s * 0.05, y + s * 0.08, s * 0.1, s * 0.34);
  c.beginPath();
  c.roundRect(x - s * 0.24, y + s * 0.4, s * 0.48, s * 0.1, s * 0.05);
  c.fill();
}

/** A bar for every copy of the shop, as long as it ran. Under it, the time. Nobody there, no bars. */
export const copies: Draw = (c, w, h, evening, ink) => {
  const right = w - roomFor(w);
  const base = h - 30;
  const x = along(evening, right);
  const { points } = evening;
  const px = right / POINTS;
  const each = base / MOST;
  const thick = Math.min(20, each - 5);

  // The time, every half hour (every quarter where there's room).
  c.font = font(LABEL);
  c.textBaseline = "alphabetic";
  c.textAlign = "center";
  c.fillStyle = ink.muted;
  const every = w < 640 ? 30 : 15;
  const clock = evening.clock - STEP * (1 - evening.part);
  for (let m = Math.floor(clock / every) * every; m > clock - 100; m -= every) {
    const at = right - ((clock - m) / STEP) * px;
    if (at < 24 || at > right - 18) continue;
    const of = (m + 1440) % 1440;
    c.fillText(`${String(Math.floor(of / 60)).padStart(2, "0")}:${String(of % 60).padStart(2, "0")}`, at, h - 8);
  }

  c.save();
  c.beginPath();
  c.rect(0, 0, right, h);
  c.clip();
  c.strokeStyle = ink.line2;
  c.lineWidth = 1;
  c.beginPath();
  c.moveTo(0, base + 0.5);
  c.lineTo(right, base + 0.5);
  c.stroke();
  c.fillStyle = ink.bar;
  for (let k = 0; k < MOST; k++) {
    for (let i = 0; i < points.length; i++) {
      if (points[i].copies <= k) continue;
      const from = i;
      while (i < points.length && points[i].copies > k) i++;
      // It goes on under the edge as long as it's running.
      const to = i === points.length ? right + 20 : x(i);
      const start = from === 0 ? -20 : x(from);
      if (to - start < 3) continue;
      c.beginPath();
      c.roundRect(start, base - (k + 1) * each + 2, to - start - 2, thick, Math.min(5, thick / 3));
      c.fill();
    }
  }
  // Where nothing ran, it says so.
  c.font = font(w < 640 ? 14 : 16, 500);
  c.textBaseline = "middle";
  for (let i = 0; i < points.length; i++) {
    if (points[i].copies) continue;
    const from = Math.max(0, x(i));
    while (i < points.length && !points[i].copies) i++;
    const to = Math.min(right, i === points.length ? right : x(i));
    const words = ["Asleep, costs nothing", "Asleep, free", "Asleep"].find((t) => c.measureText(t).width < to - from - 20);
    if (!words) continue;
    c.fillStyle = ink.fg;
    c.fillText(words, (from + to) / 2, base - each * 1.1);
  }
  c.restore();

  const n = points[points.length - 1].copies;
  const s = Math.min(thick, w < 640 ? 20 : 24);
  for (let k = 0; k < Math.max(1, n); k++) shopWindow(c, right + 6, base - (k + 1) * each + 2 + (thick - s) / 2, s, ink, n);
  c.textAlign = "left";
};

/** Every lamp there is. A sold one goes out. */
export function shelf(): Draw {
  /** How lit each lamp is, from 0 to 1. */
  const lit: number[] = Array.from({ length: LAMPS }, () => -1);
  return (c, w, h, evening, ink, _now, dt) => {
    const across = 20;
    const down = LAMPS / across;
    const cell = Math.min(w / across, h / down);
    const [gx, gy] = [w / across, h / down];
    const s = cell * 0.78;
    for (let i = 0; i < LAMPS; i++) {
      const on = i < evening.lamps ? 1 : 0;
      // A delivery is put on the shelf from the first to the last.
      const slow = on ? 0.02 + (i / LAMPS) * 0.7 : 0.35;
      lit[i] = still() || lit[i] < 0 ? on : lerp(lit[i], on, 1 - Math.exp(-dt / slow));
      const x = gx * ((i % across) + 0.5);
      const y = gy * (Math.floor(i / across) + 0.5);
      lamp(c, x, y, s, ink.line2);
      if (lit[i] < 0.02) continue;
      // The one that's being sold lifts off.
      const gone = on ? 0 : 1 - lit[i];
      c.globalAlpha = lit[i];
      lamp(c, x, y - gone * s * 0.7, s * (1 + gone * 0.25), ink.accent);
      c.globalAlpha = 1;
    }
  };
}

/** What each bot put live today, with its head at the end of its line. */
export function race(bots: readonly Bot[]): Draw {
  const heads = bots.map((b) => new Head(b.seed, b.color, "writing"));
  let low = NaN;
  let high = NaN;
  let seen: readonly number[] | null = null;
  return (c, w, h, evening, ink, now, dt) => {
    const { points } = evening;
    const size = clamp(w * 0.1, 44, 68);
    const right = w - size * 0.5 - (w < 520 ? 74 : 104);
    const x = along(evening, right);
    const last = points[points.length - 1].live;
    // The picture follows them up.
    const from = Math.min(...points[0].live) - 0.6;
    const to = Math.max(...last);
    const k = still() || Number.isNaN(low) ? 1 : 1 - Math.exp(-dt / 0.9);
    low = Number.isNaN(low) ? from : lerp(low, from, k);
    high = Number.isNaN(high) ? to : lerp(high, to, k);
    const y = (n: number) => h - 20 - ((n - low) / (high - low)) * (h - 20 - size * 0.75);
    const settling = smooth(evening.part);

    bots.forEach((bot, b) => {
      c.save();
      c.beginPath();
      c.rect(0, 0, right, h);
      c.clip();
      c.beginPath();
      points.forEach((p, i) => {
        if (i) c.lineTo(x(i), y(points[i - 1].live[b]));
        c[i ? "lineTo" : "moveTo"](x(i), y(p.live[b]));
      });
      c.strokeStyle = fillOf(bot.color);
      c.lineWidth = 2.5;
      c.lineJoin = "round";
      c.stroke();
      c.restore();
      const was = points[points.length - 2].live[b];
      const Y = y(lerp(was, last[b], settling));
      const head = heads[b];
      if (seen && seen[b] !== last[b]) head.nod();
      head.step(now, dt);
      c.beginPath();
      c.arc(right, Y, size * 0.52, 0, 7);
      c.fillStyle = ink.panel;
      c.fill();
      head.draw(c, right, Y, size);
      c.textBaseline = "middle";
      c.fillStyle = ink.fg;
      c.font = font(w < 520 ? 18 : 22, 600);
      c.fillText(String(last[b]), right + size * 0.66, Y - 8);
      c.fillStyle = ink.muted;
      c.font = font(LABEL);
      c.fillText(bot.name, right + size * 0.66, Y + 12);
    });
    seen = last;
  };
}

/** What's waiting in the back, a column every few minutes. */
export function pile(): Draw {
  let high = 30;
  return (c, w, h, evening, ink, _now, dt) => {
    const { points, part } = evening;
    const EACH = 2 / STEP;
    const base = h - 1;
    const most = Math.max(24, ...points.map((p) => p.waiting));
    high = still() ? most : lerp(high, most, 1 - Math.exp(-dt / 0.8));
    const right = w;
    const px = right / POINTS;
    const total = Math.round((evening.clock + 1440) / STEP);
    const wide = EACH * px;
    c.strokeStyle = ink.line2;
    c.lineWidth = 1;
    c.beginPath();
    c.moveTo(0, base + 0.5);
    c.lineTo(w, base + 0.5);
    c.stroke();
    // Columns stand on the clock, so one keeps its height while it goes by.
    const newest = Math.floor(total / EACH);
    for (let k = newest; k >= newest - POINTS / EACH - 1; k--) {
      const i = points.length - 1 - (total - k * EACH);
      const p = k === newest ? points[points.length - 1] : points[Math.max(0, i + EACH - 1)];
      if (!p || i + EACH < 0) continue;
      const tall = (p.waiting / high) * (h - 28);
      if (!tall) continue;
      const at = right + (k * EACH - total + 1 - part) * px;
      c.fillStyle = k === newest ? ink.accent : ink.bar;
      c.beginPath();
      c.roundRect(at + 1, base - tall, Math.max(2, Math.min(wide, right - at) - 3), tall, [Math.min(4, wide / 3), Math.min(4, wide / 3), 0, 0]);
      c.fill();
    }
  };
}
