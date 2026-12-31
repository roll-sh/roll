import { useEffect, useRef, type KeyboardEvent } from "react";
import { Head } from "../../building/head";
import { clamp, fit, paint, play, pointer, still } from "../../building/ticker";
import { inksOf, onSchemeChange, rgba, type Rgb } from "../../in-view";
import { ACROSS, HIGH, SEATS, seatAt, type Sitter } from "./seats";

const back = (v: number) => 1 + 2.4 * (v - 1) ** 3 + 1.4 * (v - 1) ** 2;

/** A cinema's hall seen from its screen. With `take`, its free seats are there to sit somebody in. */
export function Hall({ hall, take, label }: { hall: readonly Sitter[]; take?: (i: number) => void; label: string }) {
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const seats = useRef<HTMLDivElement>(null);
  const now = useRef(hall);
  now.current = hall;

  useEffect(() => {
    const el = box.current!;
    const heads: (Head | null)[] = Array(SEATS).fill(null);
    const came: number[] = Array(SEATS).fill(0);
    const was: Sitter[] = [...now.current];
    let ink: Rgb = [128, 128, 128];
    const inks = () => {
      ink = inksOf(el).ink;
    };
    inks();
    const off = onSchemeChange(() => {
      inks();
      paint();
    });
    const themed = new MutationObserver(() => {
      inks();
      paint();
    });
    themed.observe(document.documentElement, { attributes: true });
    const stop = play(el, (t, dt) => {
      const w = el.offsetWidth;
      const c = w && canvas.current ? fit(canvas.current, w, w * HIGH) : null;
      if (!c) return;
      c.clearRect(0, 0, w, w * HIGH);
      const r = pointer.x === null ? null : el.getBoundingClientRect();
      const ground = getComputedStyle(el).backgroundColor;
      for (let i = 0; i < SEATS; i++) {
        const who = now.current[i];
        if (who !== was[i]) {
          was[i] = who;
          came[i] = t;
        }
        const s = seatAt(i);
        const x = s.x * w;
        const y = s.y * w;
        const z = s.size * w;
        // The chair first, over whoever sits behind it.
        c.beginPath();
        c.roundRect(x - z * 0.43, y - z * 0.42, z * 0.86, z * 1.25, [z * 0.24, z * 0.24, z * 0.08, z * 0.08]);
        c.fillStyle = ground;
        c.fill();
        c.fillStyle = rgba(ink, who ? 0.07 : 0.1);
        c.fill();
        c.strokeStyle = rgba(ink, 0.16);
        c.lineWidth = 1;
        c.stroke();
        if (!who) {
          heads[i] = null;
          continue;
        }
        const k = came[i] && !still() ? back(clamp((t - came[i]) / 380, 0, 1)) : 1;
        if (who === "person") {
          c.fillStyle = rgba(ink, 0.62);
          c.beginPath();
          c.arc(x, y - z * 0.1 * k, z * 0.17 * k, 0, 7);
          c.fill();
          c.beginPath();
          c.roundRect(x - z * 0.29 * k, y + z * 0.12, z * 0.58 * k, z * 0.5, [z * 0.26 * k, z * 0.26 * k, 0, 0]);
          c.fill();
          continue;
        }
        let h = heads[i];
        if (!h) {
          h = heads[i] = new Head(who.seed, who.color, "idle");
          h.look = true;
        }
        if (r) h.sense(pointer.x! - r.left - x, pointer.y! - r.top - y, z);
        else h.sense(null);
        h.step(t, dt);
        h.draw(c, x, y + z * 0.08 + (1 - k) * z * 0.4, z * 0.92 * Math.max(0.01, k));
      }
    });
    return () => {
      stop();
      off();
      themed.disconnect();
    };
  }, []);
  useEffect(paint, [hall]);

  const move = (e: KeyboardEvent) => {
    const i = [...seats.current!.children].indexOf(document.activeElement!);
    const to = { ArrowLeft: i - 1, ArrowRight: i + 1, ArrowUp: i - ACROSS, ArrowDown: i + ACROSS }[e.key];
    if (to === undefined || i < 0) return;
    e.preventDefault();
    (seats.current!.children[to] as HTMLElement | undefined)?.focus();
  };

  return (
    <div ref={box} className="pl-pv-hall" role={take ? undefined : "img"} aria-label={take ? undefined : label} style={{ aspectRatio: `1 / ${HIGH}` }}>
      <canvas ref={canvas} aria-hidden />
      {take && (
        <div ref={seats} role="group" aria-label={label} onKeyDown={move}>
          {hall.map((who, i) => {
            const s = seatAt(i);
            return (
              <button
                key={i}
                type="button"
                tabIndex={i ? -1 : 0}
                aria-label={`Row ${Math.floor(i / ACROSS) + 1}, seat ${(i % ACROSS) + 1}`}
                aria-pressed={who !== null}
                onClick={() => take(i)}
                onPointerDown={(e) => e.pointerType === "mouse" && !e.button && take(i)}
                onPointerEnter={(e) => e.pointerType === "mouse" && e.buttons === 1 && take(i)}
                onDragStart={(e) => e.preventDefault()}
                style={{ left: `${(s.x - s.size / 2) * 100}%`, top: `${((s.y - s.size * 0.42) / HIGH) * 100}%`, width: `${s.size * 100}%`, height: `${(0.082 / HIGH) * 100}%` }}
              />
            );
          })}
        </div>
      )}
    </div>
  );
}
