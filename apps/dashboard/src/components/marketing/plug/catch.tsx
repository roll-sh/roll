import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import { clamp, paint, play, still } from "../building/ticker";
import { WRAP } from "../layout";

/** How long each key lasts, in ms: the next one is always shorter. */
const LIVES = [450, 400, 350, 320, 290, 260, 240, 220, 200, 180, 160, 140, 120, 100];
/** The whole width of the screen, in ms. */
const WIDE = 700;
const TICKS = [0, 100, 200, 300, 400, 500, 600];
/** Nobody pressed for this long. */
const GIVE_UP = 2600;
const START = "Press anywhere to start.";

/** A key with a lifetime, as big as the screen: press before it's gone. */
export function Catch({ off }: { off: boolean }) {
  const section = useRef<HTMLElement>(null);
  const slab = useRef<HTMLSpanElement>(null);
  const ghost = useRef<HTMLSpanElement>(null);
  const end = useRef<HTMLSpanElement>(null);
  const [level, setLevel] = useState(0);
  const [best, setBest] = useState(0);
  const [cmd, setCmd] = useState(`SET ticket valid PX ${LIVES[0]}`);
  const [tell, setTell] = useState(START);
  /** Where the visitor's press was, in ms. */
  const [cut, setCut] = useState<number | null>(null);
  const game = useRef({ state: "idle" as "idle" | "wait" | "soon" | "live" | "done", from: 0, life: LIVES[0], timer: undefined as ReturnType<typeof setTimeout> | undefined, shown: 0 });

  const bar = (el: HTMLElement | null, a: number, b: number) => {
    // The small red mark is where the key's time has got to.
    if (el && el === slab.current && end.current) end.current.style.transform = b > a ? `translateX(${(a / WIDE) * 100}%)` : "translateX(-101%)";
    if (el) el.style.transform = `translateX(${(a / WIDE) * 100}%) scaleX(${Math.max(0, (b - a) / WIDE)})`;
  };
  const rest = useCallback((life: number) => {
    bar(ghost.current, 0, life);
    bar(slab.current, 0, life);
  }, []);

  const done = useCallback((ms: number | null) => {
    const g = game.current;
    const { life } = g;
    clearTimeout(g.timer);
    g.state = "done";
    g.from = performance.now();
    const got = ms !== null && ms < life;
    bar(ghost.current, 0, life);
    bar(slab.current, got ? ms : 0, got ? life : 0);
    setCut(ms);
    setCmd(`SET ticket valid PX ${life}\nGET ticket ${got ? '"valid"' : "(nil)"}`);
    if (ms === null) return setTell("It came and went. Press to try again.");
    if (!got) return setTell(`Gone ${ms - life} ms before you got there. Press to try again.`);
    const next = LIVES[Math.min(LIVES.length - 1, LIVES.indexOf(life) + 1)];
    setBest(life);
    setTell(`Caught it with ${life - ms} ms to spare. The next one lasts ${next}. Press to go on.`);
    setLevel(LIVES.indexOf(next));
  }, []);

  /** The key is there. Without motion it stands still, then it's gone. */
  const appear = useCallback((now: number) => {
    const g = game.current;
    g.state = "live";
    g.from = now;
    rest(g.life);
    if (!still()) return;
    clearTimeout(g.timer);
    g.timer = setTimeout(() => {
      bar(slab.current, 0, 0);
      g.timer = setTimeout(() => g.state === "live" && done(null), GIVE_UP - g.life);
    }, g.life);
  }, [done, rest]);

  const arm = () => {
    const g = game.current;
    g.state = "wait";
    g.life = LIVES[level];
    setCut(null);
    bar(slab.current, 0, 0);
    bar(ghost.current, 0, 0);
    setCmd("");
    setTell("Wait for the light. Then press.");
    clearTimeout(g.timer);
    g.timer = setTimeout(() => {
      if (still()) return appear(performance.now());
      g.state = "soon";
    }, 1300 + Math.random() * 2100);
  };
  const press = (at: number) => {
    const g = game.current;
    if (g.state === "idle") return arm();
    if (g.state === "done") return performance.now() - g.from > 450 && arm();
    if (g.state === "live") return done(Math.max(1, Math.round(at - g.from)));
    clearTimeout(g.timer);
    g.state = "done";
    g.from = performance.now();
    setCmd("GET ticket (nil)");
    setTell("Too early, it wasn't there yet. Press to try again.");
  };

  useEffect(() => {
    const g = game.current;
    rest(LIVES[0]);
    const stop = play(section.current!, (now, dt) => {
      if (g.state === "soon") appear(now);
      else if (g.state === "live" && !still()) {
        const t = now - g.from;
        bar(slab.current, Math.min(t, g.life), g.life);
        if (t > GIVE_UP) done(null);
      } else if (g.state === "idle" && !still() && g.shown < 5.2) {
        // Untouched, it goes by once in slow motion.
        g.shown += dt;
        const gone = clamp((g.shown - 0.7) / 3.6, 0, 1);
        if (g.shown < 4.5) bar(slab.current, gone * g.life, g.life);
        else bar(slab.current, 0, g.life * (1 - Math.pow(1 - clamp((g.shown - 4.5) / 0.7, 0, 1), 3)));
      }
    });
    return () => {
      stop();
      clearTimeout(g.timer);
    };
  }, [appear, done, rest]);

  // The power's gone, and with it whatever was being caught.
  useEffect(() => {
    const g = game.current;
    if (!off || g.state === "idle") return;
    clearTimeout(g.timer);
    g.state = "idle";
    g.shown = 99;
    rest(LIVES[level]);
    setCut(null);
    setCmd(`SET ticket valid PX ${LIVES[level]}`);
    setTell(START);
    paint();
  }, [off, level, rest]);

  const at = Math.min(cut ?? 0, WIDE - 6) / WIDE;
  return (
    <>
      <section ref={section} className="rd-catch" aria-labelledby="redis-catch">
        <button
          type="button"
          className="rd-arena"
          aria-label="Start, then press again as soon as it lights up"
          onPointerDown={(e) => !e.button && press(e.timeStamp)}
          onKeyDown={(e) => {
            if ((e.key !== " " && e.key !== "Enter") || e.repeat) return;
            e.preventDefault();
            press(e.timeStamp);
          }}
          // A screen reader's click, which has no pointer or key before it.
          onClick={(e) => e.detail === 0 && press(performance.now())}
        />
        <span ref={slab} aria-hidden className="rd-slab" />
        <span ref={ghost} aria-hidden className="rd-slab rd-ghost" />
        <span ref={end} aria-hidden className="rd-until" />
        {cut !== null && (
          <span aria-hidden className="rd-cut" data-flip={at > 0.5 || undefined} style={{ "--at": at } as CSSProperties}>
            <b>you, {cut} ms</b>
          </span>
        )}
        <div className={`${WRAP} rd-over`}>
          <h2 id="redis-catch">
            This key lasts <span className="rd-ms">{LIVES[level]} ms.</span> Catch it.
          </h2>
          <div className="rd-feet">
            <p className="rd-cmd">{cmd}</p>
            <p className="rd-tell" role="status">
              {tell}
            </p>
          </div>
        </div>
        <div aria-hidden className="rd-rule">
          {TICKS.map((m) => (
            <span key={m} style={{ left: `${(m / WIDE) * 100}%` }}>
              {m ? `${m} ms` : "0"}
            </span>
          ))}
        </div>
      </section>
      <div className="rd-aside">
        <div className={WRAP}>
          <p>Give a key a lifetime, down to the millisecond, and it goes when its time is up. Login codes, locks and rate limits clean up after themselves.</p>
          {best > 0 && <p className="rd-small">Shortest you've caught: {best} ms</p>}
        </div>
      </div>
    </>
  );
}
