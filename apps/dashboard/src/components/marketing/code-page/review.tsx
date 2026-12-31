import { useEffect, useRef, useState } from "react";
import { Portrait } from "@/components/repo/avatar";
import type { Head } from "../building/head";
import { LiveBot } from "../building/live-bot";
import { clamp, paint, play, still } from "../building/ticker";
import { Clock } from "./clock";
import { CREW } from "./pusher";

type Side = "juno" | "ana";
interface Said {
  by: Side;
  text: string;
}
const TALK: readonly Said[] = [
  { by: "juno", text: "I only place the order when there is something to pay." },
  { by: "ana", text: "And when somebody has a 100% coupon?" },
  { by: "juno", text: "Then the total is 0. Nothing to pay!" },
  { by: "ana", text: "And no order. They never get their shoes." },
];
const PULL = "Pull the line to whoever you think is right.";
const NOT_YET = "Not yet. A person has to approve what a bot writes, and a bot never lands anything itself.";
const TOGETHER = "Comments from people, review apps, GitHub and roll’s own reviewer all sit on the same pull request.";

/** The line between them. */
interface Line {
  /** Where it is, -1 at Juno to 1 at Ana, and where it's going. */
  x: number;
  v: number;
  goal: number;
  y: number;
  vy: number;
  drag: { x: number; from: number } | null;
}

/** Juno, a bot, and Ana, a person, each pull at one line of a pull request until it's right and lands. */
export function Review() {
  const section = useRef<HTMLElement>(null);
  const rig = useRef<HTMLDivElement>(null);
  const beam = useRef<HTMLDivElement>(null);
  const ana = useRef<HTMLDivElement>(null);
  const juno = useRef<Head>(null);
  const [clock] = useState(() => new Clock());
  const line = useRef<Line>({ x: 0, v: 0, goal: 0, y: 0, vy: 0, drag: null });
  const [said, setSaid] = useState<Said | null>(null);
  const [rule, setRule] = useState(PULL);
  const [fixed, setFixed] = useState(false);
  const [oops, setOops] = useState(false);
  /** Whether the line is on its way down onto main. */
  const [landing, setLanding] = useState(false);
  /** Without motion it's all over: the line is fixed and approved. */
  const [settled, setSettled] = useState(false);
  /** The next thing they say, whether it plays by itself, and whether it's too late to pull. */
  const talk = useRef({ next: 0, alone: true, begun: false, busy: false });

  const say = (s: Said) => {
    setSaid(s);
    if (!line.current.drag) line.current.goal = s.by === "juno" ? -0.62 : 0.62;
  };
  const sayNext = () => {
    const t = talk.current;
    say(TALK[t.next]);
    t.next = Math.min(t.next + 1, TALK.length - 1);
  };

  /** Ana is right: Juno sees it, fixes the line, she approves it and lands it. */
  const fix = async () => {
    const t = talk.current;
    t.busy = true;
    if (t.next < TALK.length - 1) {
      // Pulled over before she had said why.
      say({ by: "ana", text: "Somebody with a 100% coupon pays 0. They never get their shoes." });
      await clock.wait(2.6);
    }
    setOops(true);
    setRule("");
    say({ by: "juno", text: "…Oh." });
    line.current.goal = 0.3;
    await clock.wait(1.6);
    setFixed(true);
    setOops(false);
    say({ by: "juno", text: "Fixed. It counts the things in the cart now." });
    await clock.wait(2.5);
    setRule(TOGETHER);
    say({ by: "ana", text: "Approved. I’ll land it." });
    line.current.goal = 0;
    await clock.wait(2.2);
    if (still()) return;
    setLanding(true);
    line.current.vy = -520;
    await clock.wait(4);
    // The next one comes from above, and waits for somebody to pull it.
    Object.assign(line.current, { y: -window.innerHeight, vy: 0, goal: 0 });
    setLanding(false);
    setFixed(false);
    setSaid(null);
    await clock.wait(1);
    setRule(PULL);
    Object.assign(t, { next: 0, busy: false });
  };
  const play1 = async () => {
    for (const _ of TALK) {
      sayNext();
      await clock.wait(3);
    }
    void fix();
  };
  const begin = useRef(play1);
  begin.current = play1;

  useEffect(() => {
    if (still()) {
      setFixed(true);
      setSaid({ by: "ana", text: "Approved. I’ll land it." });
      setRule(TOGETHER);
      talk.current.busy = true;
      setSettled(true);
    }
    let t = 0;
    return play(section.current!, (_, dt) => {
      const calm = still();
      const l = line.current;
      const r = section.current!.getBoundingClientRect();
      const s = talk.current;
      if (!calm) {
        clock.step(dt);
        t += dt;
        if (!s.begun && s.alone && r.top < window.innerHeight * 0.45 && r.bottom > window.innerHeight * 0.5) {
          s.begun = true;
          void begin.current();
        }
        if (!l.drag) {
          l.v += ((l.goal - l.x) * 46 - l.v * 9) * dt;
          l.x += l.v * dt;
        }
        const falls = beam.current!.dataset.landing !== undefined;
        if (falls) {
          l.vy += 2600 * dt;
          l.y = Math.min(l.y + l.vy * dt, r.height * 1.2);
        } else if (l.y || l.vy) {
          l.vy += (-l.y * 70 - l.vy * 13) * dt;
          l.y += l.vy * dt;
          if (Math.abs(l.y) < 0.3 && Math.abs(l.vy) < 4) l.y = l.vy = 0;
        }
      }
      // They pull a little all the time.
      const heave = l.drag || calm ? 0 : Math.sin(t * 5.2) * 0.028 + Math.sin(t * 11) * 0.008;
      const reach = r.width * (r.width < 700 ? 0.055 : 0.07);
      rig.current!.style.transform = `translateX(${((l.x + heave) * reach).toFixed(2)}px) rotate(${(l.x * 0.55).toFixed(3)}deg)`;
      beam.current!.style.transform = `translateY(${l.y.toFixed(1)}px)`;
      ana.current!.style.transform = calm ? "rotate(6deg)" : `translate(${(l.x * 3).toFixed(2)}%, ${(Math.sin(t * 2) * 0.6).toFixed(2)}%) rotate(${((l.x < 0 ? 5 : 10) - Math.sin(t * 5.2 + 1) * 1.2).toFixed(2)}deg)`;
      if (juno.current) juno.current.gaze = beam.current!.dataset.oops !== undefined ? { x: -0.5, y: 0.9 } : { x: 0.9, y: l.x > 0 ? 0.1 : 0.45 };
    });
  }, [clock]);
  useEffect(paint, [said, rule, fixed, oops, landing]);

  /** Somebody let go of it, this far over. */
  const decide = (x: number) => {
    clock.clear();
    if (x > 0.75) void fix();
    else if (x < -0.75) {
      say({ by: "juno", text: "Thank you! So can I land it?" });
      setRule(NOT_YET);
    } else {
      setRule(PULL);
      sayNext();
    }
  };
  const grab = () => {
    if (talk.current.busy) return false;
    talk.current.alone = false;
    clock.clear();
    return true;
  };
  const letGo = () => {
    const l = line.current;
    if (!l.drag) return;
    l.drag = null;
    l.goal = 0;
    decide(l.x);
  };

  return (
    <section ref={section} className="cd-review" aria-labelledby="code-review">
      <h2 id="code-review">Juno and Ana disagree about one line.</h2>
      <div className="cd-talk" aria-live="polite">
        {(["juno", "ana"] as const).map((side) => (
          <p key={side} data-by={side} data-on={said?.by === side || undefined}>
            {said?.by === side && <span key={said.text}>{said.text}</span>}
          </p>
        ))}
      </div>
      <div ref={rig} className="cd-rig" data-landing={landing || undefined}>
        <div className="cd-end cd-l" data-oops={oops || undefined}>
          <LiveBot seed={CREW.juno.seed} color={CREW.juno.color} doing={oops ? "blocked" : "idle"} head={juno} />
          <i />
          <i />
        </div>
        <div className="cd-end cd-r">
          <div ref={ana}>
            <Portrait name="Ana" className="size-full" />
          </div>
        </div>
        <div
          ref={beam}
          className="cd-beam"
          role="slider"
          tabIndex={settled ? -1 : 0}
          aria-disabled={settled || undefined}
          aria-label="Pull the line towards Juno or Ana, with the left and right arrows"
          aria-valuemin={-1}
          aria-valuemax={1}
          aria-valuenow={said ? (said.by === "juno" ? -1 : 1) : 0}
          aria-valuetext={said ? `${said.by === "juno" ? "Juno" : "Ana"}: ${said.text}` : "Between them"}
          data-landing={landing || undefined}
          data-oops={oops || undefined}
          onPointerDown={(e) => {
            if (e.button || !grab()) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            line.current.drag = { x: e.clientX, from: line.current.x };
          }}
          onPointerMove={(e) => {
            const l = line.current;
            if (!l.drag) return;
            const reach = section.current!.clientWidth * (section.current!.clientWidth < 700 ? 0.055 : 0.07);
            const x = l.drag.from + ((e.clientX - l.drag.x) / reach) * 0.62;
            // Past either end it gives way less.
            l.x = Math.abs(x) > 1 ? Math.sign(x) * (1 + (Math.abs(x) - 1) * 0.3) : x;
            l.v = 0;
            paint();
          }}
          onPointerUp={letGo}
          onPointerCancel={letGo}
          onKeyDown={(e) => {
            const d = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
            if (!d) return;
            e.preventDefault();
            if (!grab()) return;
            line.current.x = clamp(d * 0.8, -1, 1);
            decide(d);
          }}
        >
          <code>
            if (<em data-fixed={fixed || undefined} key={String(fixed)}>{fixed ? "cart.items.length" : "cart.total"}</em> &gt; 0) placeOrder(cart)
          </code>
        </div>
        <span className="cd-tag cd-l">
          Juno <i>bot</i>
        </span>
        <span className="cd-tag cd-r">Ana</span>
        {(["cd-l", "cd-l cd-in", "cd-r", "cd-r cd-in"] as const).map((c) => (
          <i key={c} aria-hidden className={`cd-hand ${c}`} />
        ))}
      </div>
      <p className="cd-rule">{rule}</p>
    </section>
  );
}
