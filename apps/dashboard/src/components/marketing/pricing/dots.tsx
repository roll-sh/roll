import { useEffect, useRef } from "react";
import { clamp, fit, lerp, play, pointer, still } from "../building/ticker";

/** Dots across in the largest plan's picture, whose pitch all of them have: one dot is one sandbox on every plan. */
const ACROSS = 30;
const DOWN = 25;

/** `n` sandboxes awake at once, a dot each, from the bottom left up. They breathe, and the ones near the pointer light up. */
export function Dots({ n }: { n: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const cv = canvas.current!;
    const el = cv.parentElement!;
    const across = Math.min(ACROSS, Math.ceil(Math.sqrt(n * 1.2)));
    const near = new Float32Array(n);
    return play(el, (now, dt) => {
      const w = el.clientWidth;
      const h = el.clientHeight;
      const c = w && h ? fit(cv, w, h) : null;
      if (!c) return;
      const pitch = Math.min(w / ACROSS, h / DOWN);
      const calm = still();
      const r = el.getBoundingClientRect();
      const px = pointer.x === null ? -1e4 : pointer.x - r.left;
      const py = pointer.y === null ? -1e4 : pointer.y - r.top;
      c.clearRect(0, 0, w, h);
      c.fillStyle = getComputedStyle(cv).color;
      for (let i = 0; i < n; i++) {
        const x = ((i % across) + 0.5) * pitch;
        const y = h - (Math.floor(i / across) + 0.5) * pitch;
        const close = clamp(1 - Math.hypot(x - px, y - py) / 42, 0, 1);
        near[i] = calm ? 0 : lerp(near[i], close, 1 - Math.exp(-dt * 10));
        const breath = calm ? 0.5 : 0.5 + 0.5 * Math.sin(now / 1100 + i * 2.4);
        c.globalAlpha = clamp(0.42 + breath * 0.3 + near[i] * 0.5, 0, 1);
        c.beginPath();
        c.arc(x, y, pitch * (0.27 + near[i] * 0.16), 0, Math.PI * 2);
        c.fill();
      }
      c.globalAlpha = 1;
    });
  }, [n]);
  return <span aria-hidden className="ps-dots"><canvas ref={canvas} /></span>;
}
