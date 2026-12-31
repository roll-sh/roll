import { useEffect, useRef, useState, type RefObject } from "react";
import { WRAP } from "../layout";
import { clock, left, OPEN_MS, PRESS_MS, useDb, useNow, type Keys } from "./keys";
import { once, stamp, Strip } from "./strip";

/** What the wall says: before anything was written, once something was, and after the power came back. */
const WORDS = {
  ask: ["Write to", "this Redis.", "Then pull", "the plug."],
  got: ["Got it.", "Now pull", "the plug."],
  back: ["A Redis that", "remembers", "after a restart."],
};
export type Say = keyof typeof WORDS;
/** What it says under that once it's back. */
export interface News {
  text: string;
  how?: string;
}

const PEEL: Keyframe[] = [
  { transform: "none" },
  { transform: "rotate(7deg)", offset: 0.22 },
  { transform: "rotate(5deg)", offset: 0.34 },
  { transform: "translateY(105vh) rotate(58deg)" },
];

/** After the dark the countdowns run down to where they are by now. */
const CATCH_UP = 1700;
function shownAt(now: number, lag: { from: number; at: number } | null) {
  if (!lag) return now;
  const k = Math.min(1, Math.max(0, (now - lag.at - 750) / 900));
  return lag.from + (now - lag.from) * (1 - Math.pow(1 - k, 3));
}

/**
 * The first screen: a wall with a socket on it (plug.ts draws that), and three keys. Write in
 * them, pull the plug, and they're still there when it's back in.
 */
export function Wall({ keys, say, news, turn, out, lag, headline, told, bell, press, onWrote, onClear }: {
  keys: Keys;
  say: Say;
  news: News | null;
  /** The words turn over; they don't after the dark, or on a first look. */
  turn: boolean;
  out: boolean;
  /** Set for a moment after the power's back: when it went, and when it came. */
  lag: { from: number; at: number } | null;
  headline: RefObject<HTMLHeadingElement | null>;
  told: RefObject<HTMLParagraphElement | null>;
  bell: RefObject<HTMLButtonElement | null>;
  press: (down: boolean) => void;
  onWrote: () => void;
  onClear: () => void;
}) {
  const db = useDb(keys);
  const input = useRef<HTMLInputElement>(null);
  const nameStrip = useRef<HTMLDivElement>(null);
  const pressStrip = useRef<HTMLDivElement>(null);
  const openStrip = useRef<HTMLDivElement>(null);
  const [peeling, setPeeling] = useState<"" | "presses" | "opened">("");
  const [openGone, setOpenGone] = useState(false);

  const catching = lag !== null;
  const tick = useNow(catching ? 40 : 200, !out);
  const now = tick && Math.max(tick, lag?.at ?? 0);
  const shown = shownAt(now, lag && now - lag.at < CATCH_UP ? lag : null);
  const pressed = db.presses > 0 && (peeling === "presses" || db.pressesEnd > shown);
  const openLeft = db.openedEnd - shown;

  // A key whose time is up comes off the wall.
  useEffect(() => {
    if (out || catching || peeling || !now) return;
    const drop = (key: "presses" | "opened", strip: HTMLElement | null, then: () => void) => {
      setPeeling(key);
      void once(strip, PEEL, { duration: 1150, easing: "cubic-bezier(.5,.05,.8,.4)" }).then(() => {
        then();
        setPeeling("");
      });
    };
    if (db.presses && db.pressesEnd <= now) drop("presses", pressStrip.current, () => keys.db.pressesEnd <= Date.now() && keys.write({ presses: 0 }));
    else if (db.openedEnd <= now && !openGone) drop("opened", openStrip.current, () => setOpenGone(true));
  }, [now, out, catching, peeling, openGone, db, keys]);

  const ring = () => {
    if (out || peeling === "presses") return;
    const at = Date.now();
    keys.write({ presses: (db.pressesEnd > at ? db.presses : 0) + 1, pressesEnd: at + PRESS_MS });
    stamp(pressStrip.current);
    onWrote();
  };

  // On a keyboard, start typing and it goes in the first strip: no need to click it, and the page doesn't take the focus.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey || e.metaKey || e.altKey || e.isComposing || e.defaultPrevented || !/^\p{L}$/u.test(e.key)) return;
      if (document.activeElement && document.activeElement !== document.body) return;
      if (window.scrollY > window.innerHeight / 2 || out) return;
      input.current?.focus({ preventScroll: true });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [out]);

  return (
    <section className="rd-wall" aria-labelledby="redis-say">
      <div className={`${WRAP} rd-wallin`}>
        <h1 ref={headline} id="redis-say" key={say} data-say={say} data-turn={turn || undefined}>
          {WORDS[say].map((line) => (
            <span key={line}>{line} </span>
          ))}
        </h1>
        {news && (
          <p ref={told} key={news.text} className="rd-news">
            {news.text}
            {news.how && <span> {news.how}</span>}
          </p>
        )}
        <div className="rd-desk">
          <div className="rd-strips" role="group" aria-label="What's in the database">
            <label className="contents">
              <Strip ref={nameStrip} name="name" ttl={db.name ? "no end" : ""}>
                <input
                  ref={input}
                  data-next={say === "ask" || undefined}
                  value={db.name}
                  onChange={(e) => {
                    keys.write({ name: e.target.value });
                    if (e.target.value.trim()) onWrote();
                  }}
                  onBlur={() => {
                    if (db.name === db.name.trim()) return;
                    keys.write({ name: db.name.trim() });
                  }}
                  onKeyDown={(e) => {
                    if (e.key !== "Enter") return;
                    stamp(nameStrip.current);
                    e.currentTarget.blur();
                  }}
                  maxLength={14}
                  autoComplete="off"
                  autoCapitalize="words"
                  spellCheck={false}
                  placeholder="type your name"
                  aria-label="Your name"
                />
              </Strip>
            </label>
            <Strip ref={pressStrip} name="presses" empty={!pressed} value={pressed ? db.presses : "press the button"} ttl={pressed ? left(db.pressesEnd - shown) : ""} left={(db.pressesEnd - shown) / PRESS_MS} />
            <Strip ref={openStrip} name="opened" empty={openGone} value={openGone ? "ran out" : db.opened ? clock(db.opened).slice(0, 5) : ""} ttl={openGone || !now ? "" : left(openLeft)} left={now ? openLeft / OPEN_MS : 1} />
          </div>
          <button
            ref={bell}
            type="button"
            className="rd-bell"
            aria-label="Add one to presses"
            onPointerDown={(e) => !e.button && press(true)}
            onPointerUp={() => press(false)}
            onPointerLeave={() => press(false)}
            onPointerCancel={() => press(false)}
            onClick={(e) => {
              ring();
              if (e.detail) return;
              press(true);
              setTimeout(() => press(false), 130);
            }}
          />
        </div>
        <p className="rd-note">
          A small model of it, running in your browser. What you write stays here.{" "}
          <button
            type="button"
            onClick={() => {
              keys.clear();
              setOpenGone(false);
              onClear();
            }}
          >
            Clear it
          </button>
        </p>
      </div>
    </section>
  );
}
