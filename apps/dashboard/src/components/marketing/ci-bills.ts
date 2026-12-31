import { CI_MINUTE } from "@/lib/ci-ran";

// One landed change of roll's own repository, 18 to 22 Dec 2026, averages of 138 (docs/code/ci-next.md): its
// jobs, the minutes of all of them, of only those the change could break, and of all when every job is rounded up
// to a minute, as GitHub bills.
const JOBS = 85;
export const EVERY = 56.6;
export const NEEDED = 17.1;
const ROUNDED = 96.3;

/** A month's price, and what it takes off: free minutes, or usage in dollars. */
type Plan = { price: number; minutes?: number; usage?: number };
const cheapest = (plans: readonly Plan[], minutes: number, rate: number) =>
  Math.min(...plans.map((p) => p.price + Math.max(0, Math.max(0, minutes - (p.minutes ?? 0)) * rate - (p.usage ?? 0))));

/**
 * On roll's paid plans (docs/billing.md; the free one stops when its minutes are used up): GitHub's jobs as they are,
 * every one of them (docs/code/ci-actions.md), or roll's own checks, which skip what a change can't break. No customer
 * has those yet (docs/code/ci-next.md, "The limit that matters most"), so their price always says "coming soon" and has the other beside it.
 */
export const onRoll = (changes: number, jobs: "every" | "needed") =>
  cheapest([{ price: 20, minutes: 4_000, usage: 20 }, { price: 100, minutes: 20_000, usage: 100 }, { price: 500, minutes: 100_000, usage: 500 }], (jobs === "every" ? EVERY : NEEDED) * changes, CI_MINUTE);

/**
 * InstaBox's plans: the starts a day in them, and the most it sells. Every job is a start, and one past the plan's is
 * $0.05. Its minutes are its machines' price: $0.004 a vCPU and $0.00225 a GiB an hour.
 */
const INSTABOX = [{ price: 20, starts: 500, most: 2_500 }, { price: 100, starts: 2_500, most: 12_500 }, { price: 500, starts: 6_000, most: 30_000 }];
export function onInstaBox(changes: number) {
  const aDay = (JOBS * changes) / 30;
  return INSTABOX.filter((p) => aDay <= p.most)
    .map((p) => {
      const starts = Math.max(0, aDay - p.starts) * 30 * 0.05;
      return { usd: starts + cheapest([{ price: p.price, usage: p.price }], EVERY * changes, (2 * 0.004 + 4 * 0.00225) / 60), starts };
    })
    .sort((a, b) => a.usd - b.usd)[0]!;
}

// Everybody else, for a Linux x64 minute on 2 vCPUs, from their own pages on 31 Dec 2026. None takes money for a start
// (on boat, only a CI job's is free).
export const onOthers = {
  jog: (changes: number) => cheapest([{ price: 0, minutes: 5_000 }], EVERY * changes, 0.0012),
  ubicloud: (changes: number) => cheapest([{ price: 0, usage: 2.5 }], EVERY * changes, 0.00125),
  boat: (changes: number) => cheapest([{ price: 20, usage: 20 }, { price: 100, usage: 105 }, { price: 250, usage: 268 }, { price: 500, usage: 545 }, { price: 1_000, usage: 1_110 }], EVERY * changes, 0.00175),
  blacksmith: (changes: number) => cheapest([{ price: 0, minutes: 3_000 }], EVERY * changes, 0.004),
  depot: (changes: number) => cheapest([{ price: 20, minutes: 2_000 }, { price: 200, minutes: 20_000 }], EVERY * changes, 0.006),
  github: (changes: number) => cheapest([{ price: 0, minutes: 2_000 }], ROUNDED * changes, 0.006),
};
