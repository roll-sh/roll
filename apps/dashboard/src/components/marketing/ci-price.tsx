import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { CI_MINUTE } from "@/lib/ci-ran";
import { BOTS } from "./bots";
import { useInView, useSeen } from "./in-view";
import { CiJobs } from "./ci-jobs";
import { H2, WIDE, WRAP } from "./layout";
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
// List prices for a Linux x64 minute on 2 vCPUs, read on each provider's own page on 31 Dec 2026.
const ELSEWHERE = [
  { name: "Jog", change: EVERY * 0.0012, url: "https://usejog.com/pricing" },
  { name: "Ubicloud", change: EVERY * 0.00125, url: "https://ubicloud.com/docs/about/pricing" },
  { name: "Blacksmith", change: EVERY * 0.004, url: "https://www.blacksmith.sh/pricing" },
  { name: "Depot", change: EVERY * 0.006, url: "https://depot.dev/docs/github-actions/runner-types" },
  { name: "GitHub", change: ROUNDED * 0.006, url: "https://docs.github.com/en/billing/reference/actions-runner-pricing", Mark: GitHubMark },
];
/** A block of a row is what roll costs, so the rows are at scale whatever the month. */
const blocksOf = (change: number) => change / OURS;
const HIGHEST = Math.ceil(Math.max(...ELSEWHERE.map((p) => blocksOf(p.change))));
const VOLUMES = [100, 1_000, 10_000];
const count = (n: number) => n.toLocaleString("en-US");
const usd = (n: number) => (n < 10 ? `$${n.toFixed(2)}` : `$${count(Math.round(n))}`);

/** What a month of CI costs here and elsewhere, and why: only the jobs a change could break run. */
export function CiPrice() {
  return (
    <section id="ci" className="relative scroll-mt-16 overflow-hidden border-t border-line pt-12 pb-16 sm:pt-20 sm:pb-20">
      <Cost />
      <CiJobs needed={NEEDED} every={EVERY} />
      <div className={WRAP}>
        <p className="ck-note">
          Our estimate from 138 changes to roll’s own code in December 2026, at list prices on Dec 31 for Linux with 2 vCPUs, before free minutes and plan fees. Elsewhere is counted with every job running, and GitHub with each job rounded up to a minute, as it bills. A minute on Jog costs the same as on roll. What you save depends on your code. The shop is an example. CI on roll isn’t open to everyone yet.
        </p>
      </div>
    </section>
  );
}

/** A row of blocks for everybody, each block a month on roll. They're laid at one pace, so roll's is done first. */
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
    <div>
      <div className={`${WRAP} ck-say`}>
        <h2 className={H2}>Checking {month} costs {usd(OURS * changes)} on roll.</h2>
        <div>
          <p className="text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            Every time you change your code, tests make sure nothing broke. This is what a month of them costs.
          </p>
          <div role="group" aria-label="Changes a month" className="ck-picks">
            {VOLUMES.map((n) => (
              <button key={n} type="button" aria-pressed={changes === n} onClick={() => pick(n)} className={`ck-pick ${FOCUS}`}>{count(n)}</button>
            ))}
            <span aria-hidden>changes a month</span>
          </div>
        </div>
      </div>
      <div ref={chart} className={`${WIDE} ck-chart`} style={{ "--most": blocksOf(ELSEWHERE.at(-1)!.change) } as CSSProperties}>
        <div className="ck-row ck-ours">
          <p>roll</p>
          <div aria-hidden className="ck-blocks" key={changes}>{laid > 0 && <i />}</div>
          <p className="ck-figure"><b>{usd(OURS * changes)}</b> <span>a month</span></p>
          <div aria-hidden className="ck-sitter">
            <BotAvatar
              owner="roll" handle={BOTS.otto.seed} avatar={{ kind: "generated", seed: BOTS.otto.seed, color: BOTS.otto.color }} size={130}
              className="size-full" state={laid < HIGHEST ? "working" : "done"} activity={laid < HIGHEST ? "running" : null} asleep={false} paused={!inView}
            />
          </div>
        </div>
        <ul aria-label={`${month} elsewhere`}>
          {ELSEWHERE.map(({ name, change, url, Mark }) => {
            const blocks = blocksOf(change);
            const up = Math.min(laid, blocks);
            return (
              <li key={name} className="ck-row">
                <a href={url} target="_blank" rel="noreferrer" className={FOCUS}>{Mark && <Mark className="size-4" />}{name}</a>
                <span className="sr-only">: {usd(change * changes)}</span>
                <div aria-hidden className="ck-blocks" key={changes}>
                  {Array.from({ length: Math.ceil(up) }, (_, k) => <i key={k} style={blocks - k < 1 ? ({ "--part": blocks - k } as CSSProperties) : undefined} />)}
                </div>
                <span aria-hidden className="ck-price">{usd(up * OURS * changes)}</span>
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}
