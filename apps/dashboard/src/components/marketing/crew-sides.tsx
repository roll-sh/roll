import { useReducedMotion } from "@roll/brand";
import { ArrowRight, Check } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import type { Activity } from "@/lib/bot-activity";
import { productHref } from "@/lib/marketing";
import { BOTS, type Bot } from "./bots";
import { useInView, useSeen } from "./in-view";
import { H2, WRAP } from "./layout";
import "./crew-sides.css";

type Job = { doing: string; done: string; activity: Activity };

/** Down the left edge of the screen, then down the right. A phone has the first four. `inset` is how far in a bot leans, in head widths. */
const CREW: { bot: Bot; role: string; inset: number; seconds: number; done?: boolean; jobs: [Job, Job] }[] = [
  { bot: BOTS.juno, role: "Developer", inset: -0.18, seconds: 6, jobs: [
    { doing: "Building gift cards", done: "Gift cards built", activity: "editing" },
    { doing: "Writing the tests", done: "Tests pass", activity: "running" },
  ] },
  { bot: BOTS.bit, role: "Traffic monitor", inset: 0.12, seconds: 9, jobs: [
    { doing: "Watching traffic 24/7", done: "Traffic looks normal", activity: "reading" },
    { doing: "Checking response times", done: "Pages are fast", activity: "reading" },
  ] },
  { bot: BOTS.otto, role: "Error checker", inset: -0.24, seconds: 7, done: true, jobs: [
    { doing: "Checking for errors", done: "No new errors", activity: "reading" },
    { doing: "Reading the logs", done: "Logs look clean", activity: "reading" },
  ] },
  { bot: BOTS.zed, role: "DevOps", inset: -0.2, seconds: 5.5, jobs: [
    { doing: "Deploying to staging", done: "Staging is up to date", activity: "running" },
    { doing: "Restarting a worker", done: "Worker is healthy", activity: "running" },
  ] },
  { bot: BOTS.rex, role: "Bug fixer", inset: 0.1, seconds: 6.5, done: true, jobs: [
    { doing: "Fixing the double charge", done: "Double charge fixed", activity: "editing" },
    { doing: "Fixing the cart total", done: "Cart total fixed", activity: "editing" },
  ] },
  { bot: BOTS.clam, role: "Database admin", inset: -0.18, seconds: 7.5, jobs: [
    { doing: "Tuning a slow query", done: "Slow query fixed", activity: "editing" },
    { doing: "Checking backups", done: "Backups are fine", activity: "reading" },
  ] },
];

function Member({ bot, role, inset, seconds, done: first = false, jobs, at, moving }: (typeof CREW)[number] & { at: number; moving: boolean }) {
  // Odd turns are the job just done.
  const [turn, setTurn] = useState(Number(first));
  const done = turn % 2 === 1;
  const job = jobs[(turn >> 1) % jobs.length];
  useEffect(() => {
    if (!moving) return;
    const timer = setTimeout(() => setTurn(turn + 1), (done ? 2.6 : seconds) * 1000);
    return () => clearTimeout(timer);
  }, [moving, turn, done, seconds]);
  return (
    <li className="crew-member" data-side={at < 3 ? "left" : "right"} style={{ "--row": at % 3, "--inset": inset, "--order": at } as CSSProperties}>
      <BotAvatar
        owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={200}
        className="size-(--head)" state={done ? "done" : "working"} activity={done ? null : job.activity} paused={!moving}
      />
      <div className="crew-bubble w-fit rounded-2xl border border-line-2 bg-panel px-4 py-2.5">
        <h3 className="text-[15px] leading-snug font-semibold tracking-[-0.01em] sm:text-[17px]">{role}</h3>
        <p key={turn} className="rise mt-0.5 flex items-center gap-1.5 text-[13px] leading-snug text-muted sm:text-[14px]">
          {done && <Check aria-hidden className="size-3.5 shrink-0 text-ok" strokeWidth={2} />}
          <span className={done ? "" : "shimmer"}>{done ? job.done : job.doing}</span>
        </p>
      </div>
    </li>
  );
}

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

/** Six bots leaning in from the edges of the screen, each with its job and what it's doing now. */
export function CrewSides() {
  const stage = useRef<HTMLElement>(null);
  const inView = useInView(stage);
  const seen = useSeen(stage);
  const reduced = useReducedMotion();
  return (
    <section ref={stage} id="how" className="crew-sides relative scroll-mt-16 overflow-hidden border-t border-line" data-in={seen || reduced || undefined} data-still={!inView || undefined}>
      <div className={`${WRAP} pt-20 text-center sm:pt-28 lg:flex lg:min-h-[46rem] lg:flex-col lg:items-center lg:justify-center lg:py-28`}>
        <h2 className={`${H2} crew-text mx-auto`}>Give every bot a job.</h2>
        <p className="crew-text mx-auto mt-5 text-[16px] leading-relaxed text-balance text-muted sm:text-[18px]">
          Bots monitor your traffic 24/7, check for errors, handle DevOps, fix bugs and build features. You approve the code.
        </p>
        <Link href={productHref("agents")} className="mt-5 inline-flex items-center gap-2 text-[14px] font-medium hover:text-accent">
          Meet the agents <ArrowRight className="size-4" strokeWidth={1.5} />
        </Link>
      </div>
      <ul aria-label="Bots at work" className="crew-stage">
        {CREW.map((member, i) => <Member key={member.bot.name} {...member} at={i} moving={inView && !reduced} />)}
      </ul>
    </section>
  );
}
