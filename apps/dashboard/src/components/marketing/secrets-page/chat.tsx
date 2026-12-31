import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { still } from "../building/ticker";
import { COPIES, EVERYBODY } from "./copies";
import { Desk } from "./desk";
import { useOnScreen, useScript } from "./script";

/** Nobody answers, so Sam asks again. */
const NAGS = ["please", "it’s urgent", "hello??"];
/** A chat, its file going round, the headline landing on the copies, and every copy blacked out. */
type Phase = "chat" | "copies" | "slam" | "ink";
/** How long the marker takes to get across the screen. */
const INK_MS = 1300;

/** The first screen: somebody asks for the .env file, you send it, and the page shows where it goes. */
export function Chat({ next }: { next: string }) {
  const scene = useRef<HTMLElement>(null);
  const table = useRef<HTMLDivElement>(null);
  const file = useRef<HTMLSpanElement>(null);
  const composer = useRef<HTMLFormElement>(null);
  const sendButton = useRef<HTMLButtonElement>(null);
  const go = useRef<HTMLButtonElement>(null);
  const papers = useRef<HTMLDivElement[]>([]);
  const slabs = useRef<HTMLSpanElement[]>([]);
  const desk = useRef<Desk | null>(null);
  const nagging = useScript();
  const script = useScript();
  const calm = useReducedMotion();
  // Under reduced motion the page starts where the file has already gone round.
  const [at, setAt] = useState<Phase | null>(null);
  const phase = at ?? (calm ? "slam" : "chat");
  const [counted, setPeople] = useState(1);
  const people = at === null && calm ? EVERYBODY : counted;
  const [said, setSaid] = useState(0);
  const [typing, setTyping] = useState(false);
  const [dead, setDead] = useState(false);
  /** Somebody has touched the chat: it doesn't send the file for them any more. */
  const used = useRef(false);
  const watched = useOnScreen(scene, 0.8);

  useEffect(() => {
    if (!table.current) return;
    const d = new Desk(table.current, papers.current, COPIES);
    desk.current = d;
    return () => {
      d.stop();
      desk.current = null;
    };
  }, []);
  useEffect(() => {
    if (calm && at === null) desk.current?.spread();
  }, [calm, at]);

  /** The button that sent the file is gone when it's over: whoever pressed it goes on from the next one. */
  const pressed = useRef(false);
  useEffect(() => {
    if (phase !== "slam" || !pressed.current) return;
    pressed.current = false;
    go.current?.focus({ preventScroll: true });
  }, [phase]);

  const send = () => {
    pressed.current = composer.current?.contains(document.activeElement) ?? false;
    setTyping(false);
    setDead(false);
    setPeople(1);
    setAt("copies");
    desk.current?.clear(file.current ?? undefined);
    script.start(async (wait) => {
      let gap = 760;
      for (const [i, copy] of COPIES.entries()) {
        desk.current?.launch(i);
        void wait(460).then(() => setPeople((n) => n + copy.people));
        await wait(gap);
        gap = Math.max(150, gap * 0.78);
      }
      await wait(950);
      setAt("slam");
      for (const [i, slab] of slabs.current.entries()) {
        await wait(i ? 210 : 175);
        desk.current?.shove(slab);
      }
    });
  };

  const ink = () => {
    const from = go.current?.getBoundingClientRect();
    const across = Math.hypot(window.innerWidth, window.innerHeight);
    let last = 0;
    for (const el of table.current?.querySelectorAll<HTMLElement>(".sc-v, .sc-stamp") ?? []) {
      const r = el.getBoundingClientRect();
      const ms = !from || still() ? 0 : (Math.hypot(r.left - from.left, r.top - from.top) / across) * INK_MS;
      last = Math.max(last, ms);
      el.style.setProperty("--d", `${Math.round(ms)}ms`);
    }
    const all = people;
    setPeople(all);
    setAt("ink");
    script.start(async (wait) => {
      for (let left = all; left > 0; left--) {
        await wait(1100 / all);
        setPeople(left - 1);
      }
      await wait(Math.max(0, 200 + last * 0.6 - 1100));
      setDead(true);
    });
  };

  const again = () => {
    script.stop();
    setSaid((heard.current = 0));
    setAt("chat");
    desk.current?.clear();
    // The composer is hidden until it's a chat again.
    requestAnimationFrame(() => sendButton.current?.focus({ preventScroll: true }));
  };

  // Sam's nagging, only while somebody is looking. After the last of it the file goes, once.
  const heard = useRef(0);
  const latest = useRef(send);
  latest.current = send;
  useEffect(() => {
    if (phase !== "chat" || !watched || still()) return;
    nagging.start(async (wait) => {
      for (let i = heard.current; i < NAGS.length; i++) {
        await wait(2100);
        setTyping(true);
        await wait(1100);
        setTyping(false);
        setSaid((heard.current = i + 1));
      }
      await wait(2600);
      if (used.current) return;
      used.current = true;
      latest.current();
    });
    return () => {
      nagging.stop();
      setTyping(false);
    };
  }, [phase, watched, nagging]);

  const touched = () => void (used.current = true);
  return (
    <section ref={scene} className="sc-send" data-at={phase} aria-labelledby="sc-title" onPointerDown={touched} onKeyDown={touched}>
      <div className="sc-chat">
        <p className="sc-from">
          Sam <i>now</i>
        </p>
        <p className="sc-bub">
          can you send
          <br />
          me the .env?
        </p>
        <div className="sc-nags">
          {NAGS.slice(0, said).map((nag) => (
            <p key={nag} className="sc-bub">
              {nag}
            </p>
          ))}
          {typing && (
            <p className="sc-bub sc-dots" aria-hidden>
              <b />
              <b />
              <b />
            </p>
          )}
        </div>
      </div>
      <div ref={table} className="sc-desk" aria-hidden>
        {COPIES.map((c, i) => (
          <div
            key={c.stamp}
            ref={(el) => void (el && (papers.current[i] = el))}
            className="sc-cp"
            style={{ "--w": `${c.width}px`, "--sr": `${c.stampTilt ?? -5}deg`, zIndex: i + 1 } as CSSProperties}
          >
            {c.what}
            <span className="sc-stamp">{dead ? "dead key" : c.stamp}</span>
          </div>
        ))}
      </div>
      <h1 id="sc-title" className="sc-slam">
        {["Stop sending", ".env files", "around."].map((words, i) => (
          <span key={words}>
            <span ref={(el) => void (el && (slabs.current[i] = el))} className="sc-slab" style={{ "--i": i } as CSSProperties}>
              {words.split(" ").map((word, w) => (
                <span key={word}>
                  {w > 0 && " "}
                  <span className="sc-word">{word}</span>
                </span>
              ))}
            </span>{" "}
          </span>
        ))}
      </h1>
      <form
        ref={composer}
        className="sc-composer"
        onSubmit={(e) => {
          e.preventDefault();
          if (phase === "chat") send();
        }}
      >
        <span ref={file} className="sc-file">
          <svg viewBox="0 0 34 42" aria-hidden>
            <path className="sc-leaf" d="M2 2h20l10 10v28H2z" />
            <path d="M22 2v10h10M9 21h16M9 28h16M9 35h9" />
          </svg>
          <span>
            .env<small>1 KB</small>
          </span>
        </span>
        <span className="sc-typed">sure, here you go</span>
        <button ref={sendButton} className="sc-go" type="submit">
          Send
        </button>
      </form>
      <div className="sc-tally">
        <p aria-hidden>
          <b>{people}</b> <span>{phase === "ink" ? "people have your new Stripe key" : people === 1 ? "person has your Stripe key" : "people have your Stripe key"}</span>
        </p>
        <div className="sc-acts">
          {phase === "ink" && (
            <button className="sc-again" type="button" onClick={again}>
              Send it again
            </button>
          )}
          <button
            ref={go}
            className="sc-go"
            type="button"
            onClick={() => (phase === "ink" ? document.getElementById(next)?.scrollIntoView({ behavior: still() ? "auto" : "smooth" }) : ink())}
          >
            {phase === "ink" ? "Now pick who may look" : "Black out every copy"}
          </button>
        </div>
      </div>
      <p className="sr-only" aria-live="polite">
        {phase === "slam" ? `${EVERYBODY} people have your Stripe key.` : phase === "ink" ? "You made a new key. Every copy that went round is dead, and nobody has the new one." : ""}
      </p>
    </section>
  );
}
