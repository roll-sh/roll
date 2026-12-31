import { useReducedMotion } from "@roll/brand";
import { useRef, useState, type PointerEvent } from "react";
import { BOTS, type Bot } from "../../bots";
import type { Head } from "../../building/head";
import { LiveBot } from "../../building/live-bot";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part, QUIET } from "../kit";

const KNOCKS: readonly { bot: Bot; asks: string; tool: string; yes: string; no: string }[] = [
  { bot: BOTS.clam, asks: "Can I delete the Redis database sessions?", tool: "redis_delete_database", yes: "It’s deleted.", no: "No, people are still signed in." },
  { bot: BOTS.juno, asks: "Can I put the new gelato shop online?", tool: "apps_deploy", yes: "It’s online.", no: "No, not on a Friday." },
  { bot: BOTS.otto, asks: "Can I read the live Stripe key?", tool: "secrets_reveal", yes: "It has the key.", no: "No, use the test one." },
];

type Answer = "yes" | "no" | null;

/** Your side of the door. Whoever knocks says exactly what it wants, and your yes is for that and nothing else. */
export function Peephole() {
  const scene = useRef<HTMLDivElement>(null);
  const head = useRef<Head>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [at, setAt] = useState(0);
  const [here, setHere] = useState(true);
  const [answer, setAnswer] = useState<Answer>(null);
  const [tip, setTip] = useState({ x: 0, y: 0 });
  const { bot, asks, tool, yes, no } = KNOCKS[at];

  const next = () =>
    script.start(async (wait) => {
      setHere(false);
      await wait(750);
      setAnswer(null);
      setAt((at + 1) % KNOCKS.length);
      await wait(60);
      setHere(true);
    });
  const say = (a: "yes" | "no") => {
    setAnswer(a);
    if (a === "yes") head.current?.nod();
    else head.current?.shake();
    script.stop();
  };
  // Nobody at the door until you get there.
  useByItself(scene, 200, () =>
    script.start(async (wait) => {
      setHere(false);
      await wait(900);
      setHere(true);
    }),
  );
  const peer = (e: PointerEvent<HTMLDivElement>) => {
    if (reduced || e.pointerType !== "mouse") return;
    const r = e.currentTarget.getBoundingClientRect();
    setTip({ x: ((e.clientX - r.left) / r.width) * 2 - 1, y: ((e.clientY - r.top) / r.height) * 2 - 1 });
  };

  return (
    <Part at="middle" title="It knocks first." lede="Before an agent deletes something, puts it online or opens a secret, you hear exactly what it wants. Your yes is for that one thing, once.">
      <div ref={scene} className="pl-ac-inside" onPointerMove={peer}>
        <div aria-hidden className="pl-ac-hole" style={{ translate: `${tip.x * 6}px ${tip.y * 4}px` }}>
          <div className="pl-ac-lens">
            <svg viewBox="0 0 400 400" style={{ translate: `${tip.x * -10}px ${tip.y * -7}px` }}>
              <circle cx="200" cy="200" r="230" />
              <path d="M-40 430 Q110 330 160 238 H240 Q290 330 440 430Z" data-floor />
              <rect x="160" y="140" width="80" height="98" rx="4" data-far />
              <rect x="186" y="176" width="28" height="62" rx="2" data-exit />
              <path d="M-30 -30 Q110 60 160 140 M430 -30 Q290 60 240 140 M-40 430 Q110 330 160 238 M440 430 Q290 330 240 238 M20 366 Q200 408 380 366 M88 312 Q200 334 312 312 M130 274 Q200 286 270 274" />
              <path d="M118 290 V138 Q100 124 78 112 V318 M282 290 V138 Q300 124 322 112 V318 M46 344 V92 M354 344 V92" />
            </svg>
            <span className="pl-ac-visitor" data-here={here || undefined} style={{ translate: `${tip.x * -22}px ${tip.y * -14}px` }}>
              <LiveBot key={bot.seed} seed={bot.seed} color={bot.color} head={head} look doing={answer === "yes" ? "done" : "idle"} />
            </span>
          </div>
        </div>
        <div className="pl-ac-word" aria-live="polite">
          <p className="pl-ac-who">{bot.name} is at the door</p>
          <h3>{asks}</h3>
          <code>{tool}</code>
          {answer ? (
            <div className="pl-ac-answer">
              <p><b>{answer === "yes" ? yes : `“${no}”`}</b> {answer === "yes" ? `${bot.name} has to ask again next time.` : `${bot.name} hears your reason, and does something else.`}</p>
              <button type="button" onClick={next} className={QUIET}>See who’s next</button>
            </div>
          ) : (
            <div className="pl-ac-choice">
              <button type="button" onClick={() => say("yes")} className={MAIN}>Yes, this once</button>
              <button type="button" onClick={() => say("no")} className={QUIET}>No</button>
            </div>
          )}
        </div>
      </div>
    </Part>
  );
}
