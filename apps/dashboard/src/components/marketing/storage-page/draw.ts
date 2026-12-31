import { tiled } from "@roll/brand";
import { SANS } from "../building/palette";
import { clamp } from "../building/ticker";

/** What every picture on the page is drawn with. */

export type G = CanvasRenderingContext2D;
export type Paint = (g: G, w: number, h: number) => void;
/** A file as it lies on the desk, in its own units. `alt` is the colour it was changed to. */
export interface Art {
  name: string;
  w: number;
  h: number;
  draw: (g: G, w: number, h: number, alt?: string) => void;
}

export { SANS };
export const MONO = '"Geist Mono Variable", ui-monospace, monospace';
export const INK = "#16181a";
export const TAU = Math.PI * 2;

export const unit = (v: number) => clamp(v, 0, 1);
export const outCubic = (t: number) => 1 - (1 - t) ** 3;
export const inOut = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

/** Numbers that come out the same every time, so a picture is the same picture on every visit. */
export function rng(seed: number) {
  let h = seed | 0;
  return () => {
    h = (h + 0x6d2b79f5) | 0;
    let t = Math.imul(h ^ (h >>> 15), 1 | h);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** A canvas of its own, `w` by `h` real pixels. Its context is null where the browser gives none. */
export function sheetOf(w: number, h: number): [HTMLCanvasElement, G | null] {
  const c = document.createElement("canvas");
  c.width = Math.max(1, Math.ceil(w));
  c.height = Math.max(1, Math.ceil(h));
  return [c, c.getContext("2d")];
}

type Stop = string | [at: number, color: string];
const stopped = (l: CanvasGradient, stops: Stop[]) => {
  stops.forEach((s, i) => (typeof s === "string" ? l.addColorStop(i / (stops.length - 1), s) : l.addColorStop(...s)));
  return l;
};
export const lg = (g: G, x0: number, y0: number, x1: number, y1: number, ...stops: Stop[]) => stopped(g.createLinearGradient(x0, y0, x1, y1), stops);
export const rg = (g: G, x: number, y: number, r0: number, r1: number, ...stops: Stop[]) => stopped(g.createRadialGradient(x, y, r0, x, y, r1), stops);

type Fill = string | CanvasGradient;
export function disc(g: G, x: number, y: number, r: number, f: Fill) {
  g.fillStyle = f;
  g.beginPath();
  g.arc(x, y, r, 0, TAU);
  g.fill();
}
export function oval(g: G, x: number, y: number, rx: number, ry: number, a: number, f: Fill) {
  g.fillStyle = f;
  g.beginPath();
  g.ellipse(x, y, rx, ry, a, 0, TAU);
  g.fill();
}
export function poly(g: G, f: Fill, ...p: number[]) {
  g.fillStyle = f;
  g.beginPath();
  for (let i = 0; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]);
  g.closePath();
  g.fill();
}

interface Type {
  w?: number;
  f?: string;
  c?: string;
  a?: CanvasTextAlign;
  /** Tracking, in ems. */
  ls?: number;
}
export function txt(g: G, s: string, x: number, y: number, px: number, { w = 400, f = SANS, c = INK, a = "left", ls = 0 }: Type = {}) {
  g.font = `${w} ${px}px ${f}`;
  // Older Safari has none: the words are only a little wider there.
  if ("letterSpacing" in g) g.letterSpacing = `${ls * px}px`;
  g.textAlign = a;
  g.textBaseline = "alphabetic";
  g.fillStyle = c;
  g.fillText(s, x, y);
  if ("letterSpacing" in g) g.letterSpacing = "0px";
}

export function paper(g: G, w: number, h: number, c: Fill = "#fdfcf8") {
  g.fillStyle = c;
  g.fillRect(0, 0, w, h);
}
export function rule(g: G, x: number, y: number, w: number, c = "rgba(20,24,26,.16)", h = 1) {
  g.fillStyle = c;
  g.fillRect(x, y, w, h);
}
/** Lines of writing too small to read. */
export function lines(g: G, x: number, y: number, w: number, n: number, gap: number, r: () => number, c = "#c9cac6") {
  for (let i = 0; i < n; i++) {
    g.fillStyle = c;
    g.beginPath();
    g.roundRect(x, y + i * gap, w * (i === n - 1 ? 0.45 : 0.86 + r() * 0.14), 3, 1.5);
    g.fill();
  }
}

let noise: HTMLCanvasElement | null = null;
/** The grain of printed paper, as a fill. */
export function grain(g: G) {
  if (!noise) {
    const [c, q] = sheetOf(160, 160);
    if (!q) return null;
    const d = q.createImageData(160, 160);
    const r = rng(9);
    for (let i = 0; i < d.data.length; i += 4) {
      d.data[i] = d.data[i + 1] = d.data[i + 2] = r() * 255;
      d.data[i + 3] = 26;
    }
    q.putImageData(d, 0, 0);
    noise = c;
  }
  return tiled(g, noise);
}

/** A canvas writes in whatever is loaded, so the page's two fonts come first. */
export const fontsLoaded = () => Promise.allSettled([`700 20px ${SANS}`, `400 12px ${MONO}`].map((f) => document.fonts?.load(f)));
