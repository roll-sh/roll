import { useReducedMotion } from "@roll/brand";
import { ArrowRight, Check } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import { useMarkActions } from "@/components/mark-state";
import type { Activity } from "@/lib/bot-activity";
import { productHref } from "@/lib/marketing";
import { BOTS, type Bot } from "../bots";
import { useInView, useSeen } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import "../crew-sides.css";

/**
 * One night. What each beat says has to be how it works: a version that crashes soon after going
 * live goes back by itself (docs/apps/README.md, `run.rollback_on_crash`), a bot's routine looks in
 * at most every 15 minutes and only starts when the app is failing (docs/code/bots.md §5.12,
 * `service_failing`), and what a bot writes goes live once a person says so.
 */
const NIGHT = [
  { at: "03:04", says: "A new version of the shop keeps crashing.", seconds: 2.4, bad: true },
  { at: "03:05", says: "roll puts the last good one back. The shop is open again.", seconds: 3.2 },
  { at: "03:15", says: "Otto looks in, as it does every 15 minutes, and reads what went wrong.", seconds: 3 },
  { at: "03:18", says: "Rex finds it: an empty cart. It writes the fix.", seconds: 3.2 },
  { at: "03:31", says: "Juno tests it, and Zed puts it on a preview.", seconds: 3.2 },
  { at: "08:10", says: "Good morning. The fix is waiting for your yes.", seconds: 0 },
  { at: "08:11", says: "It’s live.", seconds: 0 },
] as const;
const MORNING = 5;
const LIVE = 6;

type Line = { doing: string; activity: Activity } | { done: string };
/** What somebody says from the beat it's written at on. Before their first, they sleep. */
const CREW: { bot: Bot; role: string; inset: number; lines: Record<number, Line> }[] = [
  { bot: BOTS.otto, role: "Error checker", inset: -0.2, lines: { 2: { doing: "Reading the crash log", activity: "reading" }, 3: { done: "Found the crash" }, 6: { done: "No new errors" } } },
  { bot: BOTS.juno, role: "Tester", inset: 0.1, lines: { 4: { doing: "Testing the fix", activity: "running" }, 5: { done: "Tests pass" } } },
  { bot: BOTS.bit, role: "Traffic monitor", inset: -0.24, lines: { 2: { doing: "Counting visitors", activity: "reading" }, 3: { done: "They’re back" }, 6: { doing: "Watching the shop", activity: "reading" } } },
  { bot: BOTS.rex, role: "Bug fixer", inset: -0.18, lines: { 3: { doing: "Fixing the empty cart", activity: "editing" }, 5: { done: "Empty cart fixed" } } },
  { bot: BOTS.zed, role: "DevOps", inset: 0.08, lines: { 4: { doing: "Starting a preview", activity: "running" }, 5: { done: "Preview is up" }, 6: { done: "It’s live" } } },
  { bot: BOTS.clam, role: "Database admin", inset: -0.2, lines: { 3: { doing: "Checking the orders", activity: "reading" }, 4: { done: "No order is missing" } } },
];
const lineAt = (lines: Record<number, Line>, beat: number) => {
  for (let i = beat; i >= 0; i--) if (lines[i]) return lines[i];
  return null;
};

/**
 * Six bots asleep at the edges of the screen, and a night in which the shop breaks: each wakes up
 * when it has something to do. It plays when it's first seen, and the morning waits for a person.
 */
export function Night() {
  const stage = useRef<HTMLElement>(null);
  const clock = useRef<HTMLDivElement>(null);
  const inView = useInView(stage);
  const seen = useSeen(stage);
  const looking = useInView(clock, "0px 0px -25% 0px");
  const reduced = useReducedMotion();
  const { play } = useMarkActions();
  const [beat, setBeat] = useState(-1);
  const now = beat < 0 ? null : NIGHT[beat];

  useEffect(() => {
    if (reduced && beat < MORNING) return setBeat(MORNING);
    if (reduced || beat >= MORNING || !looking) return;
    const timer = setTimeout(() => setBeat(beat + 1), beat < 0 ? 1600 : NIGHT[beat].seconds * 1000);
    return () => clearTimeout(timer);
  }, [beat, looking, reduced]);

  const yes = () => {
    setBeat(LIVE);
    play([["success", 1500]]);
  };

  return (
    <section ref={stage} id="how" className="crew-sides hn-night relative scroll-mt-16 overflow-hidden border-t border-line" data-in={seen || reduced || undefined} data-still={!inView || undefined}>
      <div className={`${WRAP} pt-20 text-center sm:pt-24 lg:flex lg:min-h-[44rem] lg:flex-col lg:items-center lg:justify-center lg:py-20`}>
        <h2 className={`${H2} hn-middle`}>It breaks at 3 in the morning. Stay in bed.</h2>
        <div ref={clock} className="hn-clock" data-bad={(now && "bad" in now) || undefined}>
          <time className="tabular-nums">{now?.at ?? "03:03"}</time>
        </div>
        <p key={beat} aria-live="polite" className="hn-says hn-middle rise">{now?.says ?? "The shop is open. Everybody’s asleep."}</p>
        <div className="hn-yes">
          {beat === MORNING ? (
            <button type="button" onClick={yes} className={`rise h-11 rounded-lg bg-fg px-6 text-[14px] font-medium text-bg hover:bg-fg/85 ${FOCUS}`}>Put it live</button>
          ) : beat === LIVE ? (
            <button type="button" onClick={() => setBeat(reduced ? MORNING : 0)} className={`rise h-11 rounded-lg border border-line-2 bg-panel px-5 text-[14px] font-medium hover:border-subtle ${FOCUS}`}>Break it again</button>
          ) : null}
        </div>
        <Link href={productHref("agents")} className="inline-flex items-center gap-2 text-[14px] font-medium hover:text-accent">
          Give every bot a job <ArrowRight className="size-4" strokeWidth={1.5} />
        </Link>
      </div>
      <ul aria-label="The bots" className="crew-stage">
        {CREW.map(({ bot, role, inset, lines }, i) => {
          const line = lineAt(lines, beat);
          const working = line && "doing" in line ? line : null;
          return (
            <li key={bot.name} className="crew-member" data-side={i < 3 ? "left" : "right"} data-asleep={!line || undefined} style={{ "--row": i % 3, "--inset": inset, "--order": i } as CSSProperties}>
              <span className="relative">
                <BotAvatar
                  owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={200}
                  className="size-(--head)" state={working ? "working" : "done"} activity={working?.activity ?? null} asleep={!line} paused={!inView}
                />
                {!line && [0, 1, 2].map((z) => <span key={z} aria-hidden className="crew-z font-mono text-muted" style={{ "--z": z } as CSSProperties}>z</span>)}
              </span>
              <div className="crew-bubble hn-bubble w-fit rounded-2xl border border-line-2 bg-panel px-4 py-2.5">
                <h3 className="text-[15px] leading-snug font-semibold tracking-[-0.01em] sm:text-[17px]">{role}</h3>
                <p key={line ? ("doing" in line ? line.doing : line.done) : "asleep"} className="rise mt-0.5 flex items-center gap-1.5 text-[13px] leading-snug text-muted sm:text-[14px]">
                  {line && !working && <Check aria-hidden className="size-3.5 shrink-0 text-ok" strokeWidth={2} />}
                  <span className={working ? "shimmer" : ""}>{!line ? "Asleep, free" : "doing" in line ? line.doing : line.done}</span>
                </p>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
