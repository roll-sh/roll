import { useEffect, useRef, useState } from "react";
import { KeyRound } from "lucide-react";
import { LiveBot } from "../../building/live-bot";
import { paint, play, still } from "../../building/ticker";
import { BOTS } from "../../bots";
import { WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { useByItself } from "../../secrets-page/script";
import { MAIN } from "../kit";
import { Battery } from "./battery";
import { PROVIDERS, type Provider } from "./marks";
import { Supply, type State } from "./supply";

const { claude, chatgpt, copilot } = PROVIDERS;
const PLANS: readonly (Provider & { left: number })[] = [
  { ...claude, left: 0.36 },
  { ...chatgpt, left: 0.9 },
  { ...copilot, left: 1 },
  { name: "API key", Mark: KeyRound, left: Infinity },
];
const CREW = [BOTS.juno, BOTS.rex, BOTS.bit];
const JOB = 0.55;

const says = (state: State, left: number) => {
  if (state === "paused") return "Paused";
  if (state === "resting") return "Resting until its limit resets";
  if (left === Infinity) return state === "used" ? "In use, paid by use" : "Paid by use, never runs out";
  return `${state === "used" ? "In use" : "Ready"}, ${Math.round(left * 100)}% left`;
};

/** Plans standing side by side, the bots on the one they work off. When it's empty they hop to the next. */
export function Plans() {
  const scene = useRef<HTMLDivElement>(null);
  const seats = useRef<(HTMLSpanElement | null)[]>([]);
  const [supply] = useState(() => new Supply(PLANS.map((p) => p.left)));
  const [, draw] = useState("");
  const seen = () => {
    const s = supply;
    draw([s.at, s.work > 0, ...s.plans.map((p, i) => `${s.state(i)}${p.endless ? "" : Math.round(p.left * 100)}`)].join());
  };

  useEffect(() => play(scene.current!, (_, dt) => {
    if (still()) return;
    supply.step(dt);
    seen();
  }), []);
  // Without motion a job is done as soon as it's given, and a plan's rest is over by the next one.
  const settle = () => {
    for (let i = 0; i < 200 && supply.work > 0; i++) supply.step(0.05);
    seen();
    paint();
  };
  const give = () => {
    if (still()) for (let i = 0; i < 2; i++) supply.step(20);
    supply.give(JOB);
    if (still()) settle();
    else seen();
  };
  useByItself(scene, 1300, give, undefined, 0.4);
  useEffect(() => {
    if (still() && supply.at === 0) give();
  }, []);

  const { at } = supply;
  const seat = useRef(0);
  const back = useRef(false);
  if (at >= 0 && at !== seat.current) {
    back.current = at < seat.current;
    seat.current = at;
  }
  // Whoever is nearest to the next one goes first.
  const turn = (i: number) => (back.current ? i : CREW.length - 1 - i);
  const first = useRef(true);
  useEffect(() => {
    if (first.current) first.current = false;
    else if (!still()) seats.current.forEach((el, i) => el?.animate?.([{ translate: "0 0" }, { translate: "0 -2.75rem", easing: "cubic-bezier(0.5, 0, 0.9, 0.6)" }, { translate: "0 0" }], { duration: 560, delay: turn(i) * 90, easing: "cubic-bezier(0.2, 0.7, 0.4, 1)" }));
  }, [seat.current]);

  const busy = supply.work > 0;
  const doing = at < 0 ? "asleep" : busy ? "writing" : "idle";
  return (
    <div ref={scene} className="pl-gw-scene">
      <div className={WRAP}>
        <div className="pl-gw-plans" style={{ "--at": seat.current } as React.CSSProperties}>
          <div aria-hidden className="pl-gw-crew">
            {CREW.map((bot, i) => (
              <span key={bot.name} style={{ "--i": i, "--d": turn(i) } as React.CSSProperties}>
                <span ref={(el) => void (seats.current[i] = el)}><LiveBot seed={bot.seed} color={bot.color} doing={doing} look={doing === "idle"} /></span>
              </span>
            ))}
          </div>
          <ul aria-label="Your plans, in the order they’re used">
            {PLANS.map(({ name, Mark }, i) => {
              const { left } = supply.plans[i];
              const state = supply.state(i);
              return (
                <li key={name} data-state={state}>
                  <button type="button" aria-label={state === "paused" ? `Use ${name} again` : `Pause ${name}`} onClick={() => (supply.pause(i), seen(), still() && settle())} className={FOCUS}>
                    <Battery Mark={Mark} name={name} left={Math.min(1, left)} state={state} />
                  </button>
                  <p>{says(state, left)}</p>
                </li>
              );
            })}
          </ul>
        </div>
        <div className="pl-gw-tools">
          <button type="button" onClick={give} className={MAIN}>Give them a big job</button>
          <p>{at < 0 ? "Nothing left to work on. Tap one to put it back." : "Tap a battery to pause it. The bots go on with the next."}</p>
          <p aria-live="polite" className="sr-only">{at < 0 ? "The bots have nothing to work on." : `The bots work on ${PLANS[at].name}.`}</p>
        </div>
      </div>
    </div>
  );
}
