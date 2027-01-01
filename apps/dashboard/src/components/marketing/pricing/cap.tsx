import { useEffect, useRef, useState, type CSSProperties } from "react";
import { PLANS, type Plan } from "@/lib/plans";
import { CAP_FACTS, money, mostOn } from "@/lib/pricing";
import { BOTS } from "../bots";
import { LiveBot } from "../building/live-bot";
import { clamp, paint, play, still } from "../building/ticker";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";

const PAID = PLANS.filter((p) => p.usd);
/** Caps to pick, as times the plan's price; the second is what a plan starts with. */
const TIMES = [0, 2, 5];
/** Seconds a busy month takes, and how long the bot sleeps at the cap before the next one starts. */
const RUN = 7;
const SLEEPS = 3.2;

/** A month that would cost too much, and a wall it can't get past. */
export function Cap() {
  const [plan, setPlan] = useState<Plan>(PAID[0]);
  const [times, setTimes] = useState(TIMES[1]);
  const cap = plan.usd * times;
  const most = mostOn(plan, cap);
  // The track is as long as the largest cap to pick, so a dollar is as wide whatever is picked.
  const share = most / mostOn(plan, plan.usd * TIMES[TIMES.length - 1]);
  const paid = plan.usd / most;
  const track = useRef<HTMLDivElement>(null);
  const [asleep, setAsleep] = useState(true);

  useEffect(() => {
    const el = track.current!;
    let t = 0;
    let was = true;
    const stop = play(el, (_, dt) => {
      t = still() ? RUN : (t + dt) % (RUN + SLEEPS);
      const now = t >= RUN;
      el.style.setProperty("--far", clamp(t / RUN, 0, 1).toFixed(4));
      if (now !== was) setAsleep(now);
      was = now;
    });
    paint();
    return stop;
  }, [plan, times]);

  return (
    <section id="cap" className="scroll-mt-16 overflow-hidden border-t border-line">
      <div className={`${WRAP} py-20 sm:py-28`}>
        <div className="flex flex-col gap-8 lg:flex-row lg:items-end lg:justify-between">
          <h2 className={`${H2} max-w-[20ch]`}>{plan.name} can’t cost you more than {money(most)} a month.</h2>
          <div className="flex flex-wrap gap-x-6 gap-y-3">
            <div role="group" aria-label="Plan" className="ps-pick">
              {PAID.map((p) => <button key={p.id} type="button" aria-pressed={p === plan} onClick={() => setPlan(p)} className={FOCUS}>{p.name}</button>)}
            </div>
            <div role="group" aria-label="Spend cap" className="ps-pick">
              {TIMES.map((x) => <button key={x} type="button" aria-pressed={x === times} onClick={() => setTimes(x)} className={FOCUS}>{money(plan.usd * x)} cap</button>)}
            </div>
          </div>
        </div>
        <div ref={track} aria-hidden className="ps-track" style={{ "--far": 1, "--share": share, "--paid": paid } as CSSProperties}>
          <div className="ps-lane">
            <span className="ps-fill" />
            <span className="ps-runner">
              <LiveBot seed={BOTS.rex.seed} color={BOTS.rex.color} doing={asleep ? "asleep" : "editing"} />
              {asleep && <i>z</i>}
            </span>
            <span className="ps-wall" />
          </div>
          <p className="ps-legs">
            <span>{money(plan.usd)} plan</span>
            {cap > 0 && <span>{money(cap)} more</span>}
          </p>
        </div>
        <dl className="ps-facts">
          {CAP_FACTS.map((f) => <div key={f.title}><dt>{f.title}</dt><dd>{f.body}</dd></div>)}
        </dl>
      </div>
    </section>
  );
}
