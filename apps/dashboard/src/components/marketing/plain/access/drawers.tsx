import { useReducedMotion } from "@roll/brand";
import { Check, Copy } from "lucide-react";
import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { copyPlain } from "@/lib/copy-plain";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { NAMES, toolsFor } from "./tools";

const WISHES = ["Make me a Redis", "Why is my app failing?", "Go back to the last version", "Who came to my website?", "Invite a friend"];
/** docs/mcp.md: the address every client gets, and the command that writes it into the ones on this computer. */
const ADDRESS = "https://api.roll.sh/v1/mcp?tools=search";
const INSTALL = "roll mcp install";

function Copyable({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <div className="pl-ac-line">
      <p>{label}</p>
      <button type="button" aria-label={`Copy ${text}`} onClick={() => void copyPlain(text).then(() => setCopied(true))} className={FOCUS}>
        <code>{text}</code>
        {copied ? <Check aria-hidden strokeWidth={2} /> : <Copy aria-hidden strokeWidth={1.75} />}
      </button>
      <span role="status" className="sr-only">{copied ? "Copied" : ""}</span>
    </div>
  );
}

/** Everything roll can do, a drawer each, and the few that open for what somebody asks. */
export function Drawers() {
  const scene = useRef<HTMLDivElement>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [wish, setWish] = useState("");
  const open = useMemo(() => toolsFor(wish), [wish]);

  const type = (say: string) =>
    script.start(async (wait) => {
      for (let i = 1; i <= say.length; i++) {
        setWish(say.slice(0, i));
        await wait(34);
      }
    });
  useByItself(scene, 900, () => type(WISHES[0]), () => script.stop(), 0.4);
  useEffect(() => {
    if (reduced) setWish(WISHES[0]);
  }, [reduced]);

  return (
    <Part title="Say it in your own words." lede="Your agent finds the right tool among everything roll can do, and leaves the other drawers shut.">
      <div ref={scene}>
        <div className="pl-ac-wish">
          <span><LiveBot seed={BOTS.zed.seed} color={BOTS.zed.color} doing={open.length ? "done" : "idle"} look /></span>
          <input value={wish} maxLength={60} placeholder="What should your agent do?" aria-label="What should your agent do?" onChange={(e) => setWish(e.target.value)} className={FOCUS} />
        </div>
        <div role="group" aria-label="Things to ask" className="pl-ac-wishes">
          {WISHES.map((w) => <button key={w} type="button" aria-pressed={w === wish} onClick={() => type(w)} className={FOCUS}>{w}</button>)}
        </div>
        <p role="status" className="sr-only">{open.length ? `Opens ${open.join(", ")}` : ""}</p>
        <ul aria-label="Some of roll’s tools" className="pl-ac-drawers">
          {NAMES.map((name) => <li key={name} data-open={open.includes(name) || undefined}><i /><span>{name.split("_").map((w, i) => <Fragment key={i}>{i > 0 && <>_<wbr /></>}{w}</Fragment>)}</span></li>)}
        </ul>
        <div className="pl-ac-lines">
          <Copyable label="Adds roll to Claude Code, Cursor, VS Code and Codex" text={INSTALL} />
          <Copyable label="Or give any other agent this address" text={ADDRESS} />
        </div>
      </div>
    </Part>
  );
}
