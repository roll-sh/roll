import { useReducedMotion } from "@roll/brand";
import { useRef, useState } from "react";
import type { Glyph } from "@/components/agents/brand-icons";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { BOTS, type Bot } from "../../bots";
import { WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Ending } from "../kit";
import { Door } from "./door";

const AGENTS: readonly { name: string; logo: Glyph; bot: Bot }[] = [
  { name: "Claude Code", logo: ClaudeLogo, bot: BOTS.clam },
  { name: "Cursor", logo: CursorLogo, bot: BOTS.bit },
  { name: "Codex", logo: OpenAILogo, bot: BOTS.otto },
];

/** Three agents in three doors, each a click from being shut out. */
export function Goodbye() {
  const scene = useRef<HTMLDivElement>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [out, setOut] = useState<readonly string[]>([]);
  const turn = (name: string) => setOut((o) => (o.includes(name) ? o.filter((n) => n !== name) : [...o, name]));
  useByItself(scene, 1500, () => script.start(async () => setOut(["Cursor"])), undefined, 0.5);

  return (
    <Ending title="Shut the door any time." lede="Remove an agent and its very next request is turned away. What it did stays in your log.">
      <div ref={scene} className={`${WRAP} pl-ac-last`}>
        {AGENTS.map(({ name, logo: Logo, bot }) => {
          const gone = out.includes(name);
          return (
            <div key={name} data-gone={(gone && !reduced) || undefined}>
              <Door bot={bot} stand={gone ? "shut" : "open"} plate={<Logo />} />
              <p><Logo />{name}</p>
              <button type="button" aria-label={gone ? `Reconnect ${name}` : `Remove ${name}`} onClick={() => turn(name)} className={FOCUS}>{gone ? "Reconnect" : "Remove"}</button>
            </div>
          );
        })}
      </div>
    </Ending>
  );
}
