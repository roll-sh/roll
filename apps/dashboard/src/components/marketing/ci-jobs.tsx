import { useReducedMotion } from "@roll/brand";
import { Check, Minus, Pause, Play } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BOTS } from "./bots";
import { useInView } from "./in-view";
import { WIDE, WRAP } from "./layout";
import { FOCUS } from "./nav-panels";

type Job = { name: string; runs: string; minutes: number; log: string[] };
/** The example shop's jobs, shortest first, and what each prints as it goes. */
const JOBS: Job[] = [
  { name: "Types", runs: "pnpm typecheck", minutes: 2, log: ["Reading 412 files", "No errors"] },
  { name: "Pages", runs: "vitest run pages", minutes: 3, log: ["✓ home page (14 tests)", "✓ lamp page (22 tests)", "✓ button (9 tests)", "✓ search page (11 tests)"] },
  { name: "Emails", runs: "vitest run emails", minutes: 3, log: ["✓ order confirmed (8 tests)", "✓ lamp on its way (6 tests)", "✓ in every language (24 tests)"] },
  { name: "Cart", runs: "vitest run cart", minutes: 4, log: ["✓ add a lamp (12 tests)", "✓ take one out (7 tests)", "✓ gift cards (10 tests)", "✓ shipping (18 tests)"] },
  { name: "Accounts", runs: "vitest run accounts", minutes: 4, log: ["✓ sign up (16 tests)", "✓ sign in (21 tests)", "✓ past orders (9 tests)"] },
  { name: "Payments", runs: "vitest run payments", minutes: 5, log: ["✓ card (19 tests)", "✓ card declined (8 tests)", "✓ gift card (6 tests)", "✓ refund (12 tests)"] },
  { name: "Database", runs: "vitest run db", minutes: 8, log: ["Starting Postgres 18", "✓ migrations (31 tests)", "✓ orders (44 tests)", "✓ stock (17 tests)", "✓ 100,000 orders in 38 ms", "✓ undo a migration (5 tests)"] },
  { name: "Checkout", runs: "playwright test", minutes: 9, log: ["Opening Chrome, Firefox and Safari", "✓ buy a lamp", "✓ buy two lamps", "✓ pay with a gift card", "✓ pay on a phone", "✓ a card is declined", "✓ close the tab, come back"] },
];
const TOTAL = JOBS.reduce((n, j) => n + j.minutes, 0);
/** The clock over them goes a little past the longest. */
const CLOCK = 10;

/** `needs`: the jobs it could break, by name. */
const change = (label: string, says: string, needs: string[]) => ({ label, says, needs: JOBS.flatMap((j, i) => (needs.includes(j.name) ? [i] : [])) });
const CHANGES = [
  change("A button", "I made the button blue.", ["Types", "Pages"]),
  change("The checkout", "I added gift cards.", ["Types", "Emails", "Cart", "Payments", "Checkout"]),
  change("A typo", "I fixed a typo in an email.", ["Emails"]),
  change("The database", "I made orders load faster.", ["Accounts", "Payments", "Database", "Checkout"]),
];
const EVERYTHING = JOBS.map((_, i) => i);

/** Ticks to a minute of the clock, and how long one takes. */
const PART = 4;
const TICK = 130;
/** Before the first: the bot says what it did. */
const SAID = -1;

type Run = { pick: number; all: boolean; tick: number };
const jobsOf = ({ pick, all }: Run) => (all ? EVERYTHING : CHANGES[pick].needs);
const longest = (jobs: number[]) => Math.max(...jobs.map((i) => JOBS[i].minutes));
const endOf = (run: Run) => longest(jobsOf(run)) * PART;
const clock = (minutes: number) => `${Math.floor(minutes)}:${String(Math.round((minutes % 1) * 60)).padStart(2, "0")}`;

/** One change's jobs, as they run on roll. It goes from change to change by itself until somebody picks one. */
export function CiJobs({ needed, every }: { needed: number; every: number }) {
  const board = useRef<HTMLDivElement>(null);
  const inView = useInView(board, "-15% 0px -15% 0px");
  const reduced = useReducedMotion();
  // The page comes with the second change done, a whole picture for whoever sees it stand still.
  const [run, setRun] = useState<Run>(() => ({ pick: 1, all: false, tick: 9 * PART }));
  const [auto, setAuto] = useState(true);
  const [paused, setPaused] = useState(false);
  /** The job whose log somebody has open. By itself it's the one that takes longest. */
  const [opened, setOpened] = useState<number | null>(null);
  const jobs = jobsOf(run);
  const over = run.tick >= endOf(run);
  const moving = !paused && (auto || !over);

  useEffect(() => {
    if (!inView || !moving || reduced) return;
    const timer = setTimeout(
      () => {
        if (over) setOpened(null);
        setRun(over ? { pick: (run.pick + 1) % CHANGES.length, all: false, tick: SAID } : { ...run, tick: run.tick + 1 });
      },
      over ? 3200 : run.tick === SAID ? 1100 : TICK,
    );
    return () => clearTimeout(timer);
  }, [run, over, moving, inView, reduced]);

  const start = (pick: number, all: boolean) => {
    const next = { pick, all, tick: all ? 0 : SAID };
    setAuto(false);
    setPaused(false);
    setOpened(null);
    setRun(reduced ? { ...next, tick: endOf(next) } : next);
  };
  const hold = () => {
    if (!moving && over) setAuto(true);
    setPaused(moving);
  };

  const at = Math.max(0, run.tick) / PART;
  const needs = CHANGES[run.pick].needs;
  const ran = Math.floor(jobs.reduce((n, i) => n + Math.min(JOBS[i].minutes, at), 0));
  const watched = opened ?? jobs.findLast((i) => JOBS[i].minutes === longest(jobs))!;
  const says = !over ? (run.all ? "All of them? OK." : CHANGES[run.pick].says) : run.all ? "Same result." : "Nothing broke.";
  const Icon = moving ? Pause : Play;

  return (
    <div className="ck-jobs">
      <div className={`${WRAP} cr-say`}>
        <h3>You changed one button. Why test the whole shop?</h3>
        <div>
          <p className="text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            roll’s own checks, coming soon, run only the jobs your change could break. On our own code, that’s <strong className="font-medium text-fg">{Math.round(needed)} minutes instead of {Math.round(every)}</strong>.
          </p>
          <div role="group" aria-label="What did you change?" className="ck-picks">
            {CHANGES.map(({ label }, i) => (
              <button key={label} type="button" aria-pressed={run.pick === i} onClick={() => start(i, false)} className={`ck-pick ${FOCUS}`}>{label}</button>
            ))}
          </div>
        </div>
      </div>

      <div className={WIDE}>
        <div aria-hidden className="ck-bot">
          <p key={says} className="ck-bubble rise">{says}</p>
          <div>
            <BotAvatar
              owner="roll" handle={BOTS.juno.seed} avatar={{ kind: "generated", seed: BOTS.juno.seed, color: BOTS.juno.color }} size={120}
              className="size-full" state={over ? "done" : "working"} activity={over ? null : "running"} asleep={false} paused={!inView || paused}
            />
          </div>
        </div>
        <div ref={board} className="ck-board" style={{ "--clock": CLOCK } as CSSProperties}>
          <div className="ck-list">
            <div aria-hidden className="ck-clock">
              {Array.from({ length: CLOCK / 2 }, (_, i) => <span key={i} style={{ "--at": i * 2 } as CSSProperties}>{i * 2} min</span>)}
            </div>
            <ul aria-label="The shop’s jobs">
              {JOBS.map((job, i) => {
                const runs = jobs.includes(i);
                const waits = run.tick === SAID;
                const done = runs && at >= job.minutes;
                const is = waits ? "waits" : !runs ? "skipped" : done ? "done" : "running";
                return (
                  <li key={job.name}>
                    <button type="button" data-is={is} data-extra={(run.all && !needs.includes(i)) || undefined} aria-pressed={watched === i} onClick={() => setOpened(i)} className={`ck-job ${FOCUS}`}>
                      <span aria-hidden className="ck-state">{is === "done" ? <Check strokeWidth={2.5} /> : is === "skipped" ? <Minus strokeWidth={2} /> : <i />}</span>
                      <span className="ck-name">{job.name}</span>
                      <span aria-hidden className="ck-track">
                        <span style={{ "--for": job.minutes } as CSSProperties}>{runs && !waits && <i style={{ "--part": Math.min(1, at / job.minutes) } as CSSProperties} />}</span>
                      </span>
                      <span className="ck-time">{waits ? "" : runs ? clock(Math.min(job.minutes, at)) : "skipped"}</span>
                    </button>
                  </li>
                );
              })}
            </ul>
          </div>
          <Log job={JOBS[watched]} at={run.tick === SAID ? 0 : at} runs={jobs.includes(watched)} />
          <div className="ck-count">
            <p><b>{ran}</b> of {TOTAL} minutes used</p>
            {run.all
              ? <p className="ck-rest">Every job, for {CHANGES[run.pick].label.toLowerCase()}.</p>
              : <button type="button" onClick={() => start(run.pick, true)} className={`ck-all ${FOCUS}`}>Run every job anyway</button>}
            {!reduced && (
              <button type="button" aria-label={moving ? "Pause" : "Go on"} onClick={hold} className={`ck-hold ${FOCUS}`}>
                <Icon className="size-3.5" strokeWidth={1.5} />
              </button>
            )}
          </div>
          <p role="status" className="sr-only">{over && `${CHANGES[run.pick].label}: ${ran} of ${TOTAL} minutes used.`}</p>
        </div>
      </div>
    </div>
  );
}

/** What a job prints, as far as it is. */
function Log({ job, at, runs }: { job: Job; at: number; runs: boolean }) {
  const done = at >= job.minutes;
  const lines = done ? job.log.length : Math.floor((at / job.minutes) * (job.log.length + 0.6));
  return (
    <div aria-hidden className="ck-log">
      <p className="ck-log-top"><b>{job.name}</b><span>2 vCPU</span></p>
      {runs ? (
        <div key={job.name}>
          <p><span>$</span> {job.runs}</p>
          {job.log.slice(0, lines).map((line) => <p key={line} className="rise">{line.startsWith("✓") ? <><b>✓</b>{line.slice(1)}</> : line}</p>)}
          {done ? <p className="ck-passed rise">Passed in {clock(job.minutes)}</p> : <p><i /></p>}
        </div>
      ) : (
        <div><p>Skipped.</p><p>Your change can’t break this one.</p></div>
      )}
    </div>
  );
}
