import { drawing } from "@roll/brand";

/** The clock every moving part of the page shares: one animation frame, and only what's on screen gets it. */

type Frame = (now: number, dt: number) => void;
interface Item {
  el: Element;
  on: boolean;
  frame: Frame;
}

export const clamp = (v: number, a: number, b: number) => (v < a ? a : v > b ? b : v);
export const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
export const smooth = (v: number) => {
  const t = clamp(v, 0, 1);
  return t * t * (3 - 2 * t);
};

/** Reduced motion: nothing gets frames of its own, and whatever changes asks for one (`paint`). */
export const still = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Where the pointer is in the window, null when it's outside, and when it last moved. */
export const pointer: { x: number | null; y: number | null; moved: number } = { x: null, y: null, moved: 0 };

const items = new Set<Item>();
let raf = 0;
let last = 0;
let io: IntersectionObserver | null = null;

function tick(now: number) {
  raf = 0;
  const dt = clamp((now - last) / 1000, 0.001, 0.05);
  last = now;
  for (const it of items) if (it.on) it.frame(now, dt);
  if (!still()) kick();
}

export function kick() {
  if (!raf && !document.hidden && [...items].some((it) => it.on)) raf = requestAnimationFrame(tick);
}

/** Under reduced motion, one frame for what just changed. */
export const paint = () => {
  if (still()) kick();
};

const onMove = (e: PointerEvent) => Object.assign(pointer, { x: e.clientX, y: e.clientY, moved: performance.now() });
const onLeave = () => Object.assign(pointer, { x: null, y: null });
const onVisible = () => {
  last = performance.now();
  kick();
};

/** Calls `frame` on every animation frame while `el` is on screen. Answers what stops it. */
export function play(el: Element, frame: Frame): () => void {
  const it: Item = { el, on: false, frame: drawing()(frame) };
  if (!io) {
    io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) for (const i of items) if (i.el === e.target) i.on = e.isIntersecting;
        kick();
      },
      { rootMargin: "80px" },
    );
    window.addEventListener("pointermove", onMove, { passive: true });
    document.documentElement.addEventListener("pointerleave", onLeave);
    document.addEventListener("visibilitychange", onVisible);
  }
  items.add(it);
  // Observed again even if another item has the same element, so this one hears where it is.
  io.unobserve(el);
  io.observe(el);
  return () => {
    items.delete(it);
    if (![...items].some((i) => i.el === el)) io?.unobserve(el);
    if (items.size) return;
    io?.disconnect();
    io = null;
    cancelAnimationFrame(raf);
    raf = 0;
    window.removeEventListener("pointermove", onMove);
    document.documentElement.removeEventListener("pointerleave", onLeave);
    document.removeEventListener("visibilitychange", onVisible);
  };
}

/** Sizes a canvas to `w` by `h`, sharp on this screen. Null where the browser gives no canvas. */
export function fit(canvas: HTMLCanvasElement, w: number, h: number): CanvasRenderingContext2D | null {
  const c = canvas.getContext("2d");
  if (!c) return null;
  const d = Math.min(window.devicePixelRatio || 1, 2);
  const W = Math.round(w * d);
  const H = Math.round(h * d);
  if (canvas.width !== W || canvas.height !== H) {
    canvas.width = W;
    canvas.height = H;
  }
  c.setTransform(d, 0, 0, d, 0, 0);
  return c;
}
