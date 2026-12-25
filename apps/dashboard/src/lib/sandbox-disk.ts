/**
 * A sandbox's disk (docs/code/agents.md, "Room on the disk"): it gets larger by itself as it runs
 * low, up to what its owner allows, and at once when they ask. What's offered and what it costs.
 */

import type { SandboxInfo } from "./agents-api";
import { HOURS_A_MONTH } from "./sandbox-sizes";
import type { Sandbox } from "./sandboxes-api";

const STEPS = [8, 16, 32, 64, 100, 128, 192, 256];

/** The sizes to pick from, from `from` up to `to`, both always among them. */
export function diskSteps(from: number, to: number): number[] {
  return [...new Set([from, ...STEPS.filter((n) => n > from && n < to), Math.max(from, to)])];
}

/** Whether it still gets larger by itself. */
export const diskGrows = (info: SandboxInfo | null) => !!info?.disk && info.disk.max_gb > info.disk.gb;

/** What `gb` of its disk come to a month, in US dollars; `null` before it's priced or where it's free. */
export function diskMonthly(sb: Sandbox, gb: number): number | null {
  const hour = sb.hourly?.stopped.price_usd;
  return hour && sb.size.disk_gb ? (hour / sb.size.disk_gb) * gb * HOURS_A_MONTH : null;
}
