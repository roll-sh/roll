import { useReducedMotion } from "@roll/brand";
import { Check } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Portrait } from "@/components/repo/avatar";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Ending } from "../kit";
import { Town } from "./kino";

const PEOPLE = ["Ines", "Noor"] as const;
const FOLDS = [...Array(9).keys()];

/** The film behind a curtain that two people have to say yes to, and two bots who then get to pull it. */
export function Curtain() {
  const scene = useRef<HTMLDivElement>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [yes, setYes] = useState<readonly string[]>([]);
  const [open, setOpen] = useState(false);
  const all = yes.length === PEOPLE.length;

  const say = (who: string) => setYes((y) => (y.includes(who) ? y : [...y, who]));
  useByItself(
    scene,
    1300,
    () =>
      script.start(async (wait) => {
        say("Ines");
        await wait(1500);
        say("Noor");
      }),
    () => script.stop(),
    0.5,
  );
  useEffect(() => {
    if (!all) return setOpen(false);
    const t = setTimeout(() => setOpen(true), reduced ? 0 : 650);
    return () => clearTimeout(t);
  }, [all, reduced]);
  useEffect(() => {
    if (reduced) setYes(PEOPLE);
  }, [reduced]);

  return (
    <Ending title="It’s live when you say yes." lede="Name the people who have to look first. Until each of them has signed off, the change can’t land.">
      <div ref={scene} className="pl-pv-stage" data-open={open || undefined}>
        <div aria-hidden className="pl-pv-film">
          <b className="pl-pv-letters">CLAM</b>
          <LiveBot seed={BOTS.clam.seed} color={BOTS.clam.color} doing={open ? "done" : "asleep"} look={open} className="pl-pv-giant" />
          <Town />
        </div>
        {(["left", "right"] as const).map((side) => (
          <div key={side} aria-hidden className="pl-pv-drape" data-side={side}>
            <div>{FOLDS.map((i) => <i key={i} />)}</div>
            <span><LiveBot seed={BOTS[side === "left" ? "juno" : "otto"].seed} color={BOTS[side === "left" ? "juno" : "otto"].color} doing={all && !open ? "running" : open ? "done" : "idle"} look={!all} /></span>
          </div>
        ))}
        <div className="pl-pv-ask" data-open={open || undefined}>
          {open ? (
            <>
              <p role="status"><b>Both said yes.</b> The change can go out.</p>
              <button type="button" onClick={() => setYes([])} className={FOCUS}>Change one more thing</button>
            </>
          ) : (
            PEOPLE.map((who) => {
              const said = yes.includes(who);
              return (
                <button key={who} type="button" aria-pressed={said} onClick={() => say(who)} className={FOCUS}>
                  <Portrait name={who.toLowerCase()} size={36} />
                  <span><b>{who}</b><small>{said ? "Signed off" : "Has to look"}</small></span>
                  <em>{said ? <Check aria-hidden strokeWidth={2.5} /> : "Sign off"}</em>
                </button>
              );
            })
          )}
        </div>
      </div>
    </Ending>
  );
}
