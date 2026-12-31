import { MONO, sheetOf, txt, type Art, type G } from "./draw";
import type { Look } from "./stage";

/** A picture drawn once at the size it's shown at, with its shadow and a small map of where it's solid. */
export interface Sprite {
  c: HTMLCanvasElement;
  shadow: HTMLCanvasElement;
  w: number;
  h: number;
  /** Null where it couldn't be read: solid all over then. */
  mask: { on: Uint8Array; w: number; h: number } | null;
}

/** Room for the shadow around it, in the shadow's own small pixels. */
const ROOM = 26;

export function sprite(art: Art, scale: number, density: number, alt?: string): Sprite {
  const k = scale * density;
  const [c, g] = sheetOf(art.w * k, art.h * k);
  if (g) {
    g.scale(k, k);
    art.draw(g, art.w, art.h, alt);
  }
  return cut(c, art.w * scale, art.h * scale);
}

/** A picture that's already drawn, shown `w` by `h`. */
export function cut(c: HTMLCanvasElement, w: number, h: number): Sprite {
  // The shadow is the silhouette, blurred, at half size.
  const [shadow, s] = sheetOf(w * 0.5 + ROOM * 2, h * 0.5 + ROOM * 2);
  if (s) {
    s.shadowColor = "#000";
    s.shadowBlur = 9;
    s.shadowOffsetX = 5000;
    s.drawImage(c, ROOM - 5000, ROOM, w * 0.5, h * 0.5);
  }
  const mw = Math.max(1, Math.round(w / 5));
  const mh = Math.max(1, Math.round(h / 5));
  const m = document.createElement("canvas");
  m.width = mw;
  m.height = mh;
  const g = m.getContext("2d", { willReadFrequently: true });
  if (!g) return { c, shadow, w, h, mask: null };
  g.drawImage(c, 0, 0, mw, mh);
  const { data } = g.getImageData(0, 0, mw, mh);
  return { c, shadow, w, h, mask: { on: Uint8Array.from({ length: mw * mh }, (_, i) => (data[i * 4 + 3] > 40 ? 1 : 0)), w: mw, h: mh } };
}

export interface Placed {
  x: number;
  y: number;
  r: number;
}

/** Where (x, y) is on something turned, from its middle. */
export function onto(it: Placed, x: number, y: number): [number, number] {
  const c = Math.cos(-it.r);
  const s = Math.sin(-it.r);
  return [(x - it.x) * c - (y - it.y) * s, (x - it.x) * s + (y - it.y) * c];
}

/** Whether (x, y) is on the picture itself, not on what's cut away around it. */
export function covers(sp: Sprite, it: Placed, x: number, y: number) {
  const [a, b] = onto(it, x, y);
  if (Math.abs(a) > sp.w / 2 || Math.abs(b) > sp.h / 2) return false;
  if (!sp.mask) return true;
  const { on, w, h } = sp.mask;
  return on[Math.min(h - 1, Math.floor((b / sp.h + 0.5) * h)) * w + Math.min(w - 1, Math.floor((a / sp.w + 0.5) * w))] === 1;
}

/** `lift` is how far it's off the desk, 0 to about 1. */
export function drawShadow(g: G, sp: Sprite, x: number, y: number, r: number, scale: number, lift: number, alpha: number) {
  const k = scale * (1 + lift * 0.05) * 2;
  g.save();
  g.globalAlpha = alpha;
  g.translate(x + 2.5 + lift * 16, y + 4 + lift * 26);
  g.rotate(r);
  g.scale(k, k);
  g.drawImage(sp.shadow, -sp.shadow.width / 2, -sp.shadow.height / 2);
  g.restore();
}
export function drawSprite(g: G, sp: Sprite, x: number, y: number, r: number, scale: number) {
  g.save();
  g.translate(x, y);
  g.rotate(r);
  g.scale(scale, scale);
  g.drawImage(sp.c, -sp.w / 2, -sp.h / 2, sp.w, sp.h);
  g.restore();
}

/** The dashed line where a file was. */
export function dashed(g: G, w: number, h: number, color: string) {
  g.setLineDash([5, 5]);
  g.lineWidth = 1.5;
  g.strokeStyle = color;
  g.beginPath();
  g.roundRect(-w / 2, -h / 2, w, h, 3);
  g.stroke();
}

/** The cutting mat: the page's own ground, a printed grid, numbers along the edge. */
export function mat(w: number, h: number, density: number, scale: number, { bg, line2, subtle }: Look, base = bg) {
  const [c, g] = sheetOf(w * density, h * density);
  if (!g) return c;
  g.scale(density, density);
  g.fillStyle = base;
  g.fillRect(0, 0, w, h);
  const step = 56 * scale;
  g.strokeStyle = line2;
  g.lineWidth = 1;
  for (let i = 0; (i * step) / 5 < Math.max(w, h); i++) {
    const p = Math.round((i * step) / 5) + 0.5;
    g.globalAlpha = i % 5 ? 0.22 : 0.75;
    g.beginPath();
    if (p < w) {
      g.moveTo(p, 0);
      g.lineTo(p, h);
    }
    if (p < h) {
      g.moveTo(0, p);
      g.lineTo(w, p);
    }
    g.stroke();
  }
  g.globalAlpha = 1;
  for (let i = 1; i * step < w; i++) txt(g, String(i), i * step + 4, 13, 10, { f: MONO, c: subtle });
  for (let i = 1; i * step < h && i < 27; i++) txt(g, String.fromCharCode(64 + i), 5, i * step + 13, 10, { f: MONO, c: subtle });
  return c;
}
