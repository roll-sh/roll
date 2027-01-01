/**
 * roll's plans, as the public pages have them: `crates/roll-billing/src/plans.rs` is what an account is held to, and
 * pricing.test.ts fails when the two differ. A signed-in person's own plan comes from the API (billing-api.ts).
 */
export interface Plan {
  id: "free" | "pro" | "team" | "scale";
  name: string;
  /** A month's price in dollars, which comes back as usage. */
  usd: number;
  /** What a month may cost past it unless somebody changes that: twice the price, and nothing on Free. */
  cap: number;
  /** Sandboxes awake at once, and in all. */
  awake: number;
  sandboxes: number;
  /** The largest sandbox, and the largest one on a machine of its own: [vCPUs, GB of memory]. */
  largest: [number, number];
  dedicated?: [number, number];
  /** The largest disk, in GB. */
  disk: number;
  /** Disk that sleeping sandboxes have for free, in GB kept all month. */
  asleepGb: number;
  /** Free CI minutes a month, of a job with 2 vCPUs, and the vCPUs jobs may use at once. */
  ciMinutes: number;
  ciVcpus?: number;
}

/** Whether somebody can buy a paid plan: true once billing is on at api.roll.sh (`GET /v1/billing/plans` answers 503 until then). */
export const PLANS_OPEN = false as boolean;
/** Sandboxes an account may have while billing is off (`ROLL_SANDBOX_MAX_PER_OWNER`'s default): plans' own limits come with billing. */
export const SANDBOXES_TODAY = 5;
/** Whether every customer has CI (`CiActionsOwners`, deploy/cloud/aws). */
export const CI_OPEN = false as boolean;

export const PLANS: readonly Plan[] = [
  { id: "free", name: "Free", usd: 0, cap: 0, awake: 1, sandboxes: 2, largest: [2, 4], disk: 8, asleepGb: 16, ciMinutes: 2_000, ciVcpus: 16 },
  { id: "pro", name: "Pro", usd: 20, cap: 40, awake: 25, sandboxes: 100, largest: [4, 16], dedicated: [4, 8], disk: 64, asleepGb: 40, ciMinutes: 4_000 },
  { id: "team", name: "Team", usd: 100, cap: 200, awake: 150, sandboxes: 1_000, largest: [8, 32], dedicated: [16, 64], disk: 256, asleepGb: 200, ciMinutes: 20_000 },
  { id: "scale", name: "Scale", usd: 500, cap: 1_000, awake: 750, sandboxes: 10_000, largest: [8, 32], dedicated: [16, 64], disk: 256, asleepGb: 1_000, ciMinutes: 100_000 },
];

export const PLAN = Object.fromEntries(PLANS.map((p) => [p.id, p])) as Record<Plan["id"], Plan>;

/** Hours a standard sandbox is awake for free each month (`FREE_INCLUDED`, crates/roll-billing/src/plans.rs). */
export const FREE_SANDBOX_HOURS = 20;

/** schema.org's offers: what a plan costs a month. */
export const planOffers = () => PLANS.map(({ name, usd }) => ({ "@type": "Offer", name, price: usd, priceCurrency: "USD", description: "a month" }));
