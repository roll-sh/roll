import { useState } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import { CI_MINUTE } from "@/lib/ci-ran";
import { BOTS } from "./bots";
import { CiJobs } from "./ci-jobs";
import { CostRows, usd } from "./cost-rows";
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
// List prices for a Linux x64 minute on 2 vCPUs, read on each provider's own page on 31 Dec 2026.
const ELSEWHERE = [
  { name: "Jog", change: EVERY * 0.0012, url: "https://usejog.com/pricing" },
  { name: "Ubicloud", change: EVERY * 0.00125, url: "https://ubicloud.com/docs/about/pricing" },
  { name: "Blacksmith", change: EVERY * 0.004, url: "https://www.blacksmith.sh/pricing" },
  { name: "Depot", change: EVERY * 0.006, url: "https://depot.dev/docs/github-actions/runner-types" },
  { name: "GitHub", change: ROUNDED * 0.006, url: "https://docs.github.com/en/billing/reference/actions-runner-pricing", Mark: GitHubMark },
];
const VOLUMES = [100, 1_000, 10_000];
const count = (n: number) => n.toLocaleString("en-US");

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

function Cost() {
  const [changes, setChanges] = useState(1_000);
  const month = `${count(changes)} changes`;
  return (
    <div>
      <div className={`${WRAP} cr-say`}>
        <h2 className={H2}>Checking {month} costs {usd(OURS * changes)} on roll.</h2>
        <div>
          <p className="text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            Every time you change your code, tests make sure nothing broke. This is what a month of them costs.
          </p>
          <div role="group" aria-label="Changes a month" className="ck-picks">
            {VOLUMES.map((n) => (
              <button key={n} type="button" aria-pressed={changes === n} onClick={() => setChanges(n)} className={`ck-pick ${FOCUS}`}>{count(n)}</button>
            ))}
            <span aria-hidden>changes a month</span>
          </div>
        </div>
      </div>
      <CostRows month={month} ours={OURS * changes} others={ELSEWHERE.map((o) => ({ ...o, usd: o.change * changes }))} label={`${month} elsewhere`} bot={BOTS.otto} />
    </div>
  );
}
