import { useReducedMotion } from "@roll/brand";
import { useRef, useState } from "react";
import { CI_MINUTE } from "@/lib/marketing";
import { BOTS } from "./bots";
import { Peek } from "./crew-sides";
import { useSeen } from "./in-view";
import { H2, WRAP } from "./layout";
import { Halftone } from "./scene";

// Minutes of testing one landed change took on roll's own repository, 18 to 22 Dec 2026
// (docs/code/ci-next.md): every job, only those the change could break, and every
// job rounded up to a minute, as GitHub and Sengi bill.
const EVERY = 56.6;
const NEEDED = 17.1;
const ROUNDED = 96.3;
/** The jobs those minutes were spread over. */
const JOBS = 85;

// List prices for a Linux x64 minute on 2 vCPUs, read on each provider's own page on 26 Dec 2026.
// Where a page doesn't say how a job's minutes are rounded, they aren't.
const PROVIDERS = [
  { name: "roll", change: NEEDED * CI_MINUTE },
  { name: "Jog", change: EVERY * 0.0012, url: "https://usejog.com/docs/pricing/" },
  { name: "Ubicloud", change: EVERY * 0.00125, url: "https://ubicloud.com/docs/about/pricing" },
  { name: "Sengi", change: ROUNDED * 0.001, url: "https://sengi.run/pricing" },
  { name: "Boat", change: EVERY * 0.00175, url: "https://docs.boat.dev/ci" },
  { name: "Blacksmith", change: EVERY * 0.004, url: "https://www.blacksmith.sh/pricing" },
  { name: "WarpBuild", change: EVERY * 0.004, url: "https://www.warpbuild.com/pricing" },
  { name: "Depot", change: EVERY * 0.006, url: "https://depot.dev/docs/github-actions/runner-types" },
  { name: "GitHub", change: ROUNDED * 0.006, url: "https://docs.github.com/en/billing/reference/actions-runner-pricing" },
];
const HIGHEST = Math.max(...PROVIDERS.map((p) => p.change));

// Instabox's Team plan, its largest listed one, on the same day. Every CI job is a start.
const INSTABOX = { hour: 0.017, included: 6_000, extra: 0.05, most: 30_000, url: "https://instabox.sh/docs/account/limits" };
const DAYS = 30;

/** What a month of `changes` costs on Instabox, and whether it allows that many starts a day. */
function instabox(changes: number) {
  const starts = changes * JOBS;
  const extra = Math.max(0, starts - INSTABOX.included * DAYS);
  return { total: (changes * EVERY * INSTABOX.hour) / 60 + extra * INSTABOX.extra, over: starts / DAYS > INSTABOX.most };
}

const VOLUMES = [10_000, 100_000, 1_000_000];
const count = (n: number) => Math.round(n).toLocaleString("en-US");
const usd = (n: number) => `$${count(n)}`;

/** What CI for a month of changes costs here and elsewhere, for as many as the visitor picks. */
export function CiPrice() {
  const section = useRef<HTMLElement>(null);
  const seen = useSeen(section);
  const reduced = useReducedMotion();
  const [changes, setChanges] = useState(100_000);
  const box = instabox(changes);
  return (
    <section ref={section} id="ci" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <Peek bot={BOTS.otto} side="right" activity="running" className="top-24" />
      <div className={`${WRAP} py-20 sm:py-28`}>
        <h2 className={`${H2} max-w-3xl tabular-nums`}>
          Run CI on {count(changes)} changes for {usd(PROVIDERS[0].change * changes)}.
        </h2>
        <p className="mt-5 max-w-xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
          roll runs only the CI your change needs. On our own code, that’s {Math.round(NEEDED)} minutes instead of {Math.round(EVERY)}.
        </p>
        <div role="group" aria-label="Changes a month" className="mt-8 grid max-w-md grid-cols-3 gap-2 text-[13px] font-medium">
          {VOLUMES.map((n) => (
            <button
              key={n}
              type="button"
              aria-pressed={changes === n}
              onClick={() => setChanges(n)}
              className="h-10 rounded-lg border border-line-2 bg-panel text-muted tabular-nums transition-colors hover:text-fg aria-pressed:border-fg aria-pressed:bg-fg aria-pressed:text-bg"
            >
              {n < 1_000_000 ? `${n / 1000}K` : `${n / 1_000_000}M`} a month
            </button>
          ))}
        </div>

        <dl className="mt-14 space-y-4 sm:mt-20 sm:space-y-2">
          {PROVIDERS.map(({ name, change, url }, i) => (
            <div key={name} className="grid items-center gap-y-1.5 sm:grid-cols-[7.5rem_1fr]">
              <dt className={`text-[15px] sm:text-[16px] ${url ? "text-muted" : "font-semibold"}`}>
                {url ? <a href={url} target="_blank" rel="noreferrer" className="transition-colors hover:text-fg">{name}</a> : name}
              </dt>
              <dd className="flex h-9 items-center gap-3 sm:h-11 sm:gap-4">
                <div
                  aria-hidden
                  className={`h-full shrink-0 overflow-hidden rounded-md ${url ? "bg-fg/[0.05] text-muted" : "bg-accent/25 text-accent"}`}
                  style={{
                    // The longest leaves room for its price.
                    width: seen || reduced ? `calc((100% - 7rem) * ${change / HIGHEST})` : "0%",
                    transition: reduced ? "none" : `width 1100ms cubic-bezier(0.23, 1, 0.32, 1) ${i * 70}ms`,
                  }}
                >
                  <Halftone level={url ? 25 : 75} />
                </div>
                <span className={`tabular-nums ${url ? "text-[16px] tracking-[-0.02em] text-muted sm:text-[18px]" : "text-[24px] font-semibold tracking-[-0.04em] sm:text-[32px]"}`}>{usd(change * changes)}</span>
              </dd>
            </div>
          ))}
          <div className="grid items-center gap-y-1.5 text-muted sm:grid-cols-[7.5rem_1fr]">
            <dt className="text-[15px] sm:text-[16px]">
              <a href={INSTABOX.url} target="_blank" rel="noreferrer" className="transition-colors hover:text-fg">Instabox</a>
            </dt>
            <dd className="text-[14px] tabular-nums sm:flex sm:h-11 sm:items-center">
              {usd(box.total)} with its start fees{box.over && ", and over its daily limit"}
            </dd>
          </div>
        </dl>

        <p className="mt-8 max-w-4xl text-[12.5px] leading-relaxed text-pretty text-muted">
          Estimated from 138 changes to roll’s own code in December 2026, at list prices on Dec 26 for Linux with 2 vCPUs, before free minutes and plan fees. The others run every job, and GitHub and Sengi round each job up to a minute. Boat’s and Instabox’s machines have 4 GB of memory, the rest 8 GB. Instabox is its Team plan under the limits it’s rolling out: every job is a start, each one past {count(INSTABOX.included)} a day costs 5¢, and it stops at {count(INSTABOX.most)} a day unless your contract says otherwise. A change to our code takes {JOBS}. What you save depends on your code.
        </p>
      </div>
    </section>
  );
}
