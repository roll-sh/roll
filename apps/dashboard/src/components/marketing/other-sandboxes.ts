import { SANDBOX_RATE } from "@/lib/marketing";

/**
 * What 2 vCPUs and 4 GB cost an hour elsewhere: list prices, read on each provider's own page on
 * 31 Dec 2026, compute only. Daytona and Modal sell a physical core, which is 2 vCPUs. The page
 * never shows these amounts, since somebody would take them for roll's: only `timesOurs`.
 */
export const OTHER_SANDBOXES = [
  { name: "E2B", hourly: (2 * 0.000014 + 4 * 0.0000045) * 3600, url: "https://e2b.dev/pricing" },
  { name: "Daytona", hourly: 0.101 + 4 * 0.0162, url: "https://www.daytona.com/pricing" },
  { name: "Modal", hourly: (0.00003942 + 4 * 0.00000667) * 3600, url: "https://modal.com/pricing" },
];

/** How many of roll's hours, disk included, one of theirs pays for. */
export const timesOurs = (hourly: number) => Math.floor(hourly / SANDBOX_RATE.running.price_usd);
