import { HOURS_A_MONTH } from "@/lib/sandbox-sizes";

/**
 * What 2 vCPUs and 4 GB cost an hour elsewhere: list prices, read on each provider's own page on
 * 31 Dec 2026, compute only. Daytona and Modal sell a physical core, which is 2 vCPUs.
 */
export const OTHER_SANDBOXES = [
  { name: "E2B", hourly: (2 * 0.000014 + 4 * 0.0000045) * 3600, url: "https://e2b.dev/pricing" },
  { name: "Daytona", hourly: 0.101 + 4 * 0.0162, url: "https://www.daytona.com/pricing" },
  { name: "Modal", hourly: (0.00003942 + 4 * 0.00000667) * 3600, url: "https://modal.com/pricing" },
];

/** A month that never sleeps, at an hour's price. */
export const allMonth = (hourly: number) => `$${(hourly * HOURS_A_MONTH).toFixed(2)}`;
