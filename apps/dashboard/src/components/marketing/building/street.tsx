import { HorizonMark } from "@roll/brand";
import { useEffect, useReducer, useRef, useState } from "react";
import { random } from "@/lib/portrait";
import { Head } from "./head";
import { LiveBot } from "./live-bot";
import { HUE, oklch, SILL, WALL, YELLOW } from "./palette";
import { fit, lerp, paint, play, still } from "./ticker";
import { answersOf, ASKS, JOBS, Win, type Question } from "./window";

const COLS = 5;
const ROWS = 6;
/** Which windows ask, in this order. */
const QUESTIONS: readonly { cell: number; q: Question }[] = [
  { cell: 7, q: { ...ASKS[1], title: "Push this branch?", code: "bot/kit/booking-form", pick: undefined, next: "Pushing the branch", yes: ["Pushed."], no: ["Not pushed."] } },
  { cell: 18, q: { ...ASKS[0], title: "Try again with more memory?", code: "docker build --memory 4g .", next: "Building again", yes: ["Building."], no: ["Stopped."] } },
  { cell: 11, q: { ...ASKS[2], title: "Keep the old menu too?", code: undefined, pick: ["Keep it", "Remove it"], next: "Finishing the menu", yes: ["Kept."], no: ["Removed."] } },
];

function smallBuilding() {
  return Array.from({ length: COLS * ROWS }, (_, i) => {
    const win = new Win(random(`p${i}`), i * 5 + 2);
    const asks = QUESTIONS.find((x) => x.cell === i);
    const d = random(`pd${i}`)();
    if (asks) win.ask(asks.q);
    else if (d >= 0.24) win.job(JOBS[(i * 3 + 1) % JOBS.length]);
    else if (d >= 0.12) win.sleep();
    win.light = win.state === "sleep" || win.state === "empty" ? 0.1 : 1;
    win.alarm = asks ? 1 : 0;
    return win;
  });
}

/** The same building on a phone and across town at once: answering in your hand lights a window there. */
export function Street() {
  const section = useRef<HTMLElement>(null);
  const far = useRef<HTMLCanvasElement>(null);
  const hand = useRef<HTMLCanvasElement>(null);
  const bloom = useRef<Head>(null);
  const flashes = useRef(new Map<Win, number>());
  // Made in the browser: a head's first blink is a moment of its clock.
  const [wins, setWins] = useState<Win[]>([]);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [swapping, setSwapping] = useState(false);
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);

  useEffect(() => {
    const building = smallBuilding();
    setWins(building);
    const riders = [new Head("shape_soft_dot", "teal", "idle"), null, new Head("shape_rotor_round", "red", "asleep"), new Head("shape_bare_dot", "green", "reading")];
    const stop = play(section.current!, (now, dt) => {
      for (const w of building) w.step(now, dt);
      drawPhone(hand.current!, building, now);
      drawTown(far.current!, building, riders, flashes.current, now, dt);
    });
    return () => {
      stop();
      timers.current.forEach(clearTimeout);
    };
  }, []);

  const asking = QUESTIONS.map((x) => wins[x.cell]).filter((w) => w?.state === "ask");
  const [win] = asking;
  const waiting = wins.length ? asking.length : QUESTIONS.length;
  // Until the browser has the building, the first question is there as text.
  const q = win?.question ?? (wins.length ? null : QUESTIONS[0].q);

  const answer = (first: boolean) => {
    if (!win || swapping) return;
    win.answer(first);
    flashes.current.set(win, performance.now());
    const head = bloom.current;
    if (head) {
      head.gaze = { x: -0.95, y: -0.2 };
      head.nod();
    }
    setSwapping(true);
    timers.current.push(
      setTimeout(() => setSwapping(false), still() ? 0 : 420),
      setTimeout(() => head && (head.gaze = null), 1500),
    );
    paint();
  };
  // While the sheet goes down, it still says what was just answered.
  const shown = useRef(q);
  if (!swapping) shown.current = q;
  const sheet = shown.current;

  return (
    <section ref={section} className="ab-street" aria-labelledby="agents-phone">
      <canvas ref={far} aria-hidden className="ab-far" />
      <div className="ab-st-words">
        <h2 id="agents-phone">Answer from the bus.</h2>
        <p>Open roll in your phone’s browser and it’s the same building: the same agents, the same questions. They keep working on their own computers.</p>
      </div>
      <div className="ab-holder">
        <LiveBot className="ab-giant" seed="shape_bloom_tall" color="pink" look head={bloom} />
        <div className="ab-phone">
          <div className="ab-ph-top">
            <HorizonMark size={20} interactive={false} />
            <b>Agents</b>
            <span className={`ab-ph-n ${waiting ? "" : "ab-calm"}`}>{waiting ? `${waiting} waiting` : "All quiet"}</span>
          </div>
          <canvas ref={hand} aria-hidden className="ab-ph-front" />
          <div className={`ab-ph-ask ${swapping ? "ab-swap" : ""} ${sheet ? "" : "ab-calm"}`} aria-live="polite">
            {sheet ? (
              <>
                <p>
                  <b>{sheet.name}</b> {sheet.agent}
                </p>
                <h3>{sheet.title}</h3>
                {sheet.code && <code>{sheet.code}</code>}
                <div className="ab-yn">
                  {answersOf(sheet).map((a, i) => (
                    <button key={a} type="button" onClick={() => answer(i === 0)}>
                      {a}
                    </button>
                  ))}
                </div>
              </>
            ) : (
              <>
                <h3>That was all of them.</h3>
                <p>You can put your phone away.</p>
                <button
                  type="button"
                  onClick={() => {
                    for (const x of QUESTIONS) wins[x.cell].ask(x.q);
                    redraw();
                    paint();
                  }}
                >
                  Let them ask again
                </button>
              </>
            )}
          </div>
        </div>
        <i className="ab-palm ab-l" />
        <i className="ab-palm ab-r" />
      </div>
    </section>
  );
}

function drawPhone(cv: HTMLCanvasElement, wins: Win[], now: number) {
  const w = cv.offsetWidth;
  const h = cv.offsetHeight;
  const c = fit(cv, w, h);
  if (!c) return;
  const cw = (w - 12) / COLS;
  const rh = Math.max(cw * 1.02, h / ROWS);
  c.fillStyle = WALL;
  c.fillRect(0, 0, w, h);
  wins.forEach((k, i) => {
    const x = 10 + (i % COLS) * cw;
    const y = 9 + Math.floor(i / COLS) * rh;
    const ww = cw - 8;
    const hh = rh - 12;
    if (y > h) return;
    if (k.alarm > 0.02) {
      c.globalAlpha = k.alarm;
      c.fillStyle = YELLOW;
      c.fillRect(x - 2, y - 2, ww + 4, hh + 4);
      c.globalAlpha = 1;
    }
    k.draw(c, x, y, ww, hh, 0, now);
    c.fillStyle = SILL;
    c.fillRect(x - 2, y + hh + 1, ww + 4, 2);
  });
}

/** Across town: the skyline, the bus home, and the building with its windows as small squares. */
function drawTown(cv: HTMLCanvasElement, wins: Win[], riders: (Head | null)[], flashes: Map<Win, number>, now: number, dt: number) {
  const w = cv.offsetWidth;
  const h = cv.offsetHeight;
  const c = fit(cv, w, h);
  if (!c) return;
  const phone = w < 720;
  const ground = h * (phone ? 0.5 : 0.8);
  c.clearRect(0, 0, w, h);
  c.fillStyle = "oklch(0.27 0.13 266)";
  const rnd = random("town");
  for (let x = -20; x < w; ) {
    const bw = 50 + rnd() * 110;
    const bh = h * (0.08 + rnd() * 0.2);
    c.fillRect(x, ground - bh, bw - 5, h);
    x += bw;
  }
  c.fillStyle = "oklch(0.22 0.1 266)";
  c.fillRect(0, ground, w, h);

  const k = phone ? 0.55 : 1;
  const long = 268 * k;
  const by = ground + (phone ? 6 : 14);
  const bx = still() ? w * 0.24 : (((now / 1000) * 62 * k) % (w + long * 2.4)) - long;
  c.fillStyle = "oklch(0.963 0.017 282)";
  c.beginPath();
  c.roundRect(bx, by, long, 92 * k, 14 * k);
  c.fill();
  riders.forEach((rider, i) => {
    const x = bx + (16 + i * 62) * k;
    c.fillStyle = WALL;
    c.fillRect(x, by + 14 * k, 50 * k, 38 * k);
    if (!rider) return;
    c.save();
    c.beginPath();
    c.rect(x, by + 14 * k, 50 * k, 38 * k);
    c.clip();
    rider.step(now, dt);
    rider.draw(c, x + 25 * k, by + 40 * k, 40 * k);
    c.restore();
  });
  for (const x of [58, 210]) {
    for (const [r, color] of [[17, WALL], [6, "oklch(0.67 0.05 276)"]] as const) {
      c.fillStyle = color;
      c.beginPath();
      c.arc(bx + x * k, by + 92 * k, r * k, 0, Math.PI * 2);
      c.fill();
    }
  }

  const s = phone ? 13 : 26;
  const gap = phone ? 5 : 9;
  const wide = COLS * (s + gap) + gap;
  const left = phone ? 26 : Math.max(48, w * 0.07);
  const top = ground - ROWS * (s + gap) - gap;
  c.fillStyle = WALL;
  c.fillRect(left, top, wide, ground - top);
  c.fillRect(left, top - s * 1.6, wide * 0.36, s * 2);
  wins.forEach((win, i) => {
    const x = left + gap + (i % COLS) * (s + gap);
    const y = top + gap + Math.floor(i / COLS) * (s + gap);
    c.fillStyle = oklch(lerp(0.16, 0.5, win.light), lerp(0.02, 0.11, win.light), HUE[win.color][2]);
    c.fillRect(x, y, s, s);
    if (win.alarm > 0.02) {
      const kn = win.knock(now);
      const shake = kn.since < 0.25 && win.state === "ask" && !still() ? Math.sin(kn.since * 90) * 1.5 : 0;
      c.globalAlpha = win.alarm;
      c.fillStyle = YELLOW;
      c.fillRect(x - 2 + shake, y - 2, s + 4, s + 4);
      c.globalAlpha = 1;
    }
    const f = (now - (flashes.get(win) ?? -1e9)) / 900;
    if (f >= 1 || still()) return;
    c.globalAlpha = 1 - f;
    c.strokeStyle = "white";
    c.lineWidth = 2;
    c.strokeRect(x - 2 - f * 16, y - 2 - f * 16, s + 4 + f * 32, s + 4 + f * 32);
    c.globalAlpha = 1;
  });
}
