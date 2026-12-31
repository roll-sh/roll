import { Volume2, VolumeX } from "lucide-react";
import { useEffect, useReducer, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { Front, type Pane } from "./front";
import { knock, listen } from "./knock";
import { Log } from "./log";
import { still } from "./ticker";
import { answersOf, WHERE, type Win } from "./window";

const ARROWS: Record<string, [number, number] | undefined> = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };

/** A line of the sign, each letter a tube that lights by itself. The delays are fixed, so the server and the browser agree. */
function Tubes({ text }: { text: string }) {
  let n = 0;
  return text.split(" ").map((word, w) => (
    <span key={w}>
      {w > 0 && " "}
      <span data-word className="whitespace-nowrap">
        {[...word].map((letter, i) => (
          <i key={i} style={{ "--d": `${(n++ * 263) % 700}ms` } as React.CSSProperties}>
            {letter}
          </i>
        ))}
      </span>
    </span>
  ));
}

const says = (w: Win) => (w.state === "empty" ? "An empty window" : w.state === "sleep" ? `${w.name}, asleep` : `${w.name}, ${w.agent} on a ${WHERE[w.where]}. ${w.state === "ask" ? "Asks: " : ""}${w.title}`);

/** What's written in the opened window: a question with its two answers, or what the agent is doing. */
function Card({ win, answer }: { win: Win; answer: (first: boolean) => void }) {
  const who = (
    <p className="ab-who">
      <b>{win.name}</b> {win.state === "sleep" ? "in a sandbox" : `${win.agent} on a ${WHERE[win.where]}`}
    </p>
  );
  if (win.state === "sleep") {
    return (
      <>
        {who}
        <h2>Asleep.</h2>
        <p className="ab-small">Nothing to do right now. It wakes when an agent is needed.</p>
      </>
    );
  }
  if (win.state === "ask" && win.question) {
    const [first, second] = answersOf(win.question);
    return (
      <>
        {who}
        <h2>{win.title}</h2>
        {win.question.code && <code>{win.question.code}</code>}
        <div className="ab-yn">
          <button type="button" onClick={() => answer(true)}>
            {first}
          </button>
          <button type="button" onClick={() => answer(false)}>
            {second}
          </button>
        </div>
      </>
    );
  }
  return (
    <>
      {who}
      <h2>{win.title}</h2>
      {win.said && <p className="ab-said">{win.said}</p>}
      <Log className="ab-mono" lines={win.lines} gap={win.said ? 850 : 260} goesOn={win.state === "work"} />
    </>
  );
}

/** The first screen: the building's front, the sign on its roof, and whoever is knocking. */
export function Hero({ building, shaft }: { building: RefObject<HTMLDivElement | null>; shaft: RefObject<HTMLDivElement | null> }) {
  const hero = useRef<HTMLElement>(null);
  const sign = useRef<HTMLDivElement>(null);
  const ledge = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const over = useRef<HTMLCanvasElement>(null);
  const card = useRef<HTMLDivElement>(null);
  const [front, setFront] = useState<Front | null>(null);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [sound, setSound] = useState(false);
  /** The window Tab stops at. */
  const [stop, setStop] = useState<string | null>(null);
  const [heard, setHeard] = useState("");

  useEffect(() => {
    const el = { building: building.current!, hero: hero.current!, sign: sign.current!, ledge: ledge.current!, shaft: shaft.current!, front: canvas.current!, over: over.current!, card: card.current! };
    const f = new Front(el, redraw, (loud) => knock(loud ? 0.5 : 0.12));
    let live = true;
    // The sign's scaffold is measured from its letters.
    void (document.fonts?.ready ?? Promise.resolve()).then(() => {
      if (!live) return;
      f.start();
      setFront(f);
    });
    return () => {
      live = false;
      f.stop();
      listen(false);
    };
  }, [building, shaft]);

  const opened = front?.opened ?? null;
  const asking = front?.asking.length ?? 3;
  const tabStop = stop ?? front?.asking[0]?.key ?? front?.panes[0]?.key;

  const focus = (pane: Pane) => {
    setStop(pane.key);
    hero.current?.querySelector<HTMLElement>(`[data-pane="${pane.key}"]`)?.focus({ preventScroll: true });
  };
  const focusCard = () => requestAnimationFrame(() => card.current?.querySelector("button")?.focus({ preventScroll: true }));

  const answer = (first: boolean) => {
    if (!front || !opened) return;
    front.answer(first);
    setHeard(`${opened.win.name}: ${opened.win.said}. ${opened.win.lines.join(" ").replaceAll("$ ", "")}`);
    focus(opened);
  };
  const onArrow = (e: KeyboardEvent, pane: Pane) => {
    const d = ARROWS[e.key];
    if (!d || !front) return;
    e.preventDefault();
    const to = front.beside(pane, ...d);
    if (!to) return;
    front.open(to);
    focus(to);
    const r = (e.currentTarget.parentElement?.querySelector(`[data-pane="${to.key}"]`) ?? e.currentTarget).getBoundingClientRect();
    if (r.top < 80 || r.bottom > window.innerHeight - 20) window.scrollBy({ top: r.top - window.innerHeight / 2, behavior: still() ? "auto" : "smooth" });
  };

  return (
    <section
      ref={hero}
      aria-labelledby="agents-sign"
      className={`ab-hero ${front?.quiet ? "ab-quiet" : ""}`}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !opened) return;
        front?.shut();
        focus(opened);
      }}
    >
      <div aria-hidden className="ab-moon" />
      <canvas ref={canvas} aria-hidden className="ab-front" />
      <canvas ref={over} aria-hidden className="ab-over" />
      <div ref={sign} className="ab-sign">
        <h1 id="agents-sign" aria-label="All your coding agents on one screen." data-sign="on">
          <Tubes text="All your coding agents on one screen." />
        </h1>
        <p aria-hidden data-sign="off">
          <Tubes text="All quiet." />
          <br />
          <Tubes text="Nobody needs you." />
        </p>
      </div>
      <div className="ab-lower">
        <div ref={ledge} className="ab-ledge">
          <p>Start Claude Code, Codex and others on your laptop, a build server or a sandbox we host. When one has a question, it knocks.</p>
          <div className="ab-ledge-act">
            <button
              type="button"
              className={`ab-knockers ${asking ? "" : "ab-calm"}`}
              onClick={() => {
                const pane = front?.next();
                if (!pane) return;
                setStop(pane.key);
                focusCard();
              }}
            >
              <i />
              {asking ? `${asking} need${asking === 1 ? "s" : ""} you` : "Let them knock again"}
            </button>
            <button
              type="button"
              className="ab-sound"
              aria-pressed={sound}
              aria-label="Hear them knock"
              onClick={() => {
                listen(!sound);
                setSound(!sound);
              }}
            >
              {sound ? <Volume2 className="size-[19px]" strokeWidth={1.5} /> : <VolumeX className="size-[19px]" strokeWidth={1.5} />}
            </button>
          </div>
        </div>
      </div>
      <div className="ab-panes" role="group" aria-label="The building's windows, one agent in each. Arrow keys move between them.">
        {front?.panes.map((pane) => (
          <button
            key={pane.key}
            type="button"
            data-pane={pane.key}
            className="ab-pane"
            tabIndex={pane.key === tabStop ? 0 : -1}
            aria-label={says(pane.win)}
            style={{ left: pane.cell.x, top: pane.cell.y, width: pane.cell.w, height: pane.cell.h }}
            onKeyDown={(e) => onArrow(e, pane)}
            onClick={(e) => {
              setStop(pane.key);
              front.open(pane);
              // A click of the keyboard's goes on into the window.
              if (e.detail === 0) focusCard();
            }}
          />
        ))}
      </div>
      <div ref={card} hidden={!opened} className={`ab-card ab-${opened?.win.state ?? "work"}`} style={opened && front ? { left: front.box.x, top: front.box.y, width: front.box.w, height: front.box.h } : undefined}>
        {opened && <Card key={`${opened.key} ${opened.win.said ?? ""}`} win={opened.win} answer={answer} />}
      </div>
      <p className="sr-only" aria-live="polite">
        {front?.quiet ? "All quiet. Nobody needs you." : heard}
      </p>
    </section>
  );
}
