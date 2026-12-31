import { useEffect, useReducer, useRef, useState, type PointerEvent } from "react";
import type { Behaviour } from "@/lib/bot-motion";
import { play, clamp, kick, paint, still } from "./ticker";
import type { Head } from "./head";
import { LiveBot } from "./live-bot";
import { Log } from "./log";

/** Two parts of Nova's job, and what whoever gets one does with it. */
const PARTS = [
  { name: "Write the tests", log: ["Reading gift-card.ts", "Editing gift-card.test.ts", "$ pnpm test gift-card", "6 passed"], done: "The tests pass", back: "The tests are back" },
  { name: "Write the help page", log: ["Reading gift-card.ts", "Editing docs/gift-cards.md", "Adding an example"], done: "The page is written", back: "The help page is back" },
];
const LINE_MS = 780;
type Floor = 1 | 2 | 3;

interface Part {
  i: number;
  /** On Nova's desk still to go, in the car, on another's desk, or back on Nova's. */
  at: "todo" | "car" | "desk" | "back";
  floor: Floor;
  done: boolean;
  x: number | null;
  y: number;
  riding: boolean;
}

/** The lift's own state, moved by the frames: React renders it when `changed` says so. */
class Lift {
  parts: Part[] = PARTS.map((_, i) => ({ i, at: "todo", floor: 3, done: false, x: null, y: 0, riding: false }));
  /** Whether whoever sits there has begun, by floor. */
  begun: Partial<Record<Floor, boolean>> = {};
  y = 0;
  speed = 0;
  floor: Floor = 3;
  goal: Floor = 3;
  moving = false;
  held = false;
  touched = false;
  idle = 0;
  private timers: ReturnType<typeof setTimeout>[] = [];

  constructor(private readonly changed: () => void) {}

  get load() {
    return this.parts.find((p) => p.at === "car") ?? null;
  }
  at(floor: Floor) {
    return this.parts.find((p) => p.at === "desk" && p.floor === floor) ?? null;
  }
  get finished() {
    return this.parts.every((p) => p.at === "back");
  }

  send(floor: Floor) {
    this.goal = floor;
    this.moving = true;
    this.changed();
  }
  arrive() {
    this.moving = false;
    this.floor = this.goal;
    this.idle = 0;
    const { load, floor } = this;
    if (load && !load.done && floor !== 3 && !this.at(floor)) {
      Object.assign(load, { at: "desk", floor });
      this.begun[floor] = false;
      this.later(500, () => (this.begun[floor] = true));
      this.later(500 + (PARTS[load.i].log.length + 1) * LINE_MS, () => (load.done = true));
    } else if (load?.done && floor === 3) load.at = "back";
    this.changed();
  }
  /** The car makes the boring trips by itself: it takes a part in, and fetches what's done. */
  decide() {
    if (this.held || this.moving) return;
    const { load, idle, floor } = this;
    if (load) {
      if (load.done && floor !== 3) this.send(3);
      return;
    }
    const ready = this.parts.find((p) => p.at === "desk" && p.done);
    const next = this.parts.find((p) => p.at === "todo");
    const take = (p: Part) => {
      p.at = "car";
      this.idle = 0;
      this.changed();
    };
    if (ready) {
      if (floor !== ready.floor) idle > 0.6 && this.send(ready.floor);
      else if (idle > 0.5) take(ready);
    } else if (next && floor === 3) idle > 0.7 && take(next);
    else if (next && idle > 0.9) this.send(3);
  }
  stop() {
    this.timers.forEach(clearTimeout);
  }
  private later(ms: number, run: () => void) {
    this.timers.push(
      setTimeout(() => {
        run();
        this.changed();
        paint();
      }, still() ? 0 : ms),
    );
  }
}

const clampFloor = (n: number) => clamp(n, 1, 3) as Floor;

/** You run the lift: two parts of a job go down to other agents, and the results come back. */
export function Handover() {
  // A new one starts it over.
  const [round, again] = useReducer((n: number) => n + 1, 0);
  return <Ride key={round} again={again} touched={round > 0} />;
}

function Ride({ again, touched }: { again: () => void; touched: boolean }) {
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [lift] = useState(() => {
    const l = new Lift(redraw);
    l.touched = touched;
    return l;
  });
  const stage = useRef<HTMLDivElement>(null);
  const well = useRef<HTMLDivElement>(null);
  const car = useRef<HTMLDivElement>(null);
  const rope = useRef<HTMLElement>(null);
  const offices = useRef<Partial<Record<Floor, HTMLDivElement | null>>>({});
  const parcels = useRef<(HTMLDivElement | null)[]>([]);
  const nova = useRef<Head>(null);
  const otto = useRef<Head>(null);
  const bit = useRef<Head>(null);
  const grip = useRef(0);

  /** The car's top when it stands at a floor. */
  const stopAt = (f: Floor) => {
    const o = offices.current[f]!;
    return o.offsetTop + o.offsetHeight - car.current!.offsetHeight - 8 - well.current!.offsetTop;
  };

  useEffect(() => {
    const el = stage.current;
    if (!el) return;
    let first = true;
    /** Where a parcel should be. */
    const place = (p: Part): [number, number] => {
      const e = parcels.current[p.i]!;
      if (p.at === "car") return [well.current!.offsetLeft + car.current!.offsetLeft + (car.current!.offsetWidth - e.offsetWidth) / 2, well.current!.offsetTop + lift.y + car.current!.offsetHeight - e.offsetHeight - 12];
      const o = offices.current[p.at === "desk" ? p.floor : 3]!;
      const desk = o.querySelector<HTMLElement>(".ab-desk")!;
      const x = o.offsetLeft + Math.min(desk.offsetWidth * (p.at === "desk" ? 0.8 : 0.82) - e.offsetWidth / 2, desk.offsetWidth - e.offsetWidth - 10);
      const y = o.offsetTop + desk.offsetTop - e.offsetHeight;
      if (p.at === "desk") return [x, y];
      // On Nova's desk they lie on each other: the next to go on top, and the last back on top.
      const under = lift.parts.filter((q) => (q.at === "todo" || q.at === "back") && (p.at === "todo" ? q.i > p.i : q.i < p.i));
      return [x, y - under.reduce((sum, q) => sum + parcels.current[q.i]!.offsetHeight + 3, 0)];
    };
    const stop = play(el, (_, dt) => {
      const calm = still();
      if (first) lift.y = stopAt(3);
      first = false;
      if (!lift.held) {
        const g = stopAt(lift.goal);
        if (calm) {
          lift.y = g;
          lift.speed = 0;
        } else {
          lift.speed += clamp(26 * (g - lift.y) - 11 * lift.speed, -4200, 4200) * dt;
          lift.y += lift.speed * dt;
        }
        if (lift.moving && Math.abs(g - lift.y) < 1.5 && Math.abs(lift.speed) < 25) lift.arrive();
      }
      lift.idle += calm ? 0.4 : dt;
      const r = el.getBoundingClientRect();
      const seen = r.top < window.innerHeight * 0.45 && r.bottom > window.innerHeight * 0.5;
      if (seen || lift.touched) lift.decide();
      if (seen && !lift.touched && !calm && lift.load && !lift.load.done && !lift.moving && lift.idle > 4.5) lift.send(lift.at(2) ? 1 : 2);
      car.current!.style.transform = `translateY(${lift.y.toFixed(1)}px)`;
      rope.current!.style.height = `${lift.y}px`;
      const down = clamp((lift.y - stopAt(3)) / (stopAt(1) - stopAt(3)), 0, 1);
      if (otto.current) otto.current.gaze = lift.moving && !lift.at(2) ? { x: -0.8, y: down * 2 - 1 } : null;
      if (bit.current) bit.current.gaze = lift.moving && !lift.at(1) ? { x: 0.8, y: down - 1 } : null;
      for (const p of lift.parts) {
        const [x, y] = place(p);
        if (p.x === null || calm) Object.assign(p, { x, y, riding: p.at === "car" });
        const k = 1 - Math.exp(-dt * (p.riding && p.at === "car" ? 60 : 9));
        const off = x - p.x!;
        p.x! += off * k;
        p.y += (y - p.y) * k;
        p.riding = p.at === "car" && (p.riding || Math.abs(off) < 3);
        parcels.current[p.i]!.style.transform = `translate(${p.x!.toFixed(1)}px, ${p.y.toFixed(1)}px) rotate(${clamp((x - p.x!) * 0.02, -6, 6).toFixed(2)}deg)`;
      }
    });
    // Without motion there are no frames of its own, but the car still has trips to make.
    const beat = setInterval(() => still() && kick(), 300);
    return () => {
      stop();
      clearInterval(beat);
      lift.stop();
    };
  }, [lift]);

  const back = lift.parts.filter((p) => p.at === "back").length;
  useEffect(() => {
    if (back) nova.current?.nod();
  }, [back]);

  const send = (floor: Floor) => {
    lift.touched = true;
    lift.send(floor);
  };
  const drop = () => {
    if (!lift.held) return;
    lift.held = false;
    lift.send(([1, 2, 3] as const).reduce((a, b) => (Math.abs(stopAt(b) - lift.y) < Math.abs(stopAt(a) - lift.y) ? b : a)));
  };
  const doing = (f: Floor): Behaviour => {
    const p = lift.at(f);
    return !p ? "idle" : p.done ? "done" : lift.begun[f] ? "editing" : "reading";
  };
  const other = (floor: 1 | 2, name: string, agent: string, bot: React.ReactNode) => {
    const part = lift.at(floor);
    return (
      <div
        className={`ab-office ab-o${floor}`}
        ref={(el) => {
          offices.current[floor] = el;
        }}
      >
        <p className="ab-who">
          <b>{name}</b> {agent}
        </p>
        {part && lift.begun[floor] && <Log key={part.i} className="ab-log" lines={PARTS[part.i].log} gap={LINE_MS} />}
        {bot}
        <i className="ab-desk" />
        {!part && lift.parts.some((p) => p.at === "todo" || (p.at === "car" && !p.done)) && (
          <button type="button" className="ab-send" disabled={!lift.load || lift.load.done} onClick={() => send(floor)}>
            Send it here
          </button>
        )}
      </div>
    );
  };

  return (
    <section className="ab-handover" aria-labelledby="agents-handover">
      <div ref={stage} className="ab-hs">
        <div className="ab-q ab-say-1">
          <h2 id="agents-handover">They hand each other work.</h2>
        </div>
        <div className="ab-q ab-say-2">
          <p>An agent can give part of its job to another one on the same computer, even a different kind. The result comes back to the one that asked, and you see both the whole time.</p>
        </div>
        <div className="ab-q ab-say-3">
          <p className="ab-done-line" aria-live="polite">
            {lift.finished ? "Both parts are back, and Nova puts them together." : "Nova’s two jobs go in the lift. Drag it down, or press a button."}
          </p>
          {lift.finished && (
            <button type="button" className="ab-again" onClick={again}>
              Do it again
            </button>
          )}
        </div>
        <div
          className="ab-office ab-o3"
          ref={(el) => {
            offices.current[3] = el;
          }}
        >
          <p className="ab-who">
            <b>Nova</b> Claude Code
          </p>
          <ul className="ab-log">
            <li>Adding gift cards to the shop</li>
            {lift.parts.filter((p) => p.at === "back").map((p) => <li key={p.i}>{PARTS[p.i].back}</li>)}
          </ul>
          <LiveBot seed="shape_screen_dot" color="blue" doing={lift.finished ? "done" : "writing"} head={nova} />
          <i className="ab-desk" />
        </div>
        {other(2, "Otto", "Codex", <LiveBot seed="shape_jelly_round" color="red" doing={doing(2)} head={otto} />)}
        {other(1, "Bit", "Claude Code", <LiveBot seed="shape_pixel_round" color="lime" doing={doing(1)} head={bit} />)}
        <div ref={well} className="ab-well">
          <i ref={rope} className="ab-rope" />
          <div
            ref={car}
            tabIndex={0}
            role="slider"
            aria-orientation="vertical"
            aria-label="The lift. The up and down arrows move it."
            aria-valuemin={1}
            aria-valuemax={3}
            aria-valuenow={lift.goal}
            aria-valuetext={`Floor ${lift.goal}`}
            className={`ab-lift ${lift.held ? "ab-held" : ""} ${lift.moving || lift.held ? "" : "ab-open"}`}
            onKeyDown={(e) => {
              const d = { ArrowUp: 1, ArrowDown: -1 }[e.key];
              if (!d) return;
              e.preventDefault();
              send(clampFloor(lift.goal + d));
            }}
            onPointerDown={(e: PointerEvent<HTMLDivElement>) => {
              e.currentTarget.setPointerCapture(e.pointerId);
              Object.assign(lift, { touched: true, held: true, moving: false });
              grip.current = e.clientY - lift.y;
              redraw();
            }}
            onPointerMove={(e) => {
              if (!lift.held) return;
              lift.speed = 0;
              lift.y = clamp(e.clientY - grip.current, stopAt(3), stopAt(1));
              paint();
            }}
            onPointerUp={drop}
            onPointerCancel={drop}
          >
            <i />
            <i />
          </div>
        </div>
        {lift.parts.map((p) => (
          <div
            key={p.i}
            className={`ab-part ${p.done ? "ab-isdone" : ""}`}
            ref={(el) => {
              parcels.current[p.i] = el;
            }}
          >
            <b>{p.done ? PARTS[p.i].done : PARTS[p.i].name}</b>
            <span>for gift cards</span>
          </div>
        ))}
      </div>
    </section>
  );
}
