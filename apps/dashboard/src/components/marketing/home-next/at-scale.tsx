import { SANDBOX_RATE } from "@/lib/marketing";
import { demoSandboxPrice } from "@/lib/sandbox-sizes";
import { BOTS } from "../bots";
import { CostRows, usd, type Cost } from "../cost-rows";
import { WRAP } from "../layout";
import { OTHER_SANDBOXES } from "../other-sandboxes";

/** The month that's compared: this many new sandboxes a day, each awake for half an hour, for 30 days. */
const A_DAY = 10_000;
const HOURS = A_DAY * 30 * 0.5;

/** What a plan leaves to pay: its price comes back as usage. */
const onPlan = (price: number, included: number, hourly: number) => price + Math.max(0, HOURS * hourly - included);

// Each on the plan that's cheapest for this month, from the price lists and limits of 31 Dec 2026. All but roll's:
// - roll: Scale, $500 with $500 of usage. It's the plan that starts so many a day (docs/billing.md). No fee per start.
// - Agent 37: no plan, no fee per start. $0.0011 a vCPU, $0.00096 a GB of memory, $0.00011 a GB of disk.
// - boat: the $2,000 plan, $2,250 of usage and 12,000 starts a day in it. The $1,000 one comes to $2,770.
// - InstaBox: Team, $500 with $500 of usage and 6,000 starts a day in it, $0.05 for each start past that.
const SCALE = 500;
const OURS = onPlan(SCALE, SCALE, SANDBOX_RATE.running.price_usd);
const OWN_VM = onPlan(SCALE, SCALE, demoSandboxPrice("vm", 2, 4, 8).running.price_usd);
const BOX_STARTS = (A_DAY - 6_000) * 30 * 0.05;
const KIND: Record<string, string> = { E2B: "a VM each", Daytona: "shared", Modal: "shared" };
const OTHERS: Cost[] = [
  { name: "Agent 37", what: "shared", usd: HOURS * (2 * 0.0011 + 4 * 0.00096 + 8 * 0.00011), url: "https://www.agent37.com/pricing" },
  { name: "roll", what: "a VM each", usd: OWN_VM, ours: true },
  { name: "boat", what: "a VM each", usd: onPlan(2_000, 2_250, 0.018), url: "https://boat.dev/pricing" },
  { name: "InstaBox", what: "a VM each", usd: onPlan(500, 500, 2 * 0.004 + 4 * 0.00225) + BOX_STARTS, starts: BOX_STARTS, url: "https://instabox.sh/pricing" },
  ...OTHER_SANDBOXES.map(({ name, hourly, url }) => ({ name, what: KIND[name], usd: HOURS * hourly, url })),
].sort((a, b) => a.usd - b.usd);

/** What thousands of sandboxes a day cost, here and elsewhere, with what some take for every start. */
export function AtScale() {
  return (
    <div className="pt-16 sm:pt-20">
      <div className={`${WRAP} cr-say`}>
        <h3>10,000 sandboxes a day? <br />{usd(OURS)} a month.</h3>
        <p className="text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
          Each one works for half an hour. Some companies also take money every time you start one. <strong className="font-medium text-fg">roll never does.</strong>
        </p>
      </div>
      <CostRows month="scale" ours={OURS} what="shared" others={OTHERS} label="The same month elsewhere" bot={BOTS.zed} />
    </div>
  );
}
