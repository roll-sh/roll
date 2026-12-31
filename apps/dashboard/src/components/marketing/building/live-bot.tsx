import { useEffect, useRef, type RefObject } from "react";
import type { BotColor } from "@/lib/bot-color";
import { attends, type Behaviour } from "@/lib/bot-motion";
import { Head } from "./head";
import { fit, paint, play, pointer } from "./ticker";

/** One of the page's big bots, as wide as its class says. `head` hands out its head, to nod or look somewhere. */
export function LiveBot({ seed, color, doing = "idle", look = false, head, className = "" }: { seed: string; color: BotColor; doing?: Behaviour; look?: boolean; head?: RefObject<Head | null>; className?: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const own = useRef<Head>(null);
  const first = useRef(doing);
  first.current = doing;

  useEffect(() => {
    const el = canvas.current?.parentElement;
    if (!canvas.current || !el) return;
    const cv = canvas.current;
    const h = new Head(seed, color, first.current);
    own.current = h;
    if (head) head.current = h;
    const stop = play(el, (now, dt) => {
      const s = el.offsetWidth;
      const c = s ? fit(cv, s * 1.4, s * 1.4) : null;
      if (!c) return;
      if (pointer.x !== null && pointer.y !== null && (h.look || attends(h.doing, false) !== "none")) {
        const r = el.getBoundingClientRect();
        h.sense(pointer.x - r.left - r.width / 2, pointer.y - r.top - r.height / 2, s);
      } else h.sense(null);
      h.step(now, dt);
      c.clearRect(0, 0, s * 1.4, s * 1.4);
      h.draw(c, s * 0.7, s * 0.7, s);
    });
    return () => {
      stop();
      own.current = null;
      if (head) head.current = null;
    };
  }, [seed, color, head]);

  useEffect(() => {
    if (own.current) own.current.look = look;
    own.current?.set(doing);
    paint();
  }, [doing, look, seed, color]);

  return (
    <span aria-hidden className={`ab-bot ${className}`}>
      <canvas ref={canvas} />
    </span>
  );
}
