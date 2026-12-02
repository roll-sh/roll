/** roll search's point-in-time history: how far back a cluster can be reset or branched. */

/** The earliest moment (Unix seconds) a cluster can be reset or branched to: its history window
 * back from `now`, but never before it was made or last restored after a delete, nor before what
 * the server said it can go back to (`restorable_from`: a window that grew keeps nothing older
 * than what the shorter one kept). Equal to `now` when it keeps no history. */
export function earliestMoment(
  c: { created_at: number; restored_at?: number | null; history_window_s: number; restorable_from?: number | null },
  now: number,
) {
  return Math.min(now, Math.max(now - c.history_window_s, c.created_at, c.restored_at ?? 0, c.restorable_from ?? 0));
}

/** History windows the settings offer, in seconds. */
const STEPS = [0, 3600, 6 * 3600, 86_400, 3 * 86_400, 7 * 86_400, 14 * 86_400, 30 * 86_400, 90 * 86_400];

/** The windows a cluster may pick: the steps up to `max`, `max` itself, and the one it has. */
export function historyChoices(max: number, current: number | null) {
  const out = new Set(STEPS.filter((s) => s <= max));
  out.add(max);
  if (current != null) out.add(current);
  return [...out].sort((a, b) => a - b);
}

/** A window in words: "none", "6 hours", "14 days". */
export function windowWords(s: number) {
  const unit = (n: number, w: string) => `${n} ${w}${n === 1 ? "" : "s"}`;
  if (s <= 0) return "none";
  if (s % 86_400 === 0) return unit(s / 86_400, "day");
  if (s % 3600 === 0) return unit(s / 3600, "hour");
  if (s % 60 === 0) return unit(s / 60, "minute");
  return unit(s, "second");
}

/** How long until `at` (Unix seconds), as "in 23h"; "now" once it's due. */
export function inTime(at: number, now: number) {
  const s = Math.floor(at - now);
  if (s < 60) return "now";
  if (s < 3600) return `in ${Math.floor(s / 60)}m`;
  if (s < 86_400) return `in ${Math.floor(s / 3600)}h`;
  return `in ${Math.floor(s / 86_400)}d`;
}
