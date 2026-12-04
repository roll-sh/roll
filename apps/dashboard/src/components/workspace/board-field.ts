/**
 * The project canvas's ground: one canvas 2D + `requestAnimationFrame` loop that draws the dot
 * field and the lines between joined cards, under the DOM cards and in their world. It is the
 * agents canvas's field (`agents/canvas-engine.ts`: the same dots, reach, ripple and sweep), without
 * that engine's layout: the board places its own cards.
 *
 * The dots swell, glow and lean away around the pointer on open canvas; a click, and a card
 * arriving, send a ripple; while something is being made they sweep. A line lights when its card is
 * hovered or selected, and carries a dot while its card is selected or busy. Nothing runs while
 * nothing moves: the resting field is one pattern fill. The brand engines' rules hold: colours
 * through `resolveColor` (`refreshColors` on a theme change), paused offscreen, a static but
 * state-correct frame under reduced motion.
 */

import { resolveColor } from "@roll/brand";

type RGB = [number, number, number];
type Point = { x: number; y: number };
export type FieldView = { x: number; y: number; k: number };

/** A card's box on the canvas (world px). */
export interface FieldBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface FieldEdge {
  from: string;
  to: string;
  /** Drawn in the accent (its card is hovered, selected or busy). */
  lit: boolean;
  /** A dot travels along it (its card is selected or busy). */
  flow: boolean;
  /** A line that isn't made yet (the empty canvas's sketch), or one only traffic draws (no declared link). */
  dashed: boolean;
  /** Its stroke's width (px at life size): how much traffic it carries. Default 1.25. */
  width?: number;
  /** Drawn in the danger colour: its calls were refused or broken off. */
  danger?: boolean;
}

/** A line's curve from one box to another (`k`, `vx`, `vy`: the view; world px without them). */
export function edgeCurve(from: FieldBox, to: FieldBox, k = 1, vx = 0, vy = 0): [Point, Point, Point, Point] {
  // One over the other (a card made under the one it's for): the line runs between their
  // facing edges, top to bottom. Side by side, between their facing sides.
  const stacked = Math.abs(from.x - to.x) < Math.min(from.w, to.w);
  const fwd = stacked ? from.y <= to.y : from.x <= to.x;
  const p0 = stacked
    ? { x: (from.x + from.w / 2) * k + vx, y: (fwd ? from.y + from.h : from.y) * k + vy }
    : { x: (fwd ? from.x + from.w : from.x) * k + vx, y: (from.y + from.h / 2) * k + vy };
  const p3 = stacked
    ? { x: (to.x + to.w / 2) * k + vx, y: (fwd ? to.y : to.y + to.h) * k + vy }
    : { x: (fwd ? to.x : to.x + to.w) * k + vx, y: (to.y + to.h / 2) * k + vy };
  const bend = (stacked ? Math.max(16 * k, Math.abs(p3.y - p0.y) / 2) : Math.max(40 * k, Math.abs(p3.x - p0.x) / 2)) * (fwd ? 1 : -1);
  const p1 = stacked ? { x: p0.x, y: p0.y + bend } : { x: p0.x + bend, y: p0.y };
  const p2 = stacked ? { x: p3.x, y: p3.y - bend } : { x: p3.x - bend, y: p3.y };
  return [p0, p1, p2, p3];
}

/** The point at `u` (0–1) along a curve. */
export function curveAt([p0, p1, p2, p3]: [Point, Point, Point, Point], u: number): Point {
  const w = 1 - u;
  return {
    x: w * w * w * p0.x + 3 * w * w * u * p1.x + 3 * w * u * u * p2.x + u * u * u * p3.x,
    y: w * w * w * p0.y + 3 * w * w * u * p1.y + 3 * w * u * u * p2.y + u * u * u * p3.y,
  };
}

export interface FieldScene {
  boxes: Map<string, FieldBox>;
  edges: FieldEdge[];
  /** Something on the canvas is being made or started: the field sweeps. */
  busy: boolean;
}

const DOT_SPACING = 28;
const DOT_R = 1;
/** How far from the pointer (px) dots swell and move. */
const POINTER_REACH = 280;
const SWEEP_WAVE = 220;
const SWEEP_SPEED = 1.6;
/** A loop of the accent dot along a line. */
const PULSE_S = 1.6;
const RIPPLE_S = 2.2;

const rgba = (c: RGB, a: number) => `rgba(${c[0]},${c[1]},${c[2]},${a})`;
const mixRgb = (a: RGB, b: RGB, t: number): RGB => [0, 1, 2].map((i) => Math.round(a[i]! + (b[i]! - a[i]!) * t)) as RGB;
const easeInOut = (u: number) => (u < 0.5 ? 2 * u * u : 1 - (-2 * u + 2) ** 2 / 2);
const cssVar = (el: Element, name: string, fallback: string) => getComputedStyle(el).getPropertyValue(name).trim() || fallback;

/** What the dots don't answer under: a card (a sketched one lets them through) and anything that takes clicks. */
const COVERED = "[data-card]:not([data-ghost]), button, a, input";

export class BoardField {
  private ctx: CanvasRenderingContext2D | null;
  private w = 0;
  private h = 0;
  private dpr = 1;
  private raf = 0;
  private visible = true;
  private destroyed = false;
  private reduced = false;

  private view: FieldView = { x: 0, y: 0, k: 1 };
  private scene: FieldScene = { boxes: new Map(), edges: [], busy: false };
  /** Cards being dragged: where they are now, so their lines follow. */
  private held = new Map<string, Point>();

  private ink: RGB = [126, 130, 139];
  private line: RGB = [46, 48, 53];
  private accent: RGB = [76, 141, 255];
  private danger: RGB = [255, 59, 48];
  private ground: RGB = [13, 14, 16];
  private dotAlpha = 0.24;

  /** Where the pointer is, and (`gx`, `gy`) where the dots' answer to it is: it trails the pointer a little. */
  private pointer = { x: -9999, y: -9999, gx: -9999, gy: -9999, s: 0, active: false };
  /** In the world, so a ripple stays where it began while the canvas moves. */
  private ripples: { x: number; y: number; t0: number }[] = [];
  private busyMix = 0;
  private press: Point | null = null;

  private ro: ResizeObserver;
  private io: IntersectionObserver;
  private tile: { key: string; pattern: CanvasPattern; size: number } | null = null;
  private tileCanvas: HTMLCanvasElement | null = null;

  /**
   * `canvas` is drawn on; `host` is the board, whose pointer the dots follow. `origin` is how far
   * right of the canvas's left edge the world's zero is at view 0 (the canvas runs wider than the
   * board on that side).
   */
  constructor(
    private canvas: HTMLCanvasElement,
    private host: HTMLElement,
    private origin = 0,
  ) {
    this.ctx = canvas.getContext("2d");
    this.refreshColors();
    this.ro = new ResizeObserver(() => this.resize());
    this.ro.observe(canvas);
    this.io = new IntersectionObserver(([e]) => {
      this.visible = !!e?.isIntersecting;
      if (this.visible) this.kick();
    });
    this.io.observe(canvas);
    host.addEventListener("pointermove", this.onMove, { passive: true });
    host.addEventListener("pointerdown", this.onDown, { passive: true });
    host.addEventListener("pointerup", this.onUp, { passive: true });
    host.addEventListener("pointerleave", this.onLeave);
    this.resize();
  }

  destroy() {
    this.destroyed = true;
    cancelAnimationFrame(this.raf);
    this.ro.disconnect();
    this.io.disconnect();
    this.host.removeEventListener("pointermove", this.onMove);
    this.host.removeEventListener("pointerdown", this.onDown);
    this.host.removeEventListener("pointerup", this.onUp);
    this.host.removeEventListener("pointerleave", this.onLeave);
  }

  setView(v: FieldView) {
    this.view = v;
    this.kick();
  }

  setScene(scene: FieldScene) {
    this.scene = scene;
    this.kick();
  }

  setReducedMotion(reduced: boolean) {
    this.reduced = reduced;
    if (reduced) this.ripples = [];
    this.kick();
  }

  /** A card under the pointer mid-drag (`null` once it's let go): its lines follow it. */
  hold(key: string, at: Point | null) {
    if (at) this.held.set(key, at);
    else this.held.delete(key);
    this.kick();
  }

  /** A ripple from a point of the world (a card that just arrived). */
  ripple(at: Point) {
    if (this.reduced) return;
    this.ripples.push({ ...at, t0: performance.now() / 1000 });
    this.kick();
  }

  /** Re-read the theme's colours (call after a light/dark switch). */
  refreshColors() {
    // Opaque tokens (resolveColor drops alpha): --dot, --edge, --canvas; docs/code/agents-design.md.
    const c = this.canvas;
    this.ink = resolveColor(cssVar(c, "--dot", "#7e828b"));
    this.line = resolveColor(cssVar(c, "--edge", "#2e3035"));
    this.accent = resolveColor(cssVar(c, "--accent", "#4c8dff"));
    this.danger = resolveColor(cssVar(c, "--danger", "#ff3b30"));
    this.ground = resolveColor(cssVar(c, "--canvas", "#0d0e10"));
    const lum = (0.2126 * this.ground[0] + 0.7152 * this.ground[1] + 0.0722 * this.ground[2]) / 255;
    this.dotAlpha = lum > 0.5 ? 0.3 : 0.28;
    this.tile = null;
    this.kick();
  }

  // ── pointer ──

  private local(e: PointerEvent): Point {
    const r = this.canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  private open(e: PointerEvent) {
    return !(e.target as Element | null)?.closest?.(COVERED);
  }

  private onMove = (e: PointerEvent) => {
    if (e.pointerType === "touch") return;
    const p = this.local(e);
    this.pointer.x = p.x;
    this.pointer.y = p.y;
    // On open canvas, and around a card while it's dragged across it.
    this.pointer.active = this.held.size > 0 || this.open(e);
    this.kick();
  };

  private onLeave = () => {
    this.pointer.active = false;
    this.kick();
  };

  private onDown = (e: PointerEvent) => {
    this.press = e.button === 0 && this.open(e) && !(e.target as Element).closest("[data-card]") ? this.local(e) : null;
  };

  // A click on open canvas (not the end of a pan) ripples from there.
  private onUp = (e: PointerEvent) => {
    const from = this.press;
    this.press = null;
    if (!from) return;
    const p = this.local(e);
    if (Math.hypot(p.x - from.x, p.y - from.y) >= 4) return;
    const { x, y, k } = this.view;
    this.ripple({ x: (p.x - this.origin - x) / k, y: (p.y - y) / k });
  };

  // ── loop ──

  private resize() {
    const r = this.canvas.getBoundingClientRect();
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    // The box as laid out (a transform on a parent, sliding the canvas, doesn't resize it).
    this.w = this.canvas.offsetWidth || r.width;
    this.h = this.canvas.offsetHeight || r.height;
    this.canvas.width = Math.round(this.w * this.dpr);
    this.canvas.height = Math.round(this.h * this.dpr);
    this.tile = null;
    this.kick();
  }

  private kick() {
    if (this.raf || this.destroyed || !this.visible) return;
    this.raf = requestAnimationFrame(this.frame);
  }

  private frame = (ms: number) => {
    this.raf = 0;
    const t = ms / 1000;
    const reduced = this.reduced;
    const ptr = this.pointer;
    // Coming back, the answer starts where the pointer is; after that it follows a beat behind.
    if (ptr.s < 0.02) (ptr.gx = ptr.x), (ptr.gy = ptr.y);
    ptr.gx += (ptr.x - ptr.gx) * 0.22;
    ptr.gy += (ptr.y - ptr.gy) * 0.22;
    const settling = Math.hypot(ptr.x - ptr.gx, ptr.y - ptr.gy) > 0.5;
    ptr.s += ((ptr.active && !reduced ? 1 : 0) - ptr.s) * 0.1;
    if (ptr.s < 0.005 && !ptr.active) ptr.s = 0;
    this.busyMix += ((this.scene.busy ? 1 : 0) - this.busyMix) * (reduced ? 1 : 0.04);
    if (this.busyMix < 0.005 && !this.scene.busy) this.busyMix = 0;
    this.ripples = this.ripples.filter((r) => t - r.t0 < RIPPLE_S);

    this.draw(reduced ? 0 : t, reduced);

    const flowing = this.scene.edges.some((e) => e.flow);
    // A pointer at rest on open canvas leaves a still frame: nothing to draw again until it moves.
    const answering = ptr.s > 0 && (settling || Math.abs((ptr.active ? 1 : 0) - ptr.s) > 0.01);
    const live = !reduced && (answering || this.ripples.length > 0 || this.busyMix > 0 || flowing);
    if (live) this.kick();
  };

  /** The resting field (`s` apart from `x0`, `y0`) as one pattern fill, leaving out the pointer's reach. */
  private fillDots(ctx: CanvasRenderingContext2D, s: number, x0: number, y0: number, pointer: Point | null): boolean {
    if (typeof DOMMatrix === "undefined") return false;
    const size = Math.max(2, Math.round(s * this.dpr));
    const color = rgba(this.ink, this.dotAlpha);
    const key = `${size}|${s.toFixed(2)}|${color}`;
    if (this.tile?.key !== key) {
      const c = (this.tileCanvas ??= document.createElement("canvas"));
      c.width = c.height = size;
      const t = c.getContext("2d");
      if (!t) return false;
      t.clearRect(0, 0, size, size);
      t.fillStyle = color;
      t.beginPath();
      t.arc(size / 2, size / 2, (DOT_R * size) / s, 0, Math.PI * 2);
      t.fill();
      const pattern = ctx.createPattern(c, "repeat");
      if (!pattern) return false;
      this.tile = { key, pattern, size };
    }
    const { pattern, size: made } = this.tile;
    pattern.setTransform(new DOMMatrix().translateSelf(x0 - s / 2, y0 - s / 2).scaleSelf(s / made));
    ctx.save();
    if (pointer) {
      const clip = new Path2D();
      clip.rect(0, 0, this.w, this.h);
      clip.arc(pointer.x, pointer.y, POINTER_REACH, 0, Math.PI * 2);
      ctx.clip(clip, "evenodd");
    }
    ctx.fillStyle = pattern;
    ctx.fillRect(0, 0, this.w, this.h);
    ctx.restore();
    return true;
  }

  private draw(t: number, reduced: boolean) {
    const ctx = this.ctx;
    if (!ctx || !this.w || !this.h) return;
    const k = Number.isFinite(this.view.k) && this.view.k > 0.01 ? this.view.k : 0.01;
    const vx = this.view.x + this.origin;
    const vy = this.view.y;
    ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    ctx.clearRect(0, 0, this.w, this.h);

    // The dot field in the world, coarser as the canvas zooms out.
    let step = DOT_SPACING;
    while (step * k < 14) step *= 2;
    const s = step * k;
    const x0 = (((vx % s) + s) % s) - s;
    const y0 = (((vy % s) + s) % s) - s;
    const xEnd = this.w + s;
    const yEnd = this.h + s;
    const pointer = this.pointer.s > 0.01 ? { x: this.pointer.gx, y: this.pointer.gy, s: this.pointer.s } : null;
    const mix = reduced ? 0 : this.busyMix;
    const ripples = this.ripples.map((r) => ({ x: r.x * k + vx, y: r.y * k + vy, age: t - r.t0 }));
    // At rest, and under the pointer alone, the plain dots are one pattern fill and only the
    // pointer's reach is drawn dot by dot. A ripple or the sweep can lift any of them.
    const everywhere = ripples.length > 0 || mix > 0.01;
    const patterned = !everywhere && this.fillDots(ctx, s, x0, y0, pointer);
    const r2 = (POINTER_REACH / 2) ** 2;
    const plain = new Path2D();
    // Lifted dots by how much (size and light, in twentieths): one fill per step, not per dot.
    const lifted = new Map<number, Path2D>();
    const dot = (x: number, y: number) => {
      let boost = 0;
      let lit = 0;
      let px = x;
      let py = y;
      if (pointer) {
        const dx = x - pointer.x;
        const dy = y - pointer.y;
        const d2 = dx * dx + dy * dy;
        if (d2 < r2 * 4) {
          const f = Math.exp(-d2 / (r2 * 0.5)) * pointer.s;
          boost += f;
          lit = Math.max(lit, f * 0.7);
          const d = Math.sqrt(d2) + 1;
          px += (dx / d) * f * 7;
          py += (dy / d) * f * 7;
        }
      }
      for (const r of ripples) {
        const d = Math.hypot(x - r.x, y - r.y);
        const wave = Math.exp(-((d - r.age * 520) ** 2) / 1800) * Math.exp(-r.age * 1.4);
        boost += wave;
        lit = Math.max(lit, wave * 0.7);
      }
      if (mix > 0.01) {
        const wave = Math.max(0, Math.cos((x + y * 0.6) / SWEEP_WAVE - t * SWEEP_SPEED)) ** 12 * mix;
        boost += wave * 0.4;
        lit = Math.max(lit, wave * 0.3);
      }
      if (boost < 0.002 && lit <= 0.01) {
        plain.moveTo(px + DOT_R, py);
        plain.arc(px, py, DOT_R, 0, Math.PI * 2);
        return;
      }
      const qb = Math.min(63, Math.round(boost * 20));
      const ql = Math.round(Math.min(1, lit) * 20);
      const key = qb * 32 + ql;
      let path = lifted.get(key);
      if (!path) lifted.set(key, (path = new Path2D()));
      const r = DOT_R + (qb / 20) * 1.5;
      path.moveTo(px + r, py);
      path.arc(px, py, r, 0, Math.PI * 2);
    };
    if (!patterned || pointer) {
      const reach = POINTER_REACH;
      for (let j = 0, y = y0; y <= yEnd; j++, y = y0 + j * s) {
        let a = x0;
        let b = xEnd;
        if (patterned && pointer) {
          const dy = y - pointer.y;
          if (dy * dy >= reach * reach) continue;
          const dx = Math.sqrt(reach * reach - dy * dy);
          a = pointer.x - dx;
          b = pointer.x + dx;
        }
        const last = Math.floor((Math.min(b, xEnd) - x0) / s);
        for (let i = Math.max(0, Math.ceil((a - x0) / s)); i <= last; i++) dot(x0 + i * s, y);
      }
    }
    ctx.fillStyle = rgba(this.ink, this.dotAlpha);
    ctx.fill(plain);
    for (const [key, path] of lifted) {
      const qb = key >> 5;
      const ql = (key & 31) / 20;
      ctx.fillStyle = rgba(ql > 0.01 ? mixRgb(this.ink, this.accent, ql) : this.ink, Math.min(0.9, this.dotAlpha + (qb / 20) * 0.5));
      ctx.fill(path);
    }

    this.drawEdges(ctx, t, reduced, k, vx, vy);
  }

  /** The lines between joined cards: a soft curve between the edges that face each other, a ring where it meets each. */
  private drawEdges(ctx: CanvasRenderingContext2D, t: number, reduced: boolean, k: number, vx: number, vy: number) {
    if (!this.scene.edges.length) return;
    const box = (key: string): FieldBox | undefined => {
      const b = this.scene.boxes.get(key);
      const at = this.held.get(key);
      return b && at ? { ...b, ...at } : b;
    };
    ctx.lineCap = "round";
    ctx.lineWidth = 1.25;
    const ports = k >= 0.6;
    const pr = 2.75 * Math.min(1, k);
    const phase = (t / PULSE_S) % 1;
    // The plain lines first, so a lit one is never under another.
    for (const lit of [false, true]) {
      for (const e of this.scene.edges) {
        if (e.lit !== lit) continue;
        const from = box(e.from);
        const to = box(e.to);
        if (!from || !to) continue;
        const curve = edgeCurve(from, to, k, vx, vy);
        const [p0, p1, p2, p3] = curve;
        if (Math.max(p0.x, p3.x) < -8 || Math.min(p0.x, p3.x) > this.w + 8 || Math.max(p0.y, p3.y) < -8 || Math.min(p0.y, p3.y) > this.h + 8) continue;
        ctx.strokeStyle = e.danger ? rgba(this.danger, lit ? 0.9 : 0.7) : lit ? rgba(this.accent, 0.6) : rgba(this.line, 1);
        ctx.lineWidth = (e.width ?? 1.25) * Math.min(1, Math.max(0.6, k));
        ctx.setLineDash(e.dashed ? [3, 4] : []);
        ctx.beginPath();
        ctx.moveTo(p0.x, p0.y);
        ctx.bezierCurveTo(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.lineWidth = 1.25;
        if (ports)
          for (const q of [p0, p3]) {
            ctx.beginPath();
            ctx.arc(q.x, q.y, pr, 0, Math.PI * 2);
            ctx.fillStyle = rgba(this.ground, 1);
            ctx.fill();
            ctx.stroke();
          }
        if (!e.flow || reduced) continue;
        // A dot travelling down the line with a short tail.
        for (let i = 0; i < 4; i++) {
          const u = phase - i * 0.035;
          if (u < 0) continue;
          const q = curveAt(curve, easeInOut(u));
          const [qx, qy] = [q.x, q.y];
          ctx.fillStyle = rgba(this.accent, (1 - i / 4) * 0.9);
          ctx.beginPath();
          ctx.arc(qx, qy, Math.max(1.2, 2.4 * Math.min(1, k)) * (1 - i * 0.18), 0, Math.PI * 2);
          ctx.fill();
        }
      }
    }
  }
}
