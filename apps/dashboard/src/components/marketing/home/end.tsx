import { useReducedMotion } from "@roll/brand";
import { Check, Copy } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import { useMarkActions, useMarkState } from "@/components/mark-state";
import { copyPlain } from "@/lib/clipboard";
import { AGENT_PROMPT } from "@/lib/marketing";
import { BOTS } from "../bots";
import { DitherScape } from "../dither-scape";
import { useInView } from "../in-view";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { ORDERS } from "./orders";

const IDEAS = [...ORDERS.map((o) => o.said), "a place for my photos", "a game to play with friends"];
const CROWD = [BOTS.zed, BOTS.juno, BOTS.otto, BOTS.rex, BOTS.bit, BOTS.clam];

/** What an agent is told: roll's own line, and what somebody wants (public/SKILL.md goes on to it). */
export const askFor = (wish: string) => {
  const want = wish.trim().replace(/[.!\s]+$/, "");
  return want ? `${AGENT_PROMPT} Then make me ${want}.` : AGENT_PROMPT;
};

/** One idea after another, typed and wiped, until somebody writes their own. */
function useIdeas(moving: boolean) {
  const [{ idea, shown }, set] = useState({ idea: 0, shown: IDEAS[0].length });
  const [wiping, setWiping] = useState(true);
  useEffect(() => {
    if (!moving) return;
    const full = shown === IDEAS[idea].length;
    const timer = setTimeout(() => {
      if (wiping && shown > 0) return set({ idea, shown: shown - 1 });
      if (wiping) {
        setWiping(false);
        return set({ idea: (idea + 1) % IDEAS.length, shown: 0 });
      }
      if (full) return setWiping(true);
      set({ idea, shown: shown + 1 });
    }, full && wiping ? 2600 : wiping ? 22 : 55);
    return () => clearTimeout(timer);
  }, [moving, idea, shown, wiping]);
  return { whole: IDEAS[idea], typed: IDEAS[idea].slice(0, shown) };
}

/** The first thing to ask for, with everybody waiting for it in front of Horizon. */
export function End() {
  const section = useRef<HTMLElement>(null);
  const inView = useInView(section);
  const reduced = useReducedMotion();
  const { play } = useMarkActions();
  const { state } = useMarkState();
  const [wish, setWish] = useState("");
  const [focused, setFocused] = useState(false);
  const [copied, setCopied] = useState(false);
  const ideas = useIdeas(inView && !reduced && !wish && !focused);
  const line = askFor(wish || ideas.whole);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 6000);
    return () => clearTimeout(timer);
  }, [copied]);

  const copy = () => {
    void copyPlain(line).then(() => {
      setCopied(true);
      play([["success", 1500]]);
    }, () => undefined);
  };

  return (
    <section ref={section} className="hn-end relative overflow-hidden border-t border-line">
      <div aria-hidden className="hn-scape"><DitherScape state={state} /></div>
      <div className={`${WRAP} relative pt-20 text-center sm:pt-24`}>
        <h2 className="mx-auto max-w-3xl text-[40px] leading-[1] font-semibold tracking-[-0.05em] text-balance sm:text-[64px]">What should they build first?</h2>
        <form className="hn-wish" onSubmit={(e) => { e.preventDefault(); copy(); }}>
          <label className="hn-wish-field">
            <span className="shrink-0 text-muted">Make me</span>
            <input
              value={wish} maxLength={120} aria-label="What should they build first?" placeholder={focused ? ideas.whole : ideas.typed} autoComplete="off" enterKeyHint="done"
              onChange={(e) => { setWish(e.currentTarget.value); setCopied(false); }} onFocus={() => setFocused(true)} onBlur={() => setFocused(false)}
            />
          </label>
          <button type="submit" className={`inline-flex h-12 shrink-0 items-center justify-center gap-2 rounded-xl bg-fg px-5 text-[15px] font-medium text-bg hover:bg-fg/85 ${FOCUS}`}>
            {copied ? <Check aria-hidden className="size-4" strokeWidth={2} /> : <Copy aria-hidden className="size-4" strokeWidth={1.5} />}
            <span aria-live="polite">{copied ? "Copied" : "Copy for your agent"}</span>
          </button>
        </form>
        <p className="mx-auto mt-4 max-w-2xl text-[14px] leading-relaxed text-pretty text-muted sm:text-[15px]">
          {copied ? "Paste it into Claude Code, Codex or Cursor. It gives you a link to sign up, then starts." : "Your agent gives you a link to sign up, then builds it."}{" "}
          <Link href="/dashboard" className={`rounded-sm font-medium whitespace-nowrap text-fg underline decoration-line-2 underline-offset-4 hover:decoration-fg ${FOCUS}`}>Or sign up yourself</Link>
        </p>
      </div>
      <div aria-hidden className="hn-crowd" data-still={!inView || undefined}>
        {CROWD.map((bot, i) => (
          <span key={bot.name} data-up={copied || undefined} style={{ "--i": i } as CSSProperties}>
            <BotAvatar
              owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={150} className="size-full"
              state={copied ? "working" : "done"} activity={copied ? (["writing", "reading", "running"] as const)[i % 3] : wish ? "reading" : null} paused={!inView}
            />
          </span>
        ))}
      </div>
    </section>
  );
}
