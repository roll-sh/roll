import { useEffect, useRef, useState, type RefObject } from "react";
import { still } from "../building/ticker";

type Wait = (ms: number) => Promise<void>;

/**
 * What a scene does step by step. Starting it again, or stopping it, leaves the earlier run at the
 * wait it was in for good, so a run never has to ask whether it's still wanted. Under reduced
 * motion nothing waits.
 */
export class Script {
  private run = 0;

  start(steps: (wait: Wait) => Promise<void>) {
    const me = ++this.run;
    void steps((ms) => new Promise((go) => void setTimeout(() => me === this.run && go(), still() ? 0 : ms)));
  }
  stop() {
    this.run++;
  }
}

/** A script that stops when its scene leaves the page. */
export function useScript(): Script {
  const [script] = useState(() => new Script());
  useEffect(() => () => script.stop(), [script]);
  return script;
}

const STEPS = Array.from({ length: 21 }, (_, i) => i / 20);

/** Whether at least `share` of `el`, or of the window where it's the taller one, is on screen in a tab somebody has open. */
export function useOnScreen(el: RefObject<Element | null>, share = 0): boolean {
  const [on, setOn] = useState(false);
  useEffect(() => {
    if (!el.current) return;
    let seen = false;
    const tell = () => setOn(seen && !document.hidden);
    const io = new IntersectionObserver(
      (entries) => {
        const e = entries[entries.length - 1];
        seen = e.isIntersecting && e.intersectionRect.height >= share * Math.min(e.boundingClientRect.height, window.innerHeight);
        tell();
      },
      { threshold: STEPS },
    );
    io.observe(el.current);
    document.addEventListener("visibilitychange", tell);
    return () => {
      io.disconnect();
      document.removeEventListener("visibilitychange", tell);
    };
  }, [el, share]);
  return on;
}

const TOUCHES = ["pointerdown", "keydown", "input"] as const;

/**
 * Plays a scene once by itself, `after` ms into being looked at, and never once somebody has touched
 * it. `touched` hears about that touch, for a scene that has to let go of what it was showing.
 * `share` is how much of it has to be on screen first.
 */
export function useByItself(el: RefObject<HTMLElement | null>, after: number, show: () => void, touched?: () => void, share = 0.6) {
  const on = useOnScreen(el, share);
  const over = useRef(false);
  const latest = useRef({ show, touched });
  latest.current = { show, touched };

  useEffect(() => {
    const scene = el.current;
    if (!scene) return;
    const touch = () => {
      over.current = true;
      latest.current.touched?.();
      for (const t of TOUCHES) scene.removeEventListener(t, touch, true);
    };
    for (const t of TOUCHES) scene.addEventListener(t, touch, true);
    return () => {
      for (const t of TOUCHES) scene.removeEventListener(t, touch, true);
    };
  }, [el]);

  useEffect(() => {
    if (!on || over.current || still()) return;
    const timer = setTimeout(() => {
      if (over.current) return;
      over.current = true;
      latest.current.show();
    }, after);
    return () => clearTimeout(timer);
  }, [on, after]);
}
