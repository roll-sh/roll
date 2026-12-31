import { useReducedMotion } from "@roll/brand";
import { useRef, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import type { Activity } from "@/lib/bot-activity";
import type { Bot } from "./bots";
import { useInView, useSeen } from "./in-view";
import "./crew-sides.css";

/** One bot at work at the edge of the screen (or asleep there), beside a section that's about something else. The section clips it. */
export function Peek({ bot, side, activity = "reading", asleep = false, className }: { bot: Bot; side: "left" | "right"; activity?: Activity; asleep?: boolean; className: string }) {
  const at = useRef<HTMLDivElement>(null);
  const inView = useInView(at);
  const seen = useSeen(at);
  const reduced = useReducedMotion();
  return (
    <div ref={at} aria-hidden className={`crew-peek pointer-events-none absolute max-[90rem]:hidden ${side === "left" ? "left-0" : "right-0"} ${className}`} data-side={side} data-in={seen || reduced || undefined} data-still={!inView || undefined}>
      <BotAvatar
        owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={180}
        className="crew-lean" state={asleep ? "done" : "working"} activity={asleep ? null : activity} asleep={asleep} paused={!inView}
      />
      {asleep && [0, 1, 2].map((i) => <span key={i} className="crew-z font-mono text-muted" style={{ "--z": i } as CSSProperties}>z</span>)}
    </div>
  );
}
