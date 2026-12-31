import { Check } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { still } from "../../building/ticker";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part } from "../kit";

const TRIES = [BOTS.otto, BOTS.clam, BOTS.zed];
const SHELF = TRIES.length;
/** What the parcel is up to: with bot `at` (or on the shelf), and what came of it. */
type Phase = "trying" | "failed" | "aside" | "fixed" | "again" | "done";
const SAYS: Record<Phase, string> = {
  trying: "Trying",
  failed: "Couldn’t do it",
  aside: "Put aside",
  fixed: "Fixed. Send it again.",
  again: "Trying again",
  done: "Done",
};

/** One parcel the bots' code can't read, tried three times and then put aside, while the others go on. */
export function Aside() {
  const scene = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState(0);
  const [phase, setPhase] = useState<Phase>("trying");
  const [others, setOthers] = useState(0);
  const script = useScript();

  const run = () => {
    setAt(0);
    setPhase("trying");
    setOthers(0);
    script.start(async (wait) => {
      const meanwhile = async (ms: number) => {
        for (let t = 0; t < ms; t += 180) {
          await wait(180);
          setOthers((n) => n + 1);
        }
      };
      for (let i = 0; i < TRIES.length; i++) {
        setAt(i);
        setPhase("trying");
        await meanwhile(1080);
        setPhase("failed");
        await meanwhile(720);
      }
      setAt(SHELF);
      setPhase("aside");
    });
  };
  const again = () => {
    setPhase("again");
    setAt(1);
    script.start(async (wait) => {
      await wait(1300);
      setPhase("done");
    });
  };
  useByItself(scene, 900, run, undefined, 0.5);
  // Where nothing plays by itself, it has been tried and put aside already.
  useEffect(() => {
    if (!still()) return;
    setAt(SHELF);
    setPhase("aside");
    setOthers(30);
  }, []);

  const code = phase === "fixed" || phase === "again" || phase === "done";
  const [label, act] = phase === "aside" ? ["Fix the code", () => setPhase("fixed")] as const : phase === "fixed" ? ["Send it again", again] as const : ["Start over", run] as const;
  return (
    <Part
      title="One bad parcel doesn’t hold up the rest."
      lede="You say how often a job may be tried, and where it goes after that. The others carry on, and you look at it when you have time."
      aside={<p className="pl-qu-others"><b className="tabular-nums">{others}</b><span>others done meanwhile</span></p>}
    >
      <div ref={scene}>
        <div className="pl-qu-tries" data-phase={phase} style={{ "--at": at } as CSSProperties}>
          <div className="pl-qu-bad" data-away={phase === "done" || undefined}>
            <div>
              <span>Socks for</span>
              <b>Łódź</b>
            </div>
            {phase === "done" && <Check aria-hidden strokeWidth={2.5} />}
          </div>
          <ul aria-hidden>
            {TRIES.map((bot, i) => {
              const here = i === at;
              return (
                <li key={bot.name} data-shakes={(here && phase === "failed") || undefined}>
                  <LiveBot seed={bot.seed} color={bot.color} doing={!here ? "idle" : phase === "failed" ? "failed" : phase === "done" ? "done" : "reading"} />
                </li>
              );
            })}
            <li className="pl-qu-shelf"><span>orders.failed</span></li>
          </ul>
        </div>
        <div className="pl-qu-fix">
          <div>
            <p className="pl-qu-says" aria-live="polite">
              <b>{SAYS[phase]}</b> <span>{at < SHELF && phase !== "again" && phase !== "done" ? `Try ${at + 1} of 3` : phase === "aside" ? "after 3 tries" : ""}</span>
            </p>
            <button type="button" onClick={act} className={MAIN} disabled={phase === "again"}>{label}</button>
            <p className="pl-qu-ran"><code>{phase === "again" || phase === "done" ? "roll queues replay orders.failed" : ""}</code></p>
          </div>
          <pre aria-label="The bots’ code">
            <span>{"function city(label) {"}</span>
            <span data-old={code || undefined} data-wrong={!code || undefined}>{"  return label.match(/[A-Za-z]+$/)[0];"}</span>
            {code && <span data-new>{"  return label.match(/\\p{L}+$/u)[0];"}</span>}
            <span>{"}"}</span>
          </pre>
        </div>
      </div>
    </Part>
  );
}
