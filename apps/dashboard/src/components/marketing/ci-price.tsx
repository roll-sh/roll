import { useReducedMotion } from "@roll/brand";
import { Pause, Play } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { CI_MINUTE } from "@/lib/ci-ran";
import { BOTS } from "./bots";
import { useInView, useSeen } from "./in-view";
import { H2, WRAP } from "./layout";
import { FOCUS } from "./nav-panels";
import "./ci-price.css";

// Minutes of checks one landed change took on roll's own repository, 18 to 22 Dec 2026, averages of
// 138 (docs/code/ci-next.md): every job, only those the change could break, and every job rounded up
// to a minute, as GitHub bills.
const EVERY = 56.6;
const NEEDED = 17.1;
const ROUNDED = 96.3;

/** What a change costs on roll, in dollars. */
const OURS = NEEDED * CI_MINUTE;
// List prices for a Linux x64 minute on 2 vCPUs, read on each provider's own page on 26 Dec 2026.
const ELSEWHERE = [
  { name: "Ubicloud", change: EVERY * 0.00125, url: "https://ubicloud.com/docs/about/pricing" },
  { name: "Blacksmith", change: EVERY * 0.004, url: "https://www.blacksmith.sh/pricing" },
  { name: "Depot", change: EVERY * 0.006, url: "https://depot.dev/docs/github-actions/runner-types" },
  { name: "GitHub", change: ROUNDED * 0.006, url: "https://docs.github.com/en/billing/reference/actions-runner-pricing", Mark: GitHubMark },
];
/** A block of a stack is what roll costs, so the stacks are at scale whatever the month. */
const blocksOf = (change: number) => change / OURS;
const HIGHEST = Math.ceil(Math.max(...ELSEWHERE.map((p) => blocksOf(p.change))));
const VOLUMES = [100, 1_000, 10_000];
const count = (n: number) => n.toLocaleString("en-US");
const usd = (n: number) => (n < 10 ? `$${n.toFixed(2)}` : `$${count(Math.round(n))}`);

/** The example shop, from its shortest tower to its tallest, so the words fit over the short ones. */
const PARTS = [["Emails", 6], ["Accounts", 12], ["Cart", 12], ["Payments", 12], ["Database", 18], ["Checkout", 24], ["Pages", 30]] as const;
const ACROSS = 6;
const TOTAL = PARTS.reduce((n, [, checks]) => n + checks, 0);
const spot = (part: number, check: number) => part * 100 + check;

/** `hits` is how many checks of each part could break, in the order of `PARTS`. The part that changed goes first. */
const change = (label: string, at: number, says: string, forWhat: string, hits: number[]) => ({
  label, at, says, forWhat, hits,
  order: [at, ...PARTS.keys()].flatMap((part, i) => (i && part === at ? [] : Array.from({ length: hits[part] }, (_, k) => spot(part, k)))),
});
const CHANGES = [
  change("A button", 6, "I made the button blue.", "one button", [0, 0, 1, 0, 0, 0, 3]),
  change("The checkout", 5, "I added gift cards.", "gift cards", [2, 0, 3, 5, 0, 14, 0]),
  change("A typo", 0, "I fixed a typo in an email.", "one typo", [1, 0, 0, 0, 0, 0, 0]),
  change("The database", 4, "I made orders load faster.", "faster orders", [0, 4, 0, 4, 18, 6, 0]),
];
/** Every check there is, up through all the towers at once. */
const EVERYTHING = PARTS.flatMap(([, n], part) => Array.from({ length: n }, (_, k) => [k, spot(part, k)])).sort(([a], [b]) => a - b).map(([, id]) => id);

/** A check takes this many ticks, and one starts on every tick, however many there are to run. */
const LONG = 5;
const TICK = 120;
/** Before the first check: the bot says what it did, then what could break is marked. */
const SAID = -2;
const MARKED = -1;

type Run = { pick: number; all: boolean; tick: number };
const orderOf = ({ pick, all }: Run) => (all ? EVERYTHING : CHANGES[pick].order);
const endOf = (run: Run) => orderOf(run).length + LONG - 1;
const pauseAfter = ({ tick }: Run) => (tick === SAID ? 1100 : tick === MARKED ? 700 : TICK);

function Crew({ bot, size, working, asleep = false, paused, className }: { bot: (typeof BOTS)[keyof typeof BOTS]; size: number; working: boolean; asleep?: boolean; paused: boolean; className: string }) {
  return (
    <BotAvatar
      owner="roll" handle={bot.seed} avatar={{ kind: "generated", seed: bot.seed, color: bot.color }} size={size}
      className={`${className} size-full`} state={working ? "working" : "done"} activity={working ? "running" : null} asleep={asleep} paused={paused}
    />
  );
}

/** What a month of CI costs here and elsewhere, and why: only the checks a change could break run. */
export function CiPrice() {
  return (
    <section id="ci" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <div className={`${WRAP} pt-12 pb-16 sm:pt-16 sm:pb-20`}>
        <Cost />
        <Checks />
        <p className="ck-note">
          Our estimate from 138 changes to roll’s own code in December 2026, at list prices on Dec 26 for Linux with 2 vCPUs, before free minutes and plan fees. Elsewhere is counted with every check running, and GitHub with each job rounded up to a minute, as it bills. What you save depends on your code. The shop is an example. CI on roll isn’t open to everyone yet.
        </p>
      </div>
    </section>
  );
}

/** A stack of blocks for everybody, each block a month on roll. They're laid at one pace, so roll's is done first. */
function Cost() {
  const chart = useRef<HTMLDivElement>(null);
  const seen = useSeen(chart);
  const inView = useInView(chart);
  const reduced = useReducedMotion();
  const [changes, setChanges] = useState(1_000);
  // The page comes with every stack whole. They're laid once they're looked at, and again for another month.
  const [laid, setLaid] = useState(HIGHEST);
  const [ready, setReady] = useState(false);
  useEffect(() => {
    if (reduced) return setLaid(HIGHEST);
    setReady(true);
    setLaid(0);
  }, [reduced]);
  useEffect(() => {
    if (!ready || reduced || !seen || !inView || laid >= HIGHEST) return;
    const timer = setTimeout(() => setLaid(laid + 1), laid ? 105 : 450);
    return () => clearTimeout(timer);
  }, [ready, reduced, seen, inView, laid]);
  const pick = (n: number) => {
    setChanges(n);
    if (!reduced) setLaid(0);
  };
  const month = `${count(changes)} changes`;

  return (
    <div className="ck-cost">
      <div className="ck-say">
        <h2 className={H2}>Checking {month} costs {usd(OURS * changes)} on roll.</h2>
        <p className="mt-5 text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
          roll runs only the checks your change could break.
        </p>
        <div role="group" aria-label="Changes a month" className="ck-month">
          {VOLUMES.map((n) => (
            <button key={n} type="button" aria-pressed={changes === n} onClick={() => pick(n)} className={`ck-pick ${FOCUS}`}>{count(n)}</button>
          ))}
          <span aria-hidden>changes a month</span>
        </div>
      </div>
      <div ref={chart} className="ck-chart">
        <div className="ck-ours">
          <p className="ck-figure" data-long={usd(OURS * changes).length > 3 || undefined}><b>{usd(OURS * changes)}</b> <span>a month on roll</span></p>
          <div aria-hidden className="ck-sitter"><Crew bot={BOTS.otto} size={130} working={laid < HIGHEST} paused={!inView} className="ck-face" /></div>
          <div aria-hidden className="ck-stack" key={changes}>{laid > 0 && <i />}</div>
          <p className="ck-side">You pay</p>
        </div>
        <div className="ck-others">
          <ul aria-label={`${month} elsewhere`}>
            {ELSEWHERE.map(({ name, change, url, Mark }) => {
              const blocks = blocksOf(change);
              const up = Math.min(laid, blocks);
              return (
                <li key={name}>
                  <p className="ck-price">
                    <a href={url} target="_blank" rel="noreferrer" className={FOCUS}>{Mark && <Mark className="size-4" />}{name}</a>
                    <span className="sr-only">: {usd(change * changes)}</span>
                    <span aria-hidden>{usd(up * OURS * changes)}</span>
                  </p>
                  <div aria-hidden className="ck-stack" key={changes}>
                    {Array.from({ length: Math.ceil(up) }, (_, k) => <i key={k} style={blocks - k < 1 ? ({ "--part": blocks - k } as CSSProperties) : undefined} />)}
                  </div>
                </li>
              );
            })}
          </ul>
          <p className="ck-side">Elsewhere, for the same {month}</p>
        </div>
      </div>
    </div>
  );
}

/** It goes from change to change by itself until somebody picks one. */
function Checks() {
  const stage = useRef<HTMLDivElement>(null);
  const inView = useInView(stage, "-20% 0px -20% 0px");
  const reduced = useReducedMotion();
  // The page comes with the first change checked, a whole picture for whoever sees it stand still.
  const [run, setRun] = useState<Run>(() => ({ pick: 0, all: false, tick: CHANGES[0].order.length + LONG - 1 }));
  const [auto, setAuto] = useState(true);
  const [paused, setPaused] = useState(false);
  const now = CHANGES[run.pick];
  const order = orderOf(run);
  const over = run.tick >= endOf(run);
  const moving = !paused && (auto || !over);

  useEffect(() => {
    if (!inView || !moving || reduced) return;
    const timer = setTimeout(
      () => setRun(over ? { pick: (run.pick + 1) % CHANGES.length, all: false, tick: SAID } : { ...run, tick: run.tick + 1 }),
      over ? 3400 : pauseAfter(run),
    );
    return () => clearTimeout(timer);
  }, [run, over, moving, inView, reduced]);

  const start = (pick: number, all: boolean) => {
    const next = { pick, all, tick: all ? 0 : SAID };
    setAuto(false);
    setPaused(false);
    setRun(reduced ? { ...next, tick: endOf(next) } : next);
  };
  const hold = () => {
    if (!moving && over) setAuto(true);
    setPaused(moving);
  };

  const ran = Math.max(0, Math.min(order.length, run.tick - LONG + 1));
  const turn = new Map(order.map((id, k) => [id, k]));
  const needed = new Set(now.order);
  const stateOf = (id: number) => {
    const k = turn.get(id);
    if (k === undefined || run.tick === SAID) return undefined;
    if (run.tick < k) return run.all ? undefined : "next";
    if (run.tick < k + LONG) return "running";
    return needed.has(id) ? "done" : "wasted";
  };
  const bored = run.all && run.tick > 30;
  const says = run.all
    ? over ? "I fell asleep." : "All of them? OK."
    : over ? (order.length === 1 ? "One check. Nothing broke." : `${order.length} checks. Nothing broke.`) : now.says;
  const Icon = moving ? Pause : Play;

  return (
    <div className="ck-box">
      <div ref={stage} className="ck-stage" style={{ "--at": now.at, "--rows": PARTS[now.at][1] / ACROSS } as CSSProperties}>
        <div className="ck-words">
          <h3>You changed one button. Why check the whole shop?</h3>
          <p className="mt-3 text-[18px] leading-relaxed text-pretty text-muted sm:text-[20px]">
            On our own code, a change needs <strong className="font-medium text-fg">{Math.round(NEEDED)} minutes instead of {Math.round(EVERY)}</strong>.
          </p>
          <div className="ck-picks">
            <div role="group" aria-label="What did you change?">
              {CHANGES.map(({ label }, i) => (
                <button key={label} type="button" aria-pressed={run.pick === i} onClick={() => start(i, false)} className={`ck-pick ${FOCUS}`}>{label}</button>
              ))}
            </div>
            {!reduced && (
              <button type="button" aria-label={moving ? "Pause" : "Go on"} onClick={hold} className={`ck-hold ${FOCUS}`}>
                <Icon className="size-3.5" strokeWidth={1.5} />
              </button>
            )}
          </div>
          <div className="ck-count">
            <p><b>{ran}</b> of {TOTAL} checks ran</p>
            {run.all
              ? <p className="ck-rest">{over ? "All that" : "Still going"}, for {now.forWhat}.</p>
              : <button type="button" onClick={() => start(run.pick, true)} className={`ck-all ${FOCUS}`}>Run all {TOTAL} anyway</button>}
          </div>
          <p role="status" className="sr-only">{over && `${now.label}: ${ran} of ${TOTAL} checks ran.`}</p>
        </div>

        <div aria-hidden className="ck-bot" data-side={now.at === 0 ? "left" : now.at === PARTS.length - 1 ? "right" : undefined}>
          <div className="ck-hop" data-odd={run.pick % 2 || undefined}>
            <Crew bot={BOTS.juno} size={120} working={!over && !bored} asleep={bored} paused={!inView || paused} className="ck-face" />
            {bored && [0, 1, 2].map((z) => <span key={z} className="ck-z" style={{ "--z": z } as CSSProperties}>z</span>)}
          </div>
          <p key={says} className="ck-bubble rise">{says}</p>
        </div>

        <ul aria-label="The shop’s checks" className="ck-parts">
          {PARTS.map(([name, checks], part) => {
            const could = run.all ? checks : now.hits[part];
            return (
              <li key={name} data-here={part === now.at || undefined} data-on={(could > 0 && run.tick !== SAID) || undefined}>
                <span>{name}<span className="sr-only">: {could} of {checks} checks</span></span>
                <div aria-hidden>{Array.from({ length: checks }, (_, k) => <i key={k} data-is={stateOf(spot(part, k))} />)}</div>
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}
