import { useCallback, useEffect, useRef, useState, type PointerEvent } from "react";
import { fit, paint, play, smooth, still } from "../building/ticker";
import { onSchemeChange } from "../in-view";
import { WRAP } from "../layout";
import { clock, left, many, nth, rankOf, useNow, type Db, type Keys } from "./keys";
import { once, stamp, Strip } from "./strip";

/** Pixels of tape for a second. */
const PX = 15;
/** The demo: how far back it goes at most, and when it's there and back again, in seconds. */
const BACK = 24_000;
const DEMO = [3, 6.5, 8.5, 12] as const;

/** The three keys as they were at `t`. */
function Then({ db, t }: { db: Db; t: number }) {
  const has = db.presses > 0 && db.pressesEnd > t;
  return (
    <div className="rd-strips">
      <Strip name="name" empty={!db.name} value={db.name || "not there yet"} />
      <Strip name="presses" empty={!has} value={has ? db.presses : "not there"} ttl={has ? left(db.pressesEnd - t) : ""} />
      <Strip name="board" value={`${many(db.scores.you, "point")}, ${nth(rankOf(db.scores))}`} />
    </div>
  );
}

interface Made {
  from: number;
  db: Db;
}
/** The copy. A key's end stays the moment it was: one that ran out since isn't in it. */
function Copy({ made, add }: { made: Made; add: (presses: number, end: number) => void }) {
  const now = useNow(250) || made.from;
  const box = useRef<HTMLDivElement>(null);
  const strip = useRef<HTMLDivElement>(null);
  const { db, from } = made;
  const has = db.presses > 0 && db.pressesEnd > now;
  useEffect(() => {
    const wide = window.innerWidth >= 860;
    void once(box.current, [{ transform: wide ? "translateX(-528px)" : "translateY(-190px)" }, { transform: "none" }], { duration: 700, easing: "cubic-bezier(.23,1,.32,1)" });
  }, [from]);
  return (
    <div ref={box} className="rd-copied">
      <p className="rd-cap">The copy, from {clock(from)}</p>
      <div className="rd-strips">
        <Strip name="name" empty={!db.name} value={db.name || "not there"} />
        <Strip ref={strip} name="presses" value={has ? db.presses : db.presses ? "ran out since" : 0} ttl={has && Number.isFinite(db.pressesEnd) ? left(db.pressesEnd - now) : ""}>
          <button
            type="button"
            aria-label="Add one to presses in the copy"
            onClick={() => {
              add(has ? db.presses + 1 : 1, has ? db.pressesEnd : Infinity);
              stamp(strip.current);
            }}
          >
            add 1
          </button>
        </Strip>
        <Strip name="board" value={`${many(db.scores.you, "point")}, ${nth(rankOf(db.scores))}`} />
      </div>
    </div>
  );
}

/** Any second since the page was opened: drag the clock back, see what was in the database, and copy it. */
export function Second({ keys }: { keys: Keys }) {
  const section = useRef<HTMLElement>(null);
  const tape = useRef<HTMLCanvasElement>(null);
  /** The moment looked at: null while it's now. */
  const at = useRef<number | null>(null);
  const drag = useRef<{ x: number; t: number; lastX: number; lastT: number } | null>(null);
  const speed = useRef(0);
  const touched = useRef(false);
  const [view, setView] = useState<{ t: number; past: boolean; db: Db }>({ t: 0, past: false, db: keys.db });
  const [made, setMade] = useState<Made | null>(null);
  const [cmd, setCmd] = useState("15m");

  const go = useCallback((t: number) => {
    at.current = t >= Date.now() - 400 ? null : Math.max(keys.born, t);
    paint();
  }, [keys]);

  useEffect(() => {
    const el = tape.current!;
    const css = getComputedStyle(el);
    const read = () => ({ tick: css.getPropertyValue("--rd-tick"), write: css.getPropertyValue("--danger"), now: css.getPropertyValue("--fg"), label: css.getPropertyValue("--muted") });
    let ink = read();
    const themed = onSchemeChange(() => {
      ink = read();
      paint();
    });
    let shown = 0;
    const draw = (t: number) => {
      const w = el.clientWidth;
      const h = el.clientHeight;
      const c = w ? fit(el, w, h) : null;
      if (!c) return;
      c.clearRect(0, 0, w, h);
      const mid = Math.round(w / 2);
      const x = (when: number) => mid + ((when - t) / 1000) * PX;
      const from = Math.max(keys.born, t - (mid / PX) * 1000);
      const to = Math.min(Date.now(), t + ((w - mid) / PX) * 1000);
      c.fillStyle = ink.tick;
      for (let s = Math.ceil(from / 1000); s * 1000 <= to; s++) c.fillRect(x(s * 1000), 0, 1, s % 10 ? 10 : 22);
      c.fillStyle = ink.write;
      let last = -9;
      for (const when of keys.writes(from)) {
        const px = Math.round(x(when));
        if (when > to || px === last) continue;
        c.fillRect(px, 26, 2, 16);
        last = px;
      }
      c.fillStyle = ink.now;
      c.fillRect(mid - 1.5, 0, 3, 50);
      const born = x(keys.born);
      if (born < 0) return;
      c.fillRect(born, 0, 1, 50);
      const leftOf = born > 150;
      c.font = '500 12px "Geist Mono Variable", ui-monospace, monospace';
      c.fillStyle = ink.label;
      c.textAlign = leftOf ? "right" : "left";
      c.fillText("you opened the page", born + (leftOf ? -8 : 8), 60);
    };
    const stop = play(section.current!, (_, dt) => {
      if (!keys.born) return;
      const now = Date.now();
      if (!drag.current && speed.current) {
        go((at.current ?? now) - ((speed.current * dt * 1000) / PX) * 1000);
        speed.current *= Math.pow(0.996, dt * 1000);
        if (Math.abs(speed.current) < 0.02 || at.current === keys.born || at.current === null) speed.current = 0;
      }
      // Untouched, it goes back some seconds once, and returns.
      if (!touched.current && !still() && shown < DEMO[3]) {
        shown += dt;
        const [start, there, stay, end] = DEMO;
        const k = shown < there ? smooth((shown - start) / (there - start)) : shown < stay ? 1 : 1 - smooth((shown - stay) / (end - stay));
        go(now - Math.min(now - keys.born, BACK) * k);
      }
      const t = at.current ?? now;
      const past = at.current !== null;
      const db = keys.at(t);
      setView((v) => (Math.floor(v.t / 1000) === Math.floor(t / 1000) && v.past === past && v.db === db ? v : { t, past, db }));
      draw(t);
    });
    // Without motion the clock still goes: once a second.
    const second = setInterval(paint, 1000);
    return () => {
      stop();
      themed();
      clearInterval(second);
    };
  }, [keys, go]);

  /** The big digits and the tape go with the hand. */
  const hand = {
    onPointerDown: (e: PointerEvent<HTMLElement>) => {
      if (e.button) return;
      touched.current = true;
      speed.current = 0;
      drag.current = { x: e.clientX, t: at.current ?? Date.now(), lastX: e.clientX, lastT: e.timeStamp };
      e.currentTarget.setPointerCapture(e.pointerId);
    },
    onPointerMove: (e: PointerEvent<HTMLElement>) => {
      const d = drag.current;
      if (!d) return;
      speed.current = speed.current * 0.6 + ((e.clientX - d.lastX) / Math.max(1, e.timeStamp - d.lastT)) * 0.4;
      d.lastX = e.clientX;
      d.lastT = e.timeStamp;
      go(d.t - ((e.clientX - d.x) / PX) * 1000);
    },
    onPointerUp: () => {
      drag.current = null;
      if (Math.abs(speed.current) < 0.15 || still()) speed.current = 0;
    },
    onPointerCancel: () => {
      drag.current = null;
      speed.current = 0;
    },
  };

  const span = Math.max(0, Math.round((Date.now() - keys.born) / 1000));
  const copy = () => {
    touched.current = true;
    speed.current = 0;
    const now = Date.now();
    const t = at.current ?? now;
    setMade({ from: t, db: keys.at(t) });
    setCmd(`${Math.max(1, Math.round((now - t) / 1000))}s`);
  };

  return (
    <section ref={section} className="rd-second" aria-labelledby="redis-second">
      <div className={WRAP}>
        <h2 id="redis-second">Take a copy of</h2>
        <div className="rd-clock" data-past={view.past || undefined} {...hand}>
          <span aria-hidden>{view.t ? clock(view.t) : "00:00:00"}</span>
          {view.t > 0 && (
            <input
              type="range"
              className="sr-only"
              min={0}
              max={span}
              value={Math.min(span, Math.round((view.t - keys.born) / 1000))}
              aria-label="The second to copy"
              aria-valuetext={clock(view.t)}
              onChange={(e) => {
                touched.current = true;
                speed.current = 0;
                const s = Number(e.target.value);
                go(s >= span ? Date.now() : keys.born + s * 1000);
              }}
            />
          )}
        </div>
        <canvas ref={tape} aria-hidden className="rd-tape" {...hand} />
        <p className="rd-end">or any other second.</p>
        <div className="rd-two">
          <div>
            <p className="rd-cap">{view.past ? `Your data at ${clock(view.t)}` : "Your data now"}</p>
            <Then db={view.db} t={view.t} />
          </div>
          <div className="rd-copy">
            <button type="button" className="rd-big" onClick={copy}>
              {made ? "Copy another" : "Copy this second"}
            </button>
            {made && <Copy made={made} add={(presses, pressesEnd) => setMade({ ...made, db: { ...made.db, presses, pressesEnd } })} />}
          </div>
        </div>
        <p className="rd-cmd rd-bcmd">roll redis branch shop-cache shop-cache-dev --at {cmd}</p>
        <p className="rd-body">
          You get a second database with your data as it was then, from any second of the last seven days, or of the last thirty if you ask for that. Try things on it. The first one doesn't notice.
        </p>
        <p className="rd-body">A key with a lifetime still ends when it was going to, so one that ran out since isn't in the copy.</p>
      </div>
    </section>
  );
}
