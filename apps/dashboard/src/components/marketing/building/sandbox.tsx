import { useEffect, useRef, useState } from "react";
import type { Behaviour } from "@/lib/bot-motion";
import { ASLEEP_FREE_GB, SANDBOX_RATE } from "@/lib/marketing";
import { LiveBot } from "./live-bot";
import { play, still } from "./ticker";

const CREW: readonly { seed: string; color: "pink" | "green" | "sky"; work: Behaviour; place: string }[] = [
  { seed: "shape_crab_round", color: "pink", work: "editing", place: "ab-one" },
  { seed: "shape_sprout_dot", color: "green", work: "searching", place: "ab-two" },
  { seed: "shape_halo_dot", color: "sky", work: "running", place: "ab-three" },
];

/** The first floor: a sandbox with its light on a cord. Pull it and the bots sleep, and the price is nothing. */
export function Sandbox() {
  const room = useRef<HTMLElement>(null);
  const [on, setOn] = useState(true);
  const [pulls, setPulls] = useState(0);
  const used = useRef(false);
  const pull = () => {
    setPulls((n) => n + 1);
    setOn((v) => !v);
  };

  useEffect(() => {
    const el = room.current;
    if (!el) return;
    let left = 0;
    // The work's done after a while, and the light goes out by itself.
    return play(el, (_, dt) => {
      const r = el.getBoundingClientRect();
      if (used.current || still() || r.top > window.innerHeight * 0.35 || r.bottom < window.innerHeight * 0.5) left = 0;
      else left += dt;
      if (left < 6) return;
      left = 0;
      pull();
    });
  }, []);

  return (
    <section ref={room} className={`ab-room ab-box ${on ? "" : "ab-dark"}`} data-floor="1" aria-labelledby="agents-sandbox">
      <div aria-hidden className="ab-cone" />
      <div aria-hidden className="ab-bulb">
        <i />
      </div>
      <button
        key={pulls}
        type="button"
        className={`ab-cord ${pulls ? "ab-pull" : ""}`}
        aria-pressed={on}
        aria-label="Light in the sandbox"
        onClick={() => {
          used.current = true;
          pull();
        }}
      >
        <i />
      </button>
      <p className="ab-price">
        <b>{on ? `$${SANDBOX_RATE.running.price_usd.toFixed(4)}` : "$0"}</b>
        {on ? "an hour while it runs" : "while it sleeps"}
      </p>
      <div className="ab-pit">
        {CREW.map((b, i) => (
          <span key={b.seed} className={`ab-digger ${b.place}`} style={{ transitionDelay: `${i * 160}ms` }}>
            <LiveBot seed={b.seed} color={b.color} doing={on ? b.work : "asleep"} />
          </span>
        ))}
        <svg className="ab-castle" viewBox="0 0 300 220" aria-hidden>
          <path d="M20 220V70h16V54h16v16h16V54h16v16h16V54h16v16h12v60h52V34h14V18h14v16h14V18h14v16h14V18h14v202z" />
          <path className="ab-holes" d="M50 104h18v26H50zM88 104h18v26H88zM208 64h18v26h-18zM246 64h10v26h-10zM208 116h18v26h-18z" />
        </svg>
        <svg className="ab-sand" viewBox="0 0 1440 300" preserveAspectRatio="none" aria-hidden>
          <path d="M0 64C120 20 250 30 380 62s250 34 380 0 240-52 380-12 200 44 300 6V300H0z" />
        </svg>
        <svg className="ab-bucket" viewBox="0 0 120 130" aria-hidden>
          <path className="ab-bow" d="M18 40a42 40 0 0 1 84 0" />
          <path d="M12 40h96l-12 80a8 8 0 0 1-8 7H32a8 8 0 0 1-8-7z" />
        </svg>
        <div className="ab-plank">
          <h2 id="agents-sandbox">No computer to spare? Use one of ours.</h2>
        </div>
      </div>
      <p className="ab-b-say">
        That’s a sandbox with 2 vCPUs, 4 GB of RAM and 8 GB of disk. When its agents have nothing to do it goes to sleep, and it wakes when one is needed. Asleep it’s free, up to {ASLEEP_FREE_GB[0].gb} GB of disk on Free and{" "}
        {ASLEEP_FREE_GB[1].gb} GB on Pro.
      </p>
    </section>
  );
}
