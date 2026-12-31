import { useState } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import { BOTS } from "./bots";
import { EVERY, NEEDED, onInstaBox, onOthers, onRoll } from "./ci-bills";
import { CiJobs } from "./ci-jobs";
import { CostRows, usd, type Cost } from "./cost-rows";
import { H2, WRAP } from "./layout";
import { FOCUS } from "./nav-panels";
import "./ci-price.css";

/** Everybody's month, the cheapest first. */
function elsewhere(changes: number): Cost[] {
  const box = onInstaBox(changes);
  return [
    { name: "Jog", usd: onOthers.jog(changes), url: "https://usejog.com/pricing" },
    { name: "Ubicloud", usd: onOthers.ubicloud(changes), url: "https://ubicloud.com/docs/about/pricing" },
    { name: "boat", usd: onOthers.boat(changes), url: "https://docs.boat.dev/ci#cost" },
    { name: "Blacksmith", usd: onOthers.blacksmith(changes), url: "https://www.blacksmith.sh/pricing" },
    { name: "Depot", usd: onOthers.depot(changes), url: "https://depot.dev/pricing" },
    { name: "InstaBox", usd: box.usd, starts: box.starts, url: "https://instabox.sh/docs/account/limits#starts" },
    { name: "GitHub", usd: onOthers.github(changes), url: "https://docs.github.com/en/billing/reference/actions-runner-pricing", Mark: GitHubMark },
  ].sort((a, b) => a.usd - b.usd);
}
const VOLUMES = [1_000, 3_000, 10_000];
const count = (n: number) => n.toLocaleString("en-US");

/** What a month of CI costs here and elsewhere, and why: only the jobs a change could break run. */
export function CiPrice() {
  return (
    <section id="ci" className="relative scroll-mt-16 overflow-hidden border-t border-line pt-12 pb-16 sm:pt-20 sm:pb-20">
      <Costs />
      <CiJobs needed={NEEDED} every={EVERY} />
      <div className={WRAP}>
        <p className="ck-note">
          Our estimate from 138 changes to roll’s own code in December 2026. A change there has 85 short jobs, 57 minutes in all, and every one is counted, here and elsewhere. Only the row for roll’s checks leaves out the jobs a change can’t break: 17 minutes are left, from running those changes again on paper. Prices are the lists of Dec 31 for Linux with 2 vCPUs, each company on its cheapest plan for one person, free minutes taken off. GitHub rounds each job up to a minute. On InstaBox every job is a start, and past the plan’s 6,000 a day each is $0.05. roll never charges for a start. boat and InstaBox have 4 GB of memory at these prices. A minute on Jog costs the same as on roll, and a minute on InstaBox less. What you pay depends on your code: fewer, longer jobs need fewer starts. The shop is an example. CI on roll isn’t open to everyone yet.
        </p>
      </div>
    </section>
  );
}

function Costs() {
  const [changes, setChanges] = useState(3_000);
  const month = `${count(changes)} changes`;
  const ours = onRoll(changes, "every");
  const checks = onRoll(changes, "needed");
  return (
    <div>
      <div className={`${WRAP} cr-say`}>
        <h2 className={H2}>Checking {month} costs {usd(ours)} on roll.</h2>
        <div>
          <p className="text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            Every time you change your code, tests make sure nothing broke. This is a month of them, with your GitHub CI moved over as it is. <strong className="font-medium text-fg">With roll’s own checks, coming soon, it’s {usd(checks)}</strong>: they skip what a change can’t break.
          </p>
          <div role="group" aria-label="Changes a month" className="ck-picks">
            {VOLUMES.map((n) => (
              <button key={n} type="button" aria-pressed={changes === n} onClick={() => setChanges(n)} className={`ck-pick ${FOCUS}`}>{count(n)}</button>
            ))}
            <span aria-hidden>changes a month</span>
          </div>
        </div>
      </div>
      <CostRows month={month} ours={ours} what="Your GitHub CI" others={[{ name: "roll", what: "Its own checks, soon", usd: checks, ours: true }, ...elsewhere(changes)]} label={`${month}, other ways`} bot={BOTS.otto} />
    </div>
  );
}
