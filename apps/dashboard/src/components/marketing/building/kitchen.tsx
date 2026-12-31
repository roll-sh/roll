import { CornerDownLeft } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Head } from "./head";
import { LiveBot } from "./live-bot";
import { play, pointer, still } from "./ticker";

const STEPS = [
  { command: "roll agent login", says: [{ text: "signed in; this machine is laptop", tone: "" }] },
  {
    command: "roll agent up",
    says: [
      { text: "providers: claude, codex", tone: "ab-ok" },
      { text: "connected to roll.sh: 1 machine online", tone: "ab-accent" },
    ],
  },
];
interface Line {
  text: string;
  tone?: string;
  command?: boolean;
}

/** The third floor: a laptop on a table, two commands, and two agents that turn up behind it. */
export function Kitchen() {
  const room = useRef<HTMLElement>(null);
  const laptop = useRef<HTMLDivElement>(null);
  const lamp = useRef<SVGSVGElement>(null);
  const hands = useRef<(SVGPathElement | null)[]>([]);
  const nova = useRef<Head>(null);
  const otto = useRef<Head>(null);
  const [typed, setTyped] = useState("");
  const [lines, setLines] = useState<Line[]>([]);
  const [step, setStep] = useState(0);
  const [running, setRunning] = useState(false);
  const [down, setDown] = useState(false);
  const [here, setHere] = useState(false);
  /** What a frame or a timer reads: whether it's busy or was ever pressed, and the timers' stop. */
  const now = useRef({ busy: false, used: false, step: 0, alive: false });

  const wait = (ms: number) => new Promise<boolean>((ok) => setTimeout(() => ok(now.current.alive), still() ? 0 : ms));
  const type = async (text: string) => {
    if (still()) return setTyped(text);
    for (let i = 1; i <= text.length; i++) {
      setTyped(text.slice(0, i));
      if (!(await wait(34))) return;
    }
  };

  const press = async () => {
    const s = now.current;
    if (s.busy) return;
    s.busy = true;
    setDown(true);
    setTimeout(() => setDown(false), 160);
    if (s.step >= STEPS.length) {
      setStep((s.step = 0));
      setLines([]);
      setHere(false);
      await type(STEPS[0].command);
      s.busy = false;
      return;
    }
    const { command, says } = STEPS[s.step];
    setLines((l) => [...l, { text: command, command: true }]);
    setTyped("");
    setRunning(true);
    for (const line of says) {
      if (!(await wait(430))) return;
      setLines((l) => [...l, line]);
      if (line.text.startsWith("providers")) {
        setHere(true);
        setTimeout(() => {
          nova.current?.nod();
          otto.current?.nod();
        }, 700);
      }
    }
    if (!(await wait(350))) return;
    setRunning(false);
    setStep(++s.step);
    if (s.step < STEPS.length) await type(STEPS[s.step].command);
    s.busy = false;
  };
  const enter = useRef(press);
  enter.current = press;

  useEffect(() => {
    const s = now.current;
    const el = room.current;
    if (!el) return;
    s.alive = true;
    if (still()) {
      // Without motion both commands have already run.
      setLines(STEPS.flatMap(({ command, says }) => [{ text: command, command: true }, ...says]));
      setStep((s.step = STEPS.length));
      setHere(true);
    } else {
      s.busy = true;
      void type(STEPS[0].command).then(() => {
        s.busy = false;
      });
    }
    let angle = 0;
    let swing = 0;
    let idle = 0;
    const stop = play(el, (t, dt) => {
      // The lamp hangs from its cord and gives way to the pointer.
      const cord = lamp.current;
      if (cord && !still()) {
        const r = cord.getBoundingClientRect();
        if (pointer.x !== null && pointer.y !== null && t - pointer.moved < 90) {
          const dx = pointer.x - r.left - r.width / 2;
          const near = 130 - Math.hypot(dx, pointer.y - r.top - r.height * 0.8);
          if (near > 0) swing += (Math.sign(-dx) || 1) * near * 0.02;
        }
        swing += (-angle * 7 - swing * 0.7) * dt;
        angle += swing * dt;
        if (Math.abs(angle) < 0.02 && Math.abs(swing) < 0.02) swing += Math.sin(t / 900) * 0.004;
        cord.style.transform = `rotate(${(angle * 12).toFixed(2)}deg)`;
      }
      // The clock tells the visitor's own time.
      const d = new Date();
      const turns = [(d.getHours() % 12) * 30 + d.getMinutes() / 2, d.getMinutes() * 6 + d.getSeconds() / 10, d.getSeconds() * 6];
      turns.forEach((deg, i) => hands.current[i]?.setAttribute("transform", `rotate(${deg} 50 50)`));
      // Nobody pressed it: it goes through once by itself.
      const r = laptop.current!.getBoundingClientRect();
      const looking = r.top < window.innerHeight * 0.62 && r.bottom > window.innerHeight * 0.3;
      idle = looking ? idle + dt : 0;
      if (!s.used && !s.busy && s.step < STEPS.length && idle > 3.4) {
        idle = 0;
        void enter.current();
      }
    });
    // Enter works from anywhere while the laptop is in front of you and nothing else has the focus.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Enter" || e.target !== document.body) return;
      const r = laptop.current!.getBoundingClientRect();
      if (r.top > window.innerHeight * 0.8 || r.bottom < 0) return;
      s.used = true;
      void enter.current();
    };
    document.addEventListener("keydown", onKey);
    return () => {
      s.alive = false;
      stop();
      document.removeEventListener("keydown", onKey);
    };
  }, []);

  return (
    <section ref={room} className="ab-room ab-kitchen" data-floor="3" data-here={here || undefined} aria-labelledby="agents-connect">
      <svg ref={lamp} className="ab-lamp" viewBox="0 0 200 420" aria-hidden>
        <path d="M100 0V250" />
        <path className="ab-shade" d="M30 330a70 80 0 0 1 140 0z" />
        <circle cx="100" cy="338" r="17" />
      </svg>
      <h2 id="agents-connect">Connect a computer in two commands.</h2>
      <div className="ab-nightpane" aria-hidden>
        <i />
      </div>
      <svg className="ab-clock" viewBox="0 0 100 100" aria-hidden>
        <circle cx="50" cy="50" r="46" />
        {["M50 50V27", "M50 50V15", "M50 58V17"].map((d, i) => (
          <path
            key={d}
            d={d}
            className={i === 2 ? "ab-seconds" : undefined}
            ref={(el) => {
              hands.current[i] = el;
            }}
          />
        ))}
      </svg>
      <p className="ab-note">Your agents use the logins you already have. Those logins stay on this laptop.</p>
      <div className="ab-table-top">
        <div className="ab-behind">
          <span className="ab-sitter ab-l">
            <LiveBot seed="shape_screen_dot" color="blue" look={here} head={nova} />
          </span>
          <span className="ab-sitter ab-r">
            <LiveBot seed="shape_jelly_round" color="teal" look={here} head={otto} />
          </span>
        </div>
        <div ref={laptop} className="ab-laptop">
          <div className="ab-screen">
            <ul className="ab-term" aria-live="polite">
              {lines.map((l, i) => (
                <li key={i} className={l.tone} data-cmd={l.command || undefined}>
                  {l.text}
                </li>
              ))}
            </ul>
            <p className={`ab-prompt ${running ? "ab-off" : ""}`}>
              <span>{typed}</span>
              <i className="ab-caret" />
            </p>
          </div>
          <div className="ab-deck">
            <button
              type="button"
              className={`ab-enter ${down ? "ab-down" : ""}`}
              onClick={() => {
                now.current.used = true;
                void press();
              }}
            >
              {step >= STEPS.length ? "Again" : "Enter"}
              <CornerDownLeft className="size-5" strokeWidth={2} aria-hidden />
            </button>
          </div>
        </div>
        <svg className="ab-mug" viewBox="0 0 120 150" aria-hidden>
          <path className="ab-steam" d="M40 48q-10-12 0-24t0-22" />
          <path className="ab-steam ab-b" d="M62 48q-10-12 0-24t0-22" />
          <path d="M14 62h72v64a18 18 0 0 1-18 18H32a18 18 0 0 1-18-18z" />
          <path className="ab-ear" d="M86 78h8a16 16 0 0 1 0 34h-8" />
        </svg>
        <span className="ab-tag ab-l">Claude Code</span>
        <span className="ab-tag ab-r">Codex</span>
      </div>
    </section>
  );
}
