import { useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { Braces } from "lucide-react";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part, QUIET } from "../kit";
import { ClaudeLogo, GeminiLogo, GrokLogo, KimiLogo, OpenAILogo, OpenCodeLogo, type Provider } from "./marks";

/** `roll connect` sets the first three up (crates/roll-cli/src/connect.rs). */
const TOOLS: readonly Provider[] = [
  { name: "Claude Code", Mark: ClaudeLogo },
  { name: "Codex", Mark: OpenAILogo },
  { name: "opencode", Mark: OpenCodeLogo },
  { name: "Your code", Mark: Braces },
];
const MODELS: readonly Provider[] = [
  { name: "Claude", Mark: ClaudeLogo },
  { name: "GPT", Mark: OpenAILogo },
  { name: "Gemini", Mark: GeminiLogo },
  { name: "Grok", Mark: GrokLogo },
  { name: "Kimi", Mark: KimiLogo },
];
/** What the button goes through: never the same tool or model twice in a row. */
const MIXES = [[1, 0], [2, 2], [0, 3], [3, 1], [1, 4], [0, 1], [2, 3], [3, 2]] as const;

/** Which tool asks and which model answers: two reels, and every pair works. */
export function Mix() {
  const scene = useRef<HTMLDivElement>(null);
  const [tool, setTool] = useState(0);
  const [model, setModel] = useState(1);
  const turn = useRef(0);
  const script = useScript();
  const mix = () => {
    const [t, m] = MIXES[turn.current++ % MIXES.length];
    setTool(t);
    setModel(m);
  };
  useByItself(scene, 1300, () => {
    script.start(async (wait) => {
      mix();
      await wait(2400);
      mix();
    });
  }, () => script.stop());

  return (
    <Part at="middle" title="Any tool, with any model." lede="Keep the coding agent you like and let another model answer it. The gateway translates between them.">
      <div ref={scene} className="pl-gw-mix">
        <div className="pl-gw-reels">
          <Reel label="Who asks" of={TOOLS} at={tool} pick={setTool} />
          <Reel label="Who answers" of={MODELS} at={model} pick={setModel} />
        </div>
        <div className="pl-gw-mixed">
          <p aria-live="polite"><b>{TOOLS[tool].name} asks, {MODELS[model].name} answers.</b></p>
          <button type="button" onClick={mix} className={QUIET}>Mix them</button>
        </div>
        <div className="pl-gw-connect">
          {tool === 3 ? (
            <p><code>https://acme-x7k2.gateway.roll.sh/v1</code> Your own address and a key is all your code needs. It takes what Anthropic’s and OpenAI’s clients send.</p>
          ) : (
            <p><code>roll connect</code> Asks for your key, then sets up Claude Code, Codex and opencode on this computer. <code>roll connect --undo</code> puts them back.</p>
          )}
          <p>With a plan, other tools’ requests go out the way the provider’s own app sends them, from the computer your gateway runs on. Check that your plan allows it.</p>
        </div>
      </div>
    </Part>
  );
}

function Reel({ label, of, at, pick }: { label: string; of: readonly Provider[]; at: number; pick: (i: number) => void }) {
  const reel = useRef<HTMLDivElement>(null);
  const move = (e: KeyboardEvent) => {
    const to = at + (e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0);
    if (to === at) return;
    e.preventDefault();
    if (!of[to]) return;
    pick(to);
    reel.current?.querySelectorAll("button")[to]?.focus({ preventScroll: true });
  };
  return (
    <div ref={reel} role="radiogroup" aria-label={label} onKeyDown={move} className="pl-gw-reel">
      <div style={{ "--at": at } as CSSProperties}>
        {of.map(({ name, Mark }, i) => (
          <button key={name} type="button" role="radio" aria-checked={i === at} tabIndex={i === at ? 0 : -1} data-far={Math.min(2, Math.abs(i - at))} onClick={() => pick(i)} className={FOCUS}>
            <Mark aria-hidden /><span>{name}</span>
          </button>
        ))}
      </div>
    </div>
  );
}
