import { useCallback, useLayoutEffect, useRef } from "react";
import type { BoardField } from "../board-field";
import { bounds, SMALL, type Point, type Positions, type Sizes } from "./geometry";
import { keepView, viewOf, type View } from "./place";

/** Find, Tidy and the zoom stand over the canvas's last strip: what's to be seen stays above them. */
const strip = 52;
const clamp = (n: number) => Math.min(1.9, Math.max(0.32, n));
/** Nothing on a card is drawn below 10 px. Under this not all of it fits, and the card says less (canvas.css). */
const DENSE = 0.7;
/** The space round everything, when all of it is in view. */
const MARGIN = 28;

/** Puts the world where `v` looks at it, and says how near that is: a card far away says less (canvas.css). */
export function drawView(world: HTMLElement, v: View) {
  world.style.transform = `translate(${Math.round(v.x)}px,${Math.round(v.y)}px) scale(${v.k})`;
  if (v.k >= DENSE) delete world.dataset.far;
  else world.dataset.far = v.k < SMALL ? "small" : "dense";
  // In steps: every card is drawn again when it changes.
  const step = String(Math.max(0.32, Math.floor(v.k * 20 + 0.001) / 20));
  if (world.style.getPropertyValue("--k") !== step) world.style.setProperty("--k", step);
}

/** What the canvas shows of its world. `cover`: what's open on its right takes of it. */
export function useCamera(project: string, sizes: Sizes, positions: Positions, reduce: boolean, phone: boolean, cover: number) {
  const stage = useRef<HTMLDivElement>(null);
  const world = useRef<HTMLDivElement>(null);
  const scale = useRef<HTMLSpanElement>(null);
  const view = useRef<View>({ x: 0, y: 0, k: 1 });
  /** Where it's going: the view itself while nothing moves. */
  const goal = useRef<View>(view.current);
  /** Told as it sets off, for what has to stand right where it arrives. */
  const aimed = useRef<() => void>(undefined);
  const animation = useRef(0);
  /** The view is the person's from their first pan or zoom, until they ask for everything again. */
  const touched = useRef(false);
  const now = useRef({ sizes, positions, cover });
  now.current = { sizes, positions, cover };
  const field = useRef<BoardField>(null);
  const half = useRef({ x: 0, y: 0 });
  const dots = useCallback(() => {
    const { x, y, k } = view.current;
    field.current?.setView({ x: x + half.current.x, y: y + half.current.y, k });
  }, []);
  const stop = useCallback(() => {
    cancelAnimationFrame(animation.current);
    goal.current = view.current;
  }, []);
  const saving = useRef<ReturnType<typeof setTimeout>>(undefined);
  const draw = useCallback((v: View) => {
    if (world.current) drawView(world.current, v);
  }, []);
  /** Measures with the canvas where it's going, before anybody sees it there. */
  const there = useCallback(
    (measure: () => void) => {
      const now = view.current;
      if (goal.current === now) return measure();
      draw(goal.current);
      measure();
      draw(now);
    },
    [draw],
  );
  const put = useCallback(
    (v: View, to = v) => {
      view.current = v;
      goal.current = to;
      clearTimeout(saving.current);
      saving.current = setTimeout(() => keepView(project, touched.current ? view.current : null), 300);
      draw(v);
      if (scale.current) scale.current.textContent = Math.round(v.k * 100) + "%";
      dots();
    },
    [dots, draw, project],
  );
  const move = useCallback(
    (to: View, duration = 220) => {
      stop();
      if (reduce || !duration) return put(to);
      goal.current = to;
      aimed.current?.();
      const from = view.current,
        start = performance.now();
      const step = (time: number) => {
        const t = Math.max(0, Math.min(1, (time - start) / duration));
        const d = 1 - (1 - t) ** 3;
        put({ x: from.x + (to.x - from.x) * d, y: from.y + (to.y - from.y) * d, k: from.k + (to.k - from.k) * d }, to);
        if (t < 1) animation.current = requestAnimationFrame(step);
      };
      animation.current = requestAnimationFrame(step);
    },
    [put, stop, reduce],
  );
  /** What the cards may take of the stage, in px. */
  const room = useCallback(() => {
    const el = stage.current!;
    return { width: Math.max(1, el.clientWidth - now.current.cover - MARGIN), height: Math.max(1, el.clientHeight - strip - MARGIN) };
  }, []);
  /** Every card in view, centred. When that takes less than `least`, as many as are in view at that, from the first ones on: the rest is a drag away. */
  const fit = useCallback(
    (duration = 220, points = now.current.positions, least = 0) => {
      if (!stage.current || phone) return;
      const b = bounds(points, now.current.sizes);
      const { width, height } = room();
      const all = Math.min(width + MARGIN < 1360 ? 1 : 1.16, width / b.width, height / b.height);
      const k = clamp(Math.max(least, all));
      // Something new would show everything again otherwise.
      touched.current = all < least;
      const on = (middle: number, length: number, space: number) => (length * k <= space + 1 ? -middle * k : (length / 2 - middle) * k - space / 2);
      move({ x: on(b.x, b.width, width) - now.current.cover / 2, y: on(b.y, b.height, height), k }, duration);
    },
    [move, phone, room],
  );
  const relative = useCallback((p: Point) => {
    const r = stage.current!.getBoundingClientRect();
    return { x: p.x - r.left - r.width / 2, y: p.y - r.top - (r.height - strip) / 2 };
  }, []);
  /** A point of the screen, on the canvas. */
  const local = useCallback(
    (p: Point) => {
      const { x, y, k } = view.current;
      const r = relative(p);
      return { x: (r.x - x) / k, y: (r.y - y) / k };
    },
    [relative],
  );
  /** The middle of what's in view, on the canvas. */
  const middle = useCallback(() => {
    const { x, y, k } = view.current;
    return { x: (-now.current.cover / 2 - x) / k, y: -y / k };
  }, []);
  const zoom = useCallback(
    (factor: number, p = { x: 0, y: 0 }, duration = 200) => {
      const old = view.current;
      touched.current = true;
      const k = clamp(old.k * factor);
      move({ x: p.x - ((p.x - old.x) * k) / old.k, y: p.y - ((p.y - old.y) * k) / old.k, k }, duration);
    },
    [move],
  );
  /** Moves only as far as shows a card, and `under` it. */
  const reveal = useCallback(
    (id: string, points = now.current.positions, under = 0) => {
      const p = points[id];
      if (phone || !stage.current || !p) return;
      const { x, y, k } = view.current;
      const { w, h } = now.current.sizes(id);
      const { cover } = now.current;
      const adjust = (v: number, length: number, span: number) => {
        const range = Math.max(0, (length - span * k) / 2 - 36);
        return Math.max(-range, Math.min(range, v)) - v;
      };
      move({
        x: x + adjust(x + p.x * k + cover / 2, stage.current.clientWidth - cover, w),
        y: y + adjust(y + (p.y + under / 2) * k, stage.current.clientHeight - strip, h + under),
        k,
      });
    },
    [phone, move],
  );

  useLayoutEffect(() => {
    const el = stage.current;
    if (!el) return;
    // A list, at its own size.
    if (phone) {
      delete world.current!.dataset.far;
      return void world.current!.style.removeProperty("--k");
    }
    const left = viewOf(project);
    if (left) {
      touched.current = true;
      put(left);
    }
    const refit = () => {
      half.current = { x: el.clientWidth / 2, y: (el.clientHeight - strip) / 2 };
      if (!touched.current) fit(0);
      dots();
    };
    refit();
    const observer = new ResizeObserver(refit);
    observer.observe(el);
    // Scrolling pans; a pinch, ⌘ and scroll or a mouse's wheel zooms about the pointer.
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      const pinch = e.ctrlKey || e.metaKey;
      // A mouse's wheel with Shift held goes sideways, where the browser doesn't do that itself.
      const sideways = e.shiftKey && !e.deltaX;
      const mouseWheel = !sideways && e.deltaX === 0 && (e.deltaMode !== 0 || Math.abs(e.deltaY) >= 80);
      if (pinch || mouseWheel) zoom(Math.exp(-e.deltaY * (pinch ? 0.009 : 0.0018)), relative({ x: e.clientX, y: e.clientY }), 0);
      else {
        const { x, y, k } = view.current;
        touched.current = true;
        move(sideways ? { x: x - e.deltaY, y, k } : { x: x - e.deltaX, y: y - e.deltaY, k }, 0);
      }
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => {
      stop();
      observer.disconnect();
      el.removeEventListener("wheel", wheel);
    };
  }, [fit, move, zoom, stop, relative, phone, dots, put, project]);
  return { touched, field, dots, stage, world, scale, view, aimed, there, zoom, move, fit, room, stop, local, middle, reveal };
}
