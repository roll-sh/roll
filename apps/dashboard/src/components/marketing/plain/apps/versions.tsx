import { useReducedMotion } from "@roll/brand";
import { Lock } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BOTS } from "../../bots";
import { useInView } from "../../in-view";
import { WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { useByItself } from "../../secrets-page/script";
import { SITES } from "./gelato";

const NEWEST = SITES.length - 1;

/** Every version of one website, one behind the other with the bot that put it online, and the one people see in front. */
export function Versions() {
  const scene = useRef<HTMLElement>(null);
  const inView = useInView(scene);
  const reduced = useReducedMotion();
  const [live, setLive] = useState(NEWEST);
  const [moved, setMoved] = useState(false);
  const put = (i: number) => {
    setLive(i);
    setMoved(true);
  };
  useByItself(scene, 3400, () => put(NEWEST - 1), undefined, 0.35);
  // Reduced motion shows the page once the mistake is undone.
  useEffect(() => {
    if (reduced) put(NEWEST - 1);
  }, [reduced]);

  return (
    <figure ref={scene} className={`${WRAP} pl-versions`}>
      <div role="group" aria-label="Versions of the website" className="pl-tabs">
        {SITES.map(({ bot, day, name }, i) => (
          <button key={bot} type="button" aria-pressed={i === live} onClick={() => put(i)} className={FOCUS}>
            <span>{day}</span>
            <b>{name}</b>
          </button>
        ))}
      </div>
      <div aria-hidden className="pl-pile">
        {SITES.map(({ bot, page }, i) => (
          <div key={bot} className="pl-version" data-live={i === live || undefined} data-newer={i > live || undefined} onClick={() => put(i)} style={{ "--back": Math.max(0, live - i), "--at": i } as CSSProperties}>
            <span className="pl-deployer">
              <BotAvatar owner="roll" handle={BOTS[bot].seed} avatar={{ kind: "generated", ...BOTS[bot] }} size={120} className="size-full" state="done" paused={!inView} look={i === live} />
            </span>
            <div className="pl-browser">
              <p><i /><i /><i /><span><Lock strokeWidth={2} />gelato.up.roll.site</span></p>
              {page}
            </div>
          </div>
        ))}
      </div>
      <figcaption aria-live="polite" className="pl-says">
        <b>{live === NEWEST ? "Rex’s sale is online." : `${SITES[live].name} is online${moved ? " again" : ""}.`}</b>{" "}
        {live === NEWEST ? "Pick one of the days before it." : "It didn’t have to be built again. roll keeps the last ten."}
      </figcaption>
    </figure>
  );
}
