import { useEffect, useRef, useState } from "react";
import { still } from "../building/ticker";
import { Heap } from "./heap";

type State = { is: "rest" } | { is: "held" } | { is: "done"; merges: number; seconds: number };
/** Seconds it waits for somebody before it shows a second by itself, and before it starts over. */
const ALONE = 3.5;
const REST = 9;

const how = (seconds: number) => (seconds < 0.8 ? `That was ${seconds.toFixed(1)} seconds. Hold a little longer.` : `In ${seconds <= 1.25 ? "about a second" : `${seconds.toFixed(1)} seconds`}. That’s how fast roll merged in a test on a laptop, with 64 agents pushing at once: about 1,300 to 1,700 a second. It only looks at the files that changed.`);

/** Hold the words down for a second, and every merge roll did in one falls down. */
export function Second() {
  const screen = useRef<HTMLElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const words = useRef<HTMLDivElement>(null);
  const number = useRef<HTMLSpanElement>(null);
  const [state, setState] = useState<State>({ is: "rest" });
  const heap = useRef<Heap>(null);
  /** What a frame reads: how long it has been held, or left alone, and whether anyone ever held it. */
  const now = useRef({ held: false, seconds: 0, idle: 0, mine: false, shown: false });

  const hold = () => {
    if (now.current.held) return;
    Object.assign(now.current, { held: true, seconds: 0 });
    heap.current?.hold();
    setState({ is: "held" });
  };
  const release = () => {
    const s = now.current;
    if (!s.held) return;
    Object.assign(s, { held: false, idle: 0 });
    heap.current?.release();
    setState({ is: "done", merges: heap.current?.merges ?? 0, seconds: s.seconds });
  };
  const press = useRef({ hold, release });
  press.current = { hold, release };

  useEffect(() => {
    const h = new Heap({ screen: screen.current!, canvas: canvas.current!, words: words.current! }, (dt) => {
      const s = now.current;
      if (s.held) {
        s.seconds += dt;
        if (number.current) number.current.textContent = h.merges.toLocaleString("en");
        if (!s.mine && s.seconds >= 1) press.current.release();
        return;
      }
      const r = screen.current!.getBoundingClientRect();
      const looking = r.top < window.innerHeight * 0.4 && r.bottom > window.innerHeight * 0.6;
      s.idle = looking ? s.idle + dt : 0;
      if (!s.mine && !s.shown && !still() && s.idle > ALONE) {
        s.shown = true;
        press.current.hold();
      } else if (s.idle > REST) setState((was) => (was.is === "done" ? { is: "rest" } : was));
    });
    heap.current = h;
    h.start();
    return () => {
      h.stop();
      heap.current = null;
    };
  }, []);

  const mine = () => {
    now.current.mine = true;
    hold();
  };

  return (
    <section ref={screen} className="cd-second" aria-label="How fast roll merges">
      <canvas ref={canvas} aria-hidden />
      <div ref={words} className="cd-heap-words cd-wrap">
        <button
          type="button"
          data-down={state.is === "held" || undefined}
          onPointerDown={(e) => {
            if (e.button) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            mine();
          }}
          onPointerUp={release}
          onPointerCancel={release}
          onLostPointerCapture={release}
          onContextMenu={(e) => e.preventDefault()}
          onKeyDown={(e) => {
            if (e.key !== " " && e.key !== "Enter") return;
            e.preventDefault();
            if (!e.repeat) mine();
          }}
          onKeyUp={(e) => (e.key === " " || e.key === "Enter") && release()}
          onBlur={release}
        >
          {state.is === "rest" ? (
            <>
              Hold here for
              <br />
              one second.
            </>
          ) : (
            <>
              <span ref={number} className="tabular-nums">
                {state.is === "done" ? state.merges.toLocaleString("en") : "0"}
              </span>
              <br />
              {state.is === "done" && state.merges === 1 ? "merge." : "merges."}
            </>
          )}
        </button>
        <p aria-live="polite">{state.is === "rest" ? "You’ll see how many merges roll does in that time." : state.is === "done" ? how(state.seconds) : ""}</p>
      </div>
    </section>
  );
}
