import type { Finding } from "./secrets-api";

/**
 * The findings to fix now: open (nobody dismissed them) and `critical` or `serious`. The Health
 * tab's count, the sidebar's badge and Home all show these, as `roll secrets health` fails on them.
 */
export function toFix(found: Finding[]): Finding[] {
  return found.filter((f) => !f.dismissed && f.level !== "warning");
}
