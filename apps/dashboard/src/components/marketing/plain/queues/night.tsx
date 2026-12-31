import { useRef, useState, type CSSProperties } from "react";
import { Link } from "@/components/link";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { useScript } from "../../secrets-page/script";
import { Ending, QUIET } from "../kit";

const BEDS = [BOTS.juno, BOTS.bit, BOTS.rex, BOTS.otto, BOTS.zed, BOTS.clam];

/** The page's end: everything done and everybody asleep, until there's one more. */
export function Night() {
  const [up, setUp] = useState(-1);
  const next = useRef(1);
  const script = useScript();
  const more = () => {
    const i = next.current;
    next.current = (i + 2) % BEDS.length;
    script.start(async (wait) => {
      setUp(i);
      await wait(3200);
      setUp(-1);
    });
  };
  return (
    <Ending
      title={"All done. Everyone’s\u00a0asleep."}
      lede={<>A queue forgets a job once it’s done. To keep what happened and read it again, you want a <Link href="/products/streams" className="text-fg underline decoration-subtle underline-offset-4 hover:decoration-fg">stream</Link>.</>}
    >
      <div className="pl-qu-night">
        <button type="button" onClick={more} className={QUIET}>One more job</button>
        <ul aria-hidden>
          {BEDS.map((bot, i) => (
            <li key={bot.name} data-up={i === up || undefined} style={{ "--i": i } as CSSProperties}>
              {i === up && <b>I’ve got it</b>}
              <LiveBot seed={bot.seed} color={bot.color} doing={i === up ? "done" : "asleep"} />
              {i !== up && <span>z</span>}
            </li>
          ))}
        </ul>
      </div>
    </Ending>
  );
}
