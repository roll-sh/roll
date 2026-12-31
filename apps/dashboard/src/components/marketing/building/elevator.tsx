import { useEffect, useRef, type RefObject } from "react";
import type { Head } from "./head";
import { LiveBot } from "./live-bot";
import { clamp, play, still } from "./ticker";

/** The lift beside the page: one car that stays in view, down through the whole building, with Kit in it. */
export function Elevator({ shaft }: { shaft: RefObject<HTMLDivElement | null> }) {
  const cab = useRef<HTMLDivElement>(null);
  const dial = useRef<HTMLSpanElement>(null);
  const kit = useRef<Head>(null);

  useEffect(() => {
    const el = shaft.current;
    const car = cab.current;
    if (!el || !car) return;
    const rooms = [...el.parentElement!.querySelectorAll<HTMLElement>("[data-floor]")];
    let off = 0;
    let speed = 0;
    let was = window.scrollY;
    let floor = "";
    return play(el, (now, dt) => {
      const { scrollY, innerHeight: h } = window;
      speed += ((scrollY - was) / dt - speed) * Math.min(1, dt * 8);
      was = scrollY;
      // At the front it calls at a few floors by itself.
      const calls = [0, -0.2, 0.16, -0.08, 0.22];
      const idle = scrollY < h * 0.4 && !still();
      const goal = idle ? calls[Math.floor(now / 5200) % calls.length] * h : 0;
      off += (goal - off) * (1 - Math.exp(-dt * (idle ? 1.7 : 6)));
      car.style.transform = `translateY(${off.toFixed(1)}px)`;
      const r = car.getBoundingClientRect();
      const y = r.top + r.height / 2;
      const room = rooms.find((e) => {
        const b = e.getBoundingClientRect();
        return y > b.top && y < b.bottom;
      });
      const at = room?.dataset.floor ?? String(clamp(4 + Math.round((h * 1.2 - y - scrollY) / 120), 4, 12));
      if (at !== floor) {
        floor = at;
        car.dataset.at = at;
        if (dial.current) dial.current.textContent = at;
      }
      const going = clamp(speed / 900 + (goal - off) / 500, -1, 1);
      if (kit.current) kit.current.gaze = Math.abs(going) > 0.12 ? { x: 0, y: going } : room ? { x: -0.9, y: 0.1 } : null;
    });
  }, [shaft]);

  return (
    <div ref={shaft} aria-hidden className="ab-shaft">
      <div className="ab-motor" />
      <div ref={cab} className="ab-cab">
        <span ref={dial} className="ab-dial" />
        <div className="ab-car">
          <LiveBot seed="shape_lynx_dot" color="violet" head={kit} />
        </div>
      </div>
    </div>
  );
}
