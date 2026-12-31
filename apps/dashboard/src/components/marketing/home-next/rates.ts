import { CI_MINUTE } from "@/lib/ci-ran";
import { SANDBOX_RATE } from "@/lib/marketing";

// The home page's two comparisons (sandbox-price.tsx, ci-price.tsx), the same numbers for one shop's month.

export const SANDBOX_HOUR = SANDBOX_RATE.running.price_usd;
/** Published compute rates, 22 Dec 2026. A competitor's disk may cost extra. */
export const SANDBOXES = [
  { name: "E2B", hourly: (0.000028 + 0.000018) * 3600, url: "https://e2b.dev/pricing" },
  { name: "Daytona", hourly: 2 * 0.0504 + 4 * 0.0162, url: "https://www.daytona.io/pricing" },
];

export const CHANGES = 100;
// Minutes of testing one landed change took on roll's own repository, 18 to 22 Dec 2026
// (docs/code/ci-next.md): every job, only those the change could break, and every
// job rounded up to a minute, as GitHub and Sengi bill.
const EVERY = 56.6;
const NEEDED = 17.1;
const ROUNDED = 96.3;
/** The jobs those minutes were spread over. */
const JOBS = 85;

// List prices for a Linux x64 minute on 2 vCPUs, read on each provider's own page on 26 Dec 2026.
// Where a page doesn't say how a job's minutes are rounded, they aren't. Instabox is its Team plan:
// this many changes stay within the starts it includes, so only its machines' time counts.
export const CI: { name: string; month: number; url?: string }[] = [
  { name: "roll", month: NEEDED * CI_MINUTE * CHANGES },
  { name: "Instabox", month: (EVERY / 60) * 0.017 * CHANGES, url: "https://instabox.sh/docs/account/limits" },
  { name: "Jog", month: EVERY * 0.0012 * CHANGES, url: "https://usejog.com/docs/pricing/" },
  { name: "Ubicloud", month: EVERY * 0.00125 * CHANGES, url: "https://ubicloud.com/docs/about/pricing" },
  { name: "Sengi", month: ROUNDED * 0.001 * CHANGES, url: "https://sengi.run/pricing" },
  { name: "Boat", month: EVERY * 0.00175 * CHANGES, url: "https://docs.boat.dev/ci" },
  { name: "Blacksmith", month: EVERY * 0.004 * CHANGES, url: "https://www.blacksmith.sh/pricing" },
  { name: "WarpBuild", month: EVERY * 0.004 * CHANGES, url: "https://www.warpbuild.com/pricing" },
  { name: "Depot", month: EVERY * 0.006 * CHANGES, url: "https://depot.dev/docs/github-actions/runner-types" },
  { name: "GitHub", month: ROUNDED * 0.006 * CHANGES, url: "https://docs.github.com/en/billing/reference/actions-runner-pricing" },
];

export const CI_COUNTED = {
  needed: NEEDED,
  how: `Estimated from 138 changes to roll’s own code in December 2026, at list prices on Dec 26 for Linux with 2 vCPUs, before free minutes and plan fees. roll runs only the jobs a change could break, ${Math.round(NEEDED)} minutes of them instead of ${Math.round(EVERY)}. The others run every job, and GitHub and Sengi round each job up to a minute. Boat’s and Instabox’s machines have 4 GB of memory, the rest 8 GB. Instabox is its Team plan: every job is a start, a change to our code takes ${JOBS} of them, and from about 2,100 changes a month its fees for starts come on top. What you save depends on your code.`,
};

export const usd = (n: number) => `$${n.toFixed(2)}`;
