import { useEffect, useRef, useState } from "react";
import { LiveBot } from "../../building/live-bot";
import { BOTS } from "../../bots";
import { still } from "../../building/ticker";
import { FOCUS } from "../../nav-panels";
import { useByItself, useOnScreen, useScript } from "../../secrets-page/script";
import { Part } from "../kit";

const MAY = ["Every model", "Only Claude", "Only GPT"];
const DAILY = [{ name: "1 million tokens", n: 1_000_000 }, { name: "5 million tokens", n: 5_000_000 }, { name: "As many as they like", n: Infinity }];
const UNTIL = ["Tonight", "In a week", "I say stop"];

type Phase = "new" | "out" | "torn";

/** A pass to the plans for somebody else: what they may use, how much a day and until when. Taking it back tears it. */
export function Pass() {
  const scene = useRef<HTMLDivElement>(null);
  const [name, setName] = useState("Zed");
  const [may, setMay] = useState(0);
  const [daily, setDaily] = useState(0);
  const [until, setUntil] = useState(1);
  const [phase, setPhase] = useState<Phase>("new");
  const [used, setUsed] = useState(0);
  const on = useOnScreen(scene);
  const script = useScript();
  const cap = DAILY[daily].n;
  const spent = used >= cap;
  const who = name.trim() || "Your guest";

  useEffect(() => {
    if (phase !== "out" || !on || spent) return;
    if (still()) return setUsed(Math.min(412_000, cap));
    const t = setInterval(() => setUsed((u) => Math.min(u + 21_300, cap)), 160);
    return () => clearInterval(t);
  }, [phase, on, spent, cap]);

  const give = () => {
    setUsed(0);
    setPhase("out");
  };
  useByItself(scene, 1500, () => script.start(async () => give()), () => script.stop());

  const doing = phase === "torn" ? "stopped" : phase === "new" ? "waiting" : spent ? "asleep" : "writing";
  const pick = (label: string, of: readonly string[], at: number, set: (i: number) => void) => (
    <div role="group" aria-label={label}>
      <span aria-hidden>{label}</span>
      {of.map((n, i) => <button key={n} type="button" aria-pressed={i === at} disabled={phase === "torn"} onClick={() => set(i)} className={FOCUS}>{n}</button>)}
    </div>
  );
  return (
    <Part title="Lend it for a week." lede="Make a pass for a friend, or for your other laptop. They don’t need a roll account, and they never see your passwords.">
      <div ref={scene} className="pl-gw-pass" data-phase={phase}>
        <div className="pl-gw-ticket">
          <label>
            <span>A pass for</span>
            <input value={name} onChange={(e) => setName(e.target.value)} maxLength={14} autoComplete="off" spellCheck={false} disabled={phase === "torn"} />
          </label>
          <div>
            {pick("May use", MAY, may, setMay)}
            {pick("Each day", DAILY.map((d) => d.name), daily, setDaily)}
            {pick("Until", UNTIL, until, setUntil)}
          </div>
        </div>
        <div className="pl-gw-stub">
          <LiveBot seed={BOTS.zed.seed} color={BOTS.zed.color} doing={doing} look={phase === "new"} />
          <p aria-live="polite">
            {phase === "new" ? `${who} has no pass yet` : phase === "torn" ? `${who}’s next request gets a no` : spent ? "That was it for today" : `${who} is at work`}
          </p>
          <strong>{used.toLocaleString("en-US")}<small>tokens today</small></strong>
          <button type="button" onClick={phase === "out" ? () => setPhase("torn") : give} className={FOCUS}>{phase === "new" ? "Hand it over" : phase === "out" ? "Take it back" : "Make a new one"}</button>
        </div>
      </div>
    </Part>
  );
}
