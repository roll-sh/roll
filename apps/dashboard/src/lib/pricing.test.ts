import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "vitest";
import { CI_MINUTE } from "./ci-ran";
import { PLANS } from "./plans";
import { billOn, bills, type Month } from "./pricing";
import { MACHINE_RATES } from "./sandbox-sizes";

const month = (m: Partial<Month>): Month => ({ bots: 0, hours: 0, size: "standard", visits: 0, ci: 0, ...m });
const best = (m: Partial<Month>) => bills(month(m)).best;

test("the public plans and rates are the ones accounts are billed by", () => {
  const rust = (file: string) => readFileSync(join(__dirname, "../../../../crates/roll-billing/src", file), "utf8").replace(/\/\/.*$/gm, "").replace(/[\s_]/g, "");
  const code = rust("plans.rs");
  const pair = (p?: readonly number[]) => (p ? `(${p.join(",")})` : "None");
  for (const p of PLANS) {
    if (p.id === "free") {
      expect(code).toContain(`maxdiskgb:Some(${p.disk}),..quotas(${p.awake},${p.sandboxes},2,20,${pair(p.largest)},None,0)`);
      expect(code).toContain(`"free","Free",0,FREEINCLUDED,${p.asleepGb},CapDefault::Included,false,free,(${p.ciMinutes},Some(${p.ciVcpus})),`);
      continue;
    }
    const at = code.indexOf(`"${p.id}","${p.name}",usd(${p.usd}),usd(${p.usd}),${p.asleepGb},CapDefault::TwicePrice,true,disk(${p.disk},quotas(${p.awake},${p.sandboxes},`);
    expect(at, p.id).toBeGreaterThan(0);
    const rest = code.slice(at, at + 220);
    expect(rest).toContain(`,${pair(p.largest)},Some(${pair(p.dedicated)}),`);
    expect(rest).toContain(`(${p.ciMinutes},None),`);
    expect(p.cap).toBe(2 * p.usd);
  }
  const n = (usd: number) => `n(${Math.round(usd * 10_000)})`;
  for (const [tier, r] of Object.entries(MACHINE_RATES)) expect(rust("machines.rs")).toContain(`${tier}:TierRates{vcpu:${n(r.vcpu)},memorygb:${n(r.memoryGb)},diskgb:${n(r.diskGb)},}`);
  expect(rust("ci.rs")).toContain(`NANOSPERVCPUMS:Nanos=${Math.round((CI_MINUTE / 2 / 60_000) * 1e9)};`);
});

test("a month goes on the plan that holds it for the least", () => {
  expect(best({})).toMatchObject({ plan: { id: "free" }, usd: 0 });
  expect(best({ bots: 1, hours: 20, visits: 1_000, ci: 2_000 })!.plan.id).toBe("free");
  // Past any one of Free's limits it's Pro, whose price covers what's used.
  for (const m of [{ bots: 2, hours: 10 }, { bots: 1, hours: 21 }, { bots: 1, hours: 5, size: "large" as const }, { visits: 100_000 }, { ci: 2_001 }]) expect(best(m)!.plan.id).toBe("pro");
  expect(best({ bots: 1, hours: 730 })).toMatchObject({ plan: { id: "pro" }, usd: 20, over: 0 });
  // What's above it is paid at list price: ten large ones that never sleep are $96.36.
  expect(best({ bots: 10, hours: 730, size: "large" })!.usd).toBeCloseTo(96.36, 2);
  // At the same price the larger plan, which has more in it and a higher cap.
  expect(best({ bots: 15, hours: 730, size: "xlarge" })!.plan.id).toBe("team");
  // More at once than Pro has, and enough CI that Team's free minutes save more than it costs.
  expect(best({ bots: 26, hours: 20 })!.plan.id).toBe("team");
  expect(best({ ci: 100_000 })!.plan.id).toBe("team");
  expect(bills(month({ bots: 751, hours: 1 })).best).toBeUndefined();
  // Ten sleeping standard sandboxes are 80 GB: 40 more than Pro has for free, at 7.3 cents.
  expect(billOn(PLANS[1], month({ bots: 10 })).uses.asleep).toBeCloseTo(40 * 0.073, 3);
});
