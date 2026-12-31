import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { play, still } from "../building/ticker";
import { Clock } from "./clock";

/** The commands and what each prints (crates/roll-cli/src/code/checkout.rs). */
const STEPS = [
  { command: "roll clone acme/web && cd web", says: "✓ cloned acme/web into web (main @ 3f2c1ab)" },
  { command: 'roll commit -m "Fix typo"', says: "✓ committed 8d04e6b on main · 1 file changed" },
  { command: "roll push", says: "✓ landed cs_4be2a91c07d3 (8d04e6b) on main · generation 214" },
] as const;

/** The last word: roll's commands are git's, and the full stop lands like a commit does. */
export function StillGit() {
  const section = useRef<HTMLElement>(null);
  const run = useRef<HTMLButtonElement>(null);
  const [clock] = useState(() => new Clock());
  /** How many commands ran, and whether the last one has answered. */
  const [ran, setRan] = useState({ steps: 0, answered: true });
  /** Counts the full stop's landings. */
  const [stop, setStop] = useState(0);
  const use = useRef({ mine: false, busy: false, seen: false, idle: 0 });
  const over = ran.steps === STEPS.length && ran.answered;

  const step = async (focus: boolean) => {
    if (use.current.busy) return;
    if (over) return setRan({ steps: 0, answered: true });
    use.current.busy = true;
    const steps = ran.steps + 1;
    setRan({ steps, answered: false });
    if (!still()) await clock.wait(0.3);
    setRan({ steps, answered: true });
    if (steps === STEPS.length) setStop((n) => n + 1);
    use.current.busy = false;
    if (focus) requestAnimationFrame(() => run.current?.focus({ preventScroll: true }));
  };
  const next = useRef(step);
  next.current = step;
  const done = useRef(over);
  done.current = over;

  useEffect(() => {
    if (still()) setRan({ steps: STEPS.length, answered: true });
    return play(section.current!, (_, dt) => {
      if (still()) return;
      clock.step(dt);
      const u = use.current;
      const r = section.current!.getBoundingClientRect();
      if (r.top > window.innerHeight * 0.55 || r.bottom < window.innerHeight * 0.4) return;
      if (!u.seen) setStop(1);
      u.seen = true;
      // Nobody ran them: they go through once by themselves.
      if (u.mine || done.current || (u.idle += dt) < 2) return;
      u.idle = 0.6;
      if (!u.busy) void next.current(false);
    });
  }, [clock]);

  return (
    <section ref={section} className="cd-last" aria-labelledby="code-git">
      <div className="cd-wrap">
        <h2 id="code-git">
          It’s still git<span className="sr-only">.</span>
          <i key={stop} aria-hidden data-lands={stop > 0 || undefined} />
        </h2>
        <div className="cd-last-row">
          <div className="cd-term" aria-live="polite">
            {STEPS.slice(0, ran.steps).map((s, i) => (
              <div key={s.command}>
                <p>$ {s.command}</p>
                {(i < ran.steps - 1 || ran.answered) && <p className="cd-out">{s.says}</p>}
              </div>
            ))}
            {ran.answered && (
              <p>
                {over ? "" : "$ "}
                <button
                  ref={run}
                  type="button"
                  aria-label={over ? undefined : `Run ${STEPS[ran.steps].command}`}
                  onClick={(e) => {
                    use.current.mine = true;
                    void step(e.detail === 0);
                  }}
                >
                  {over ? "Run them again" : STEPS[ran.steps].command}
                </button>
              </p>
            )}
          </div>
          <div className="cd-start">
            <p>Clone, commit and push like you do now. Agents can also work through roll’s MCP tools without cloning the repo.</p>
            <Link href="/dashboard/code" className="cd-big">
              Get started
            </Link>
          </div>
        </div>
      </div>
    </section>
  );
}
