import { colors, resolveColor, useDrawing, useReducedMotion } from "@roll/brand";
import { useRef } from "react";

const WIDTH = 1600;
const HEIGHT = 400;
const STEP = 20;
const COLS = WIDTH / STEP;
const ROWS = HEIGHT / STEP;
/** How far the pointer reaches, in CSS px. */
const REACH = 130;

/** How many dots up from the floor each column is lit: a day's share of the busiest one, spread over the width. */
function tops(values: number[]): number[] {
  const max = Math.max(1, ...values);
  return Array.from({ length: COLS }, (_, x) => {
    if (values.length === 0) return 2;
    const t = (x / (COLS - 1)) * (values.length - 1);
    const i = Math.floor(t);
    const v = values[i] + ((values[Math.min(values.length - 1, i + 1)] ?? 0) - values[i]) * (t - i);
    return Math.floor(2 + (v / max) * (ROWS - 7));
  });
}

const clamp = (v: number) => Math.min(1, Math.max(0, v));

/**
 * An owner's month as a horizon of dots, behind their name: a grid as wide as a wide screen, lit
 * from the floor up to each day's share of the busiest one (a quiet month is a flat horizon), the
 * newest day at the right edge and its highest dot in the accent. It's alive, calmly: the columns
 * rise once, left to right; a slow breath runs through them and a glint walks the ridge; the
 * newest day's dot pulses; and the dots near the pointer swell toward the accent. Offscreen it
 * waits, and with reduced motion it's the still, risen horizon. The caller fades it toward the words.
 */
export function HorizonField({ values, className }: { values: number[]; className?: string }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const reduced = useReducedMotion();
  const key = values.join(",");

  useDrawing((guard) => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    const top = tops(key ? key.split(",").map(Number) : []);
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = WIDTH * dpr;
    canvas.height = HEIGHT * dpr;

    let ink = [237, 237, 237];
    let acc = resolveColor(colors.accent);
    const paint = () => {
      const style = getComputedStyle(canvas);
      ink = resolveColor(style.color);
      acc = resolveColor(style.getPropertyValue("--accent").trim() || colors.accent);
    };
    paint();

    const pointer = { x: -9999, y: -9999, s: 0, on: false };
    let raf = 0;
    let visible = true;
    let born = 0;
    let last = 0;

    const draw = guard((ms: number) => {
      raf = 0;
      if (!born) born = ms;
      // Thirty frames a second is plenty for something this slow.
      if (!reduced && ms - last < 30) {
        raf = requestAnimationFrame(draw);
        return;
      }
      last = ms;
      const t = reduced ? 0 : (ms - born) / 1000;
      pointer.s += ((pointer.on ? 1 : 0) - pointer.s) * 0.1;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, WIDTH, HEIGHT);

      // The grid everything stands on, in one path.
      ctx.fillStyle = `rgba(${ink[0]},${ink[1]},${ink[2]},0.16)`;
      ctx.beginPath();
      for (let x = 0; x < COLS; x++) {
        for (let y = 0; y < ROWS; y++) {
          const cx = x * STEP + STEP / 2;
          const cy = y * STEP + STEP / 2;
          ctx.moveTo(cx + 1.2, cy);
          ctx.arc(cx, cy, 1.2, 0, Math.PI * 2);
        }
      }
      ctx.fill();

      const reach2 = REACH * REACH;
      for (let x = 0; x < COLS; x++) {
        // Each column rises to its day, the left ones first.
        const risen = reduced ? top[x] + 1 : (top[x] + 1) * (1 - (1 - clamp((t - (x / COLS) * 0.9) / 1.1)) ** 3);
        // One glint at a time, walking the ridge left to right.
        const glint = reduced ? 0 : Math.max(0, Math.cos(x / 14 - t * 0.5)) ** 14;
        for (let up = 0; up <= top[x]; up++) {
          const here = clamp(risen - up);
          if (here <= 0) break;
          const cx = x * STEP + STEP / 2;
          const cy = (ROWS - 1 - up) * STEP + STEP / 2;
          const share = up / Math.max(1, top[x]);
          const newest = x === COLS - 1 && up === top[x];
          let alpha = 0.28 + 0.62 * share ** 2;
          let radius = 2.6;
          let lit = 0;
          if (!reduced) {
            alpha *= 0.86 + 0.14 * Math.sin(x * 0.17 + up * 0.11 - t * 0.8);
            alpha += glint * share ** 3 * 0.45;
            radius += glint * share ** 3 * 0.5;
          }
          if (pointer.s > 0.01) {
            const dx = cx - pointer.x;
            const dy = cy - pointer.y;
            const d2 = dx * dx + dy * dy;
            if (d2 < reach2 * 4) {
              const f = Math.exp(-d2 / (reach2 * 0.5)) * pointer.s;
              alpha += f * 0.5;
              radius += f * 1.5;
              lit = f * 0.75;
            }
          }
          if (newest) {
            alpha = 1;
            lit = 1;
            radius = 3.2 + (reduced ? 0 : 0.45 * Math.sin(t * 2.6));
          }
          const c = lit > 0.01 ? [0, 1, 2].map((k) => Math.round(ink[k] + (acc[k] - ink[k]) * lit)) : ink;
          ctx.fillStyle = `rgba(${c[0]},${c[1]},${c[2]},${(clamp(alpha) * here).toFixed(3)})`;
          ctx.beginPath();
          ctx.arc(cx, cy, radius, 0, Math.PI * 2);
          ctx.fill();
        }
      }
      if (!reduced && visible) raf = requestAnimationFrame(draw);
    });
    const wake = guard(() => {
      paint();
      if (!raf && (visible || reduced)) raf = requestAnimationFrame(draw);
    });

    const onMove = (e: PointerEvent) => {
      const rect = canvas.getBoundingClientRect();
      pointer.x = ((e.clientX - rect.left) / rect.width) * WIDTH;
      pointer.y = ((e.clientY - rect.top) / rect.height) * HEIGHT;
      pointer.on = pointer.x >= 0 && pointer.y >= 0 && pointer.x <= WIDTH && pointer.y <= HEIGHT;
    };
    const onLeave = () => (pointer.on = false);

    // A theme switch changes the ink: the still horizon draws once in the new one.
    const theme = new MutationObserver(wake);
    theme.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme", "style"] });
    const scheme = window.matchMedia?.("(prefers-color-scheme: dark)");
    scheme?.addEventListener?.("change", wake);
    // Offscreen, it waits.
    const io =
      typeof IntersectionObserver === "undefined"
        ? null
        : new IntersectionObserver(([e]) => {
            visible = e.isIntersecting;
            if (visible) wake();
            else {
              cancelAnimationFrame(raf);
              raf = 0;
            }
          });
    io?.observe(canvas);
    raf = requestAnimationFrame(draw);
    if (!reduced) {
      window.addEventListener("pointermove", onMove, { passive: true });
      document.documentElement.addEventListener("pointerleave", onLeave);
    }
    return () => {
      cancelAnimationFrame(raf);
      theme.disconnect();
      scheme?.removeEventListener?.("change", wake);
      io?.disconnect();
      window.removeEventListener("pointermove", onMove);
      document.documentElement.removeEventListener("pointerleave", onLeave);
    };
  }, [key, reduced]);

  return <canvas ref={canvasRef} aria-hidden className={className} style={{ width: WIDTH, height: HEIGHT, pointerEvents: "none" }} />;
}
