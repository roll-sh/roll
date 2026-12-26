import { useDrawing, useReducedMotion } from "@roll/brand";
import { useEffect, useRef } from "react";
import { BAYER, ridge } from "./dither-scape";
import { inksOf, onSchemeChange } from "./in-view";

/** One dot of the pattern, in CSS pixels: twice the hills', so the pattern itself is what you see. */
const CELL = 4;
/** How far over the windows the water starts. */
const BEACH = 28;

/**
 * A shore at first light in roll's dots: headlands at both edges of the screen, the glow between
 * them and the water under it, thinning out to nothing at the top and the bottom. Brightness is
 * worked out per dot, and a dot is on when that's over its Bayer threshold (as in `DitherScape`).
 * Light moves on the water, the pointer brings dots out, and a push sends a ripple across.
 */
export function DitherShore({ pushes }: { pushes: number }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const ripple = useRef(-99);
  const last = useRef(pushes);
  const reduced = useReducedMotion();
  useEffect(() => {
    if (pushes > last.current) ripple.current = performance.now() / 1000;
    last.current = pushes;
  }, [pushes]);

  useDrawing((guard) => {
    const canvas = ref.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    let cols = 0;
    let rows = 0;
    let waterline = 0;
    let base = new Float32Array(0);
    let accent = inksOf(canvas).accent;
    let raf = 0;
    let running = false;
    let frame = 0;
    const pointer = { x: 0, y: 0, on: false, s: 0 };

    const draw = guard((ms: number) => {
      if (running) raf = requestAnimationFrame(draw);
      // The water is slow: 20 frames a second are enough.
      if (running && frame++ % 3) return;
      const t = reduced ? 0 : ms / 1000;
      const age = t - ripple.current;
      const water = waterline / CELL;
      pointer.s += (Number(pointer.on) - pointer.s) * 0.2;
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      const [r, g, b] = accent;
      for (const strong of [false, true]) {
        ctx.fillStyle = `rgba(${r},${g},${b},${strong ? 1 : 0.62})`;
        ctx.beginPath();
        for (let y = 0; y < rows; y++) {
          const depth = y - water;
          for (let x = 0; x < cols; x++) {
            let v = base[y * cols + x];
            if (v <= 0) continue;
            // What lights the dots fades out with them, so it never ends in an edge.
            const take = Math.min(1, v * 5);
            if (depth > 0) v *= 0.72 + 0.5 * Math.sin(depth * 1.15 + Math.sin(x * 0.05 + t * 0.5) * 1.6 - t * 0.9);
            if (pointer.s > 0.02) v += take * 0.35 * pointer.s * Math.exp(-((x - pointer.x) ** 2 + (y - pointer.y) ** 2) / 420);
            if (age < 3) v += take * 0.55 * Math.exp(-((Math.hypot(x - cols / 2, depth * 2) - age * (cols / 4)) ** 2) / 90) * (1 - age / 3);
            if (v <= BAYER[(y & 3) * 4 + (x & 3)] || v > 0.5 !== strong) continue;
            const cx = (x + 0.5) * CELL;
            const cy = (y + 0.5) * CELL;
            ctx.moveTo(cx + 1.45, cy);
            ctx.arc(cx, cy, 1.45, 0, Math.PI * 2);
          }
        }
        ctx.fill();
      }
    });

    const build = () => {
      const { width, height } = canvas.getBoundingClientRect();
      if (!width || !height) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      cols = Math.ceil(width / CELL);
      rows = Math.ceil(height / CELL);
      base = new Float32Array(cols * rows);
      const reach = Math.min(620, width * 0.42);
      // The band over the windows is as tall as the page gives it, and the land with it.
      waterline = -canvas.offsetTop - BEACH;
      const tall = waterline / 132;
      for (let x = 0; x < cols; x++) {
        const px = x * CELL;
        const edge = Math.min(px, width - px) / reach;
        const side = px < width / 2 ? 3 : 7;
        // Each headland falls to the water on its way in from the edge, a far one behind it.
        const near = (Math.max(0, 1 - edge * 1.5) ** 1.3 * 92 + 10) * tall * (0.55 + 0.75 * ridge(px / 130, side)) * Number(edge < 0.72);
        const far = (Math.max(0, 1 - edge * 0.62) * 46 + 8) * tall * (0.45 + 0.8 * ridge(px / 210, side + 11));
        const middle = Math.exp(-(((px - width / 2) / (width * 0.34)) ** 2));
        for (let y = 0; y < rows; y++) {
          const over = waterline - y * CELL;
          let v: number;
          if (over <= 0) {
            const deep = -over / (rows * CELL - waterline);
            v = (0.5 + 0.35 * middle) * (1 - deep) ** 2.2;
          } else if (over <= near) v = 0.1 + 0.42 * Math.exp(-(near - over) / 9);
          else if (over <= far) v = 0.2 + 0.3 * Math.exp(-(far - over) / 8);
          else v = (0.34 + 0.5 * middle) * Math.exp(-over / ((24 + 22 * middle) * tall)) * Math.min(1, (1 - over / waterline) * 3);
          base[y * cols + x] = v < 0.03 ? 0 : v;
        }
      }
      if (!running) draw(performance.now());
    };

    const start = () => {
      if (running || reduced) return;
      running = true;
      raf = requestAnimationFrame(draw);
    };
    const stop = () => {
      running = false;
      cancelAnimationFrame(raf);
    };
    const onMove = (e: PointerEvent) => {
      const box = canvas.getBoundingClientRect();
      pointer.x = (e.clientX - box.left) / CELL;
      pointer.y = (e.clientY - box.top) / CELL;
      pointer.on = pointer.x >= 0 && pointer.y >= 0 && pointer.x < cols && pointer.y < rows;
    };
    build();
    const ro = new ResizeObserver(build);
    ro.observe(canvas);
    const io = new IntersectionObserver(([e]) => (e.isIntersecting ? start() : stop()));
    io.observe(canvas);
    const offScheme = onSchemeChange(() => {
      accent = inksOf(canvas).accent;
      if (!running) draw(performance.now());
    });
    if (!reduced) window.addEventListener("pointermove", onMove, { passive: true });
    return () => {
      stop();
      ro.disconnect();
      io.disconnect();
      offScheme();
      window.removeEventListener("pointermove", onMove);
    };
  }, [reduced]);

  return <canvas ref={ref} aria-hidden className="preview-shore" />;
}
