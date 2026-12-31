import { useState } from "react";
import { LiveBot } from "../../building/live-bot";
import { BOTS } from "../../bots";
import { FOCUS } from "../../nav-panels";
import { Ending } from "../kit";
import { Battery } from "./battery";
import { PROVIDERS } from "./marks";

type Id = keyof typeof PROVIDERS;
const IDS = Object.keys(PROVIDERS) as Id[];
const CREW = [BOTS.juno, BOTS.rex, BOTS.bit, BOTS.zed, BOTS.otto, BOTS.clam];
const COUNT = ["", "One plan", "Two plans", "Three plans", "Four plans", "Five plans", "Six plans", "Seven plans", "Eight plans", "All nine"];

/** The last word: the plans somebody has, lined up along the bottom with a bot on each. */
export function Yours() {
  const [mine, setMine] = useState<readonly Id[]>(["claude", "chatgpt"]);
  const flip = (id: Id) => setMine((was) => (was.includes(id) ? was.filter((x) => x !== id) : [...was, id]));
  return (
    <Ending
      title="Which ones do you have?"
      lede={mine.length ? `${COUNT[mine.length]}, behind one address for all your agents.` : "Pick one, and somebody gets to work."}
      above={
        <>
          <div role="group" aria-label="Your plans" className="pl-gw-have">
            {IDS.map((id) => {
              const { name, Mark } = PROVIDERS[id];
              return <button key={id} type="button" aria-pressed={mine.includes(id)} onClick={() => flip(id)} className={`pl-logo ${FOCUS}`}><Mark aria-hidden /><span>{name}</span></button>;
            })}
          </div>
          <p className="pl-gw-where">Your gateway runs on a small sandbox roll rents for you, or on a computer of yours. Your sign-ins stay there. No plan? API keys work too.</p>
        </>
      }
    >
      <ul aria-hidden className="pl-gw-yours" data-many={mine.length > 4 || undefined}>
        {mine.map((id, i) => {
          const bot = CREW[i];
          return (
            <li key={id}>
              {bot && <LiveBot seed={bot.seed} color={bot.color} look />}
              <Battery {...PROVIDERS[id]} left={1} state="used" />
            </li>
          );
        })}
      </ul>
    </Ending>
  );
}
