import { useEffect, useReducer, useRef, useState } from "react";
import { Stack } from "./stack";

/** The first screen: the headline is main, and the bots throw their changes on it (stack.ts). */
export function Hero() {
  const screen = useRef<HTMLElement>(null);
  const ground = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const swap = useRef<HTMLButtonElement>(null);
  const [stack, setStack] = useState<Stack | null>(null);
  const [, redraw] = useReducer((n: number) => n + 1, 0);

  useEffect(() => {
    const s = new Stack({ screen: screen.current!, ground: ground.current!, canvas: canvas.current! }, redraw);
    let live = true;
    // The blocks are measured from their letters.
    const fonts = document.fonts ? Promise.all([document.fonts.load('600 40px "Geist Variable"'), document.fonts.load('500 14px "Geist Mono Variable"')]) : Promise.resolve();
    void fonts.catch(() => {}).then(() => {
      if (!live) return;
      s.start();
      setStack(s);
    });
    return () => {
      live = false;
      s.stop();
    };
  }, []);

  const byHand = stack?.mode === "hand";
  const onKey = (e: React.KeyboardEvent, down: boolean) => {
    if (!stack || !byHand) return;
    if (down && e.key === "Escape") void stack.byQueue();
    // Space steers here, so it doesn't press the button too.
    else if (stack.key(e.key, down)) e.preventDefault();
  };

  return (
    <section ref={screen} className="cd-main" aria-labelledby="code-title" onKeyDown={(e) => onKey(e, true)} onKeyUp={(e) => onKey(e, false)}>
      <h1 id="code-title" className="sr-only">
        Git hosting that keeps up with your agents.
      </h1>
      <canvas
        ref={canvas}
        aria-hidden
        className="cd-sky"
        onPointerDown={(e) => stack?.down(e.nativeEvent)}
        onPointerMove={(e) => stack?.move(e.nativeEvent)}
        onPointerUp={(e) => stack?.up(e.nativeEvent)}
        onPointerCancel={(e) => stack?.up(e.nativeEvent)}
      />
      <div ref={ground} className="cd-ground" data-red={stack?.red || undefined}>
        <div className="cd-wrap">
          <p>Dozens of agents can push at the same time. Turn on the merge queue and it tests their pull requests together and lands the ones that pass, so main keeps working.</p>
          <div className="cd-land">
            <p className="cd-say" aria-live={byHand ? "polite" : "off"}>
              <span key={stack?.said}>{stack?.said ?? "These agents send pull requests all day."}</span>
            </p>
            <button
              ref={swap}
              type="button"
              className="cd-big"
              data-over={stack?.over || undefined}
              onClick={(e) => {
                if (!stack) return;
                // Its keys are heard here, and Safari doesn't focus a button that's clicked.
                swap.current?.focus({ preventScroll: true });
                if (byHand) void stack.byQueue();
                else stack.byHand(e.detail === 0 ? "keys" : window.matchMedia("(hover: none)").matches ? "touch" : "mouse");
              }}
            >
              {byHand ? "Let the queue do it" : "Land them yourself"}
            </button>
          </div>
        </div>
      </div>
    </section>
  );
}
