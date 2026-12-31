import { useReducedMotion } from "@roll/brand";
import { Globe, KeyRound, Rocket, ScrollText, Trash2, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { LEVELS, type Level } from "@/lib/access-level";
import { BOTS, type Bot } from "../../bots";
import { WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Door, type Stand } from "./door";

type Does = "read" | "write" | "deploy" | "reveal" | "delete";
const DOORS: readonly { does: Does; name: string; bot: Bot; icon: LucideIcon }[] = [
  { does: "read", name: "Read the logs", bot: BOTS.otto, icon: ScrollText },
  { does: "write", name: "Add a domain", bot: BOTS.bit, icon: Globe },
  { does: "deploy", name: "Put it online", bot: BOTS.juno, icon: Rocket },
  { does: "reveal", name: "Open the secrets", bot: BOTS.zed, icon: KeyRound },
  { does: "delete", name: "Delete the database", bot: BOTS.rex, icon: Trash2 },
];

/** What each level makes of each thing (docs/permissions.md). */
export const standOf = (level: Level, does: Does): Stand => {
  if (level === "full" || does === "read") return "open";
  if (level === "read-only") return "shut";
  return does === "write" ? "open" : "ask";
};

const SAYS: Record<Stand, string> = { open: "open", ask: "asks you first", shut: "shut" };

/** A corridor of things an agent might do. How far it's let in opens the doors, or keeps them shut. */
export function Corridor() {
  const scene = useRef<HTMLElement>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [level, setLevel] = useState<Level>("read-only");
  const [once, setOnce] = useState<Does | null>(null);

  useByItself(
    scene,
    1300,
    () =>
      script.start(async (wait) => {
        setLevel("agent");
        await wait(2600);
        setOnce("deploy");
        await wait(2800);
        setOnce(null);
      }),
    () => script.stop(),
    0.35,
  );
  useEffect(() => {
    if (reduced) setLevel("agent");
  }, [reduced]);
  useEffect(() => {
    if (!once) return;
    const t = setTimeout(() => setOnce(null), 2800);
    return () => clearTimeout(t);
  }, [once]);

  return (
    <figure ref={scene} className="pl-ac-corridor">
      <div role="radiogroup" aria-label="How far agents get" className="pl-ac-levels">
        {[...LEVELS].reverse().map(({ id, name }) => (
          <label key={id}>
            <input
              type="radio"
              name="level"
              checked={id === level}
              onChange={() => {
                setOnce(null);
                setLevel(id);
              }}
            />
            <span>{name}</span>
          </label>
        ))}
      </div>
      <p aria-live="polite" className="pl-ac-says">
        {LEVELS.find((l) => l.id === level)!.says}
        {level === "agent" && <span> Open a door for one of them.</span>}
      </p>
      <div className={`${WRAP} pl-ac-doors`}>
        {DOORS.map(({ does, name, bot, icon: Icon }) => {
          const asks = standOf(level, does) === "ask";
          const stand = once === does && asks ? "open" : standOf(level, does);
          return (
            <button key={does} type="button" disabled={!asks} aria-label={`${name}: ${once === does && asks ? "open, this once" : SAYS[stand]}`} onClick={() => setOnce(does)} className={FOCUS}>
              <span className="pl-ac-sign">{name}</span>
              <Door bot={bot} stand={stand} room={<Icon strokeWidth={1.25} />} asks="May I?" />
            </button>
          );
        })}
      </div>
    </figure>
  );
}
