import { useEffect, useRef, useState, type ReactNode } from "react";
import { Board } from "./board";
import { Catch } from "./catch";
import { End } from "./end";
import { Keys, many, useNow } from "./keys";
import { Line } from "./line";
import { startPlug, type Plug } from "./plug";
import { Second } from "./second";
import { Wall, type News, type Say } from "./wall";
import { still } from "../building/ticker";
import "./plug.css";

const HOW = "roll keeps a copy in object storage and starts again from it.";

/** What's still there after the power was off from `off` until `now`. */
function newsOf({ name, presses, pressesEnd }: Keys["db"], off: number, now: number): string {
  const secs = many(Math.max(1, Math.round((now - off) / 1000)), "second");
  const one = presses === 1;
  const count = one ? "press" : `${presses} presses`;
  const start = `The power was off for ${secs}.`;
  if (presses && pressesEnd > off) {
    if (pressesEnd <= now) return `${start} ${name ? `${name} is still here. ` : ""}Your ${count} ran out in the meantime, as ${one ? "it" : "they"} should.`;
    if (name) return `${start} ${name} is still here, and so ${one ? "is" : "are"} your ${count}, with ${secs} less to go.`;
    return `${start} Your ${count} ${one ? "is" : "are"} still here, with ${secs} less to go.`;
  }
  return `${start} ${name ? `${name} is still here.` : "What was on the wall is still on it, and its countdown kept going."}`;
}

function OffFor({ since }: { since: number }) {
  const now = useNow(250);
  return <span className="rd-offfor">off for {many(Math.max(0, Math.floor((now - since) / 1000)), "second")}</span>;
}

/**
 * The Redis page: a wall with a socket on it, and the plug that keeps the page running. Pull it and
 * everything goes dark; push it back and what you wrote is still there. Below it, each scene is one
 * more thing a Redis does that you can try (docs/marketing.md, "The Redis page"). The header and
 * the footer come in from the route, since they go dark too.
 */
export function RedisPlug({ header, children, footer }: { header?: ReactNode; children?: ReactNode; footer?: ReactNode }) {
  const [keys] = useState(() => new Keys());
  const root = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const hit = useRef<HTMLButtonElement>(null);
  const bell = useRef<HTMLButtonElement>(null);
  const headline = useRef<HTMLHeadingElement>(null);
  const told = useRef<HTMLParagraphElement>(null);
  const plug = useRef<Plug>(null);
  const [say, setSay] = useState<Say>("ask");
  const [turn, setTurn] = useState(false);
  const [news, setNews] = useState<News | null>(null);
  /** When the power went, 0 while it's on. */
  const [offAt, setOffAt] = useState(0);
  const [lag, setLag] = useState<{ from: number; at: number } | null>(null);
  const [flat, setFlat] = useState(false);
  const [heard, setHeard] = useState("");

  useEffect(() => {
    if (keys.open()) {
      setSay("back");
      setNews({ text: `You closed this page and came back, and ${keys.db.name} was still here. Now try pulling the plug.` });
    }
    let off = 0;
    const p = startPlug({ stage: stage.current!, canvas: canvas.current!, hit: hit.current!, bell: bell.current!, words: () => [headline.current, told.current] }, {
      out: () => {
        off = Date.now();
        if (document.activeElement !== hit.current) (document.activeElement as HTMLElement | null)?.blur();
        setOffAt(off);
        setLag(null);
        setHeard("The power is off and the page is dark.");
      },
      in: () => {
        const at = Date.now();
        const text = newsOf(keys.db, off, at);
        keys.write({ pulls: keys.db.pulls + 1 });
        setOffAt(0);
        setTurn(false);
        setSay("back");
        setNews({ text, how: HOW });
        if (!still()) setLag({ from: off, at });
        setHeard(`The power is back. ${text}`);
      },
      power: (v) => root.current?.style.setProperty("--rd-power", v.toFixed(3)),
      nudge: () => setHeard("It holds. Hold on to it and pull, or press Enter."),
      flat: setFlat,
    });
    plug.current = p;
    return () => {
      p.stop();
      plug.current = null;
    };
  }, [keys]);

  useEffect(() => {
    if (!lag) return;
    const t = setTimeout(() => setLag(null), 1700);
    return () => clearTimeout(t);
  }, [lag]);

  const out = offAt > 0;
  const speak = (what: Say) => {
    setTurn(true);
    setSay(what);
    setNews(null);
  };

  return (
    <div ref={root} className="rd-page" data-flat={flat || undefined}>
      <div className="rd-lit" inert={out}>
        {header}
        <main className="flex-1">
          <Wall
            keys={keys}
            say={say}
            news={news}
            turn={turn}
            out={out}
            lag={lag}
            headline={headline}
            told={told}
            bell={bell}
            press={(down) => plug.current?.bell(down)}
            onWrote={() => say === "ask" && speak("got")}
            onClear={() => speak("ask")}
          />
          <Catch off={out} />
          <Board keys={keys} />
          <Second keys={keys} />
          <Line />
          <End keys={keys} />
          {children}
        </main>
        {footer}
      </div>
      <div aria-hidden className="rd-dark" />
      <div ref={stage} className="rd-stage">
        <canvas ref={canvas} aria-hidden />
        <button ref={hit} type="button" className="rd-plug" aria-label={out ? "The plug, pulled out. Push it back in." : "The plug. Pull it out."} />
      </div>
      {out && (
        <div className="rd-again">
          <button
            type="button"
            onClick={() => {
              plug.current?.toggle();
              hit.current?.focus({ preventScroll: true });
            }}
          >
            Push it back in
          </button>
          <OffFor since={offAt} />
        </div>
      )}
      <p role="status" className="sr-only">
        {heard}
      </p>
    </div>
  );
}
