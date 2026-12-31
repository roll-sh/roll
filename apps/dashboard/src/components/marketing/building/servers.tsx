import { useEffect, useRef, useState, type CSSProperties } from "react";
import { random } from "@/lib/portrait";
import type { Behaviour } from "@/lib/bot-motion";
import type { Head } from "./head";
import { LiveBot } from "./live-bot";
import { WALL } from "./palette";
import { fit, play, still } from "./ticker";

/** One job's checkpoints, and what the agent that keeps the files looks like at each. */
const CHECKPOINTS: readonly { time: string; label: string; doing: Behaviour }[] = [
  { time: "9:02", label: "Started on the cart", doing: "editing" },
  { time: "9:06", label: "Gift cards work", doing: "editing" },
  { time: "9:11", label: "The tests pass", doing: "done" },
  { time: "9:15", label: "Renamed the files", doing: "busy" },
  { time: "9:19", label: "Deleted two tests", doing: "busy" },
  { time: "9:24", label: "Now", doing: "blocked" },
];
const NOW = CHECKPOINTS.length - 1;
/** The last one before it went wrong. */
const GOOD = 2;

/** Where a file is in the rack: its slot and how far off it (`x` in widths), and its tilt. From 5.2 it's on the floor. */
type Slot = readonly [name: string, y: number, x?: number, tilt?: number];
const FILES: readonly (readonly (Slot | null)[])[] = [
  [["cart.ts", 0], ["cart.ts", 0], ["cart.ts", 0], ["cart-new.ts", 0, 0.02, -1.5], ["cart-new-2.ts", 0, 0.05, -4], ["cart-final-2.ts", 0.1, 0.1, -8]],
  [["total.ts", 1], ["total.ts", 1], ["total.ts", 1], ["totals-v2.ts", 1.04, -0.03, 2], ["totals-v2.ts", 1.1, -0.06, 4], ["totals-v2.ts", 1.25, -0.1, 9]],
  [null, ["gift-card.ts", 2], ["gift-card.ts", 2], ["gift.ts", 2], ["gift.ts", 2.1, 0.04, -3], ["gift.ts", 2.4, 0.16, -13]],
  [["cart.test.ts", 3], ["cart.test.ts", 3], ["cart.test.ts", 3], ["cart.test.ts", 3, 0.05, 2], ["cart.test.ts", 5.25, 0.5, 14], ["cart.test.ts", 5.25, 0.62, 17]],
  [["total.test.ts", 4], ["total.test.ts", 4], ["total.test.ts", 4], ["total.test.ts", 4, -0.04, -2], ["total.test.ts", 5.3, -0.28, -9], ["total.test.ts", 5.3, -0.34, -11]],
  [null, null, ["gift-card.test.ts", 5], ["gift.test.ts", 5], ["gift.test.ts", 5, 0.03, 1.5], ["gift.test.ts", 5.05, 0.12, 6]],
];

const rnd = random("racks");
const LIGHTS = Array.from({ length: 220 }, () => ({ pace: rnd(), phase: rnd() * 6 }));

/** The second floor: pull the lever back and the files are as they were at that checkpoint. */
export function Servers() {
  const room = useRef<HTMLElement>(null);
  const racks = useRef<HTMLCanvasElement>(null);
  const range = useRef<HTMLInputElement>(null);
  const rook = useRef<Head>(null);
  const used = useRef(false);
  const [at, setAt] = useState(NOW);
  const [back, setBack] = useState(false);
  const { time, label, doing } = CHECKPOINTS[at];

  const go = (to: number) => {
    setBack(to < at);
    setAt(to);
    if (to < at && to <= GOOD) rook.current?.nod();
  };
  const pull = (to: number) => {
    used.current = true;
    go(to);
  };
  const show = useRef(go);
  show.current = go;

  useEffect(() => {
    const el = room.current;
    const cv = racks.current;
    if (!el || !cv) return;
    let idle = 0;
    const timers: ReturnType<typeof setTimeout>[] = [];
    const stop = play(el, (now, dt) => {
      const w = cv.offsetWidth;
      const h = cv.offsetHeight;
      const c = fit(cv, w, h);
      if (!c) return;
      c.clearRect(0, 0, w, h);
      // A row of racks at the back with their little lights.
      const phone = w < 720;
      const rw = Math.min(150, w * 0.3);
      const top = h * (phone ? 0.44 : 0.1);
      // Beside the words, never under them.
      const n = phone ? Math.floor(w / (rw + 10)) + 1 : Math.floor((w * 0.46) / (rw + 10) + 0.35);
      let k = 0;
      for (let i = 0; i < n; i++) {
        const x = -rw * 0.35 + i * (rw + 10);
        c.fillStyle = "oklch(0.66 0.13 152)";
        c.fillRect(x, top, rw, h);
        for (let y = top + 14; y < h * 0.84; y += 26) {
          c.fillStyle = "oklch(0.6 0.12 152)";
          c.fillRect(x + 10, y, rw - 20, 18);
          const l = LIGHTS[k++ % LIGHTS.length];
          c.fillStyle = (still() ? l.pace > 0.4 : Math.sin((now / 1000) * (1 + l.pace * 3) + l.phase) > -0.2) ? "white" : "oklch(0.5 0.1 152)";
          c.fillRect(x + 18, y + 7, 5, 5);
          c.fillRect(x + 28, y + 7, 5, 5);
        }
      }
      // Cables under the ceiling.
      const sway = still() ? 0 : Math.sin(now / 1700) * 5;
      c.strokeStyle = WALL;
      c.lineWidth = 4;
      // On a phone the heading is right under them.
      const slack = phone ? 0.3 : 1;
      for (let i = 0; i < (phone ? 3 : 4); i++) {
        c.beginPath();
        c.moveTo(-10, 6 + i * 5);
        c.bezierCurveTo(w * 0.25, (36 + i * 22 + sway) * slack, w * 0.5, (36 + i * 16 - sway) * slack, w + 10, 4 + i * 6);
        c.stroke();
      }
      // Left alone, the lever shows once what it does.
      const r = range.current!.getBoundingClientRect();
      idle = !used.current && r.top < window.innerHeight - 40 && r.top > 200 ? idle + dt : 0;
      if (idle > 2.6 && !still()) {
        used.current = true;
        for (let to = NOW - 1; to >= GOOD; to--) timers.push(setTimeout(() => show.current(to), (NOW - 1 - to) * 560));
      }
    });
    return () => {
      stop();
      timers.forEach(clearTimeout);
    };
  }, []);

  return (
    <section ref={room} className="ab-room ab-servers" data-floor="2" data-good={at <= GOOD || undefined} aria-labelledby="agents-checkpoints">
      <canvas ref={racks} aria-hidden className="ab-racks" />
      <div aria-hidden className="ab-cabinet">
        {FILES.map((places, i) => {
          const slot = places[at];
          const [name, y, x = 0, tilt = 0] = slot ?? (places.find(Boolean) as Slot);
          return (
            <div
              key={i}
              className={`ab-unit ${slot ? "" : "ab-gone"} ${slot && at > GOOD ? "ab-bad" : ""}`}
              style={{ "--x": x, "--y": y, "--r": `${tilt}deg`, "--i": back ? i : 5 - i } as CSSProperties}
            >
              <i />
              <b>{name}</b>
              <s />
              <s />
              <s />
            </div>
          );
        })}
      </div>
      <span aria-hidden className="ab-tidier">
        <LiveBot seed="shape_rook_tall" color="red" doing={doing} head={rook} />
        <i className="ab-hand ab-a" />
        <i className="ab-hand ab-b" />
      </span>
      <div className="ab-s-words">
        <h2 id="agents-checkpoints">Go back to before it went wrong.</h2>
        <p>roll saves a checkpoint each time an agent finishes a turn. Pick one, and the files are as they were then. Your own git index isn’t touched.</p>
      </div>
      <div className="ab-lever">
        <p aria-hidden className="ab-when">
          <b>{time}</b> {label}
        </p>
        <input
          ref={range}
          type="range"
          min={0}
          max={NOW}
          step={1}
          value={at}
          aria-label="Checkpoint"
          aria-valuetext={`${time}, ${label}`}
          onChange={(e) => pull(Number(e.target.value))}
        />
        <div aria-hidden className="ab-stops">
          {CHECKPOINTS.map((c, i) => (
            <span key={c.time} className={i === at ? "ab-on" : undefined} onClick={() => pull(i)}>
              <b>{c.time}</b>
              {c.label}
            </span>
          ))}
        </div>
      </div>
    </section>
  );
}
