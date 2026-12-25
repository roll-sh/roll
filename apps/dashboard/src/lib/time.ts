/** Time formatting usable on the server and the client (pass `now` in Unix seconds). */

/**
 * How long ago, the one way every page says it (the agents surface excepted: T3's "5 min ago"):
 * "just now", then minutes, hours, days, months and years. A time in the future (a skewed clock)
 * is "just now".
 */
export function ago(ts: number, now: number) {
  const s = Math.max(0, Math.floor(now - ts));
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.max(1, Math.floor(s / 60))}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  const d = Math.round(s / 86400);
  if (d < 30) return `${d}d ago`;
  if (d < 365) return `${Math.round(d / 30)}mo ago`;
  return `${Math.round(d / 365)}y ago`;
}

/** Until a time in Unix milliseconds: "in 42m", "in 3d", or "expired". */
export function untilMs(ms: number, now = Date.now()) {
  const s = Math.floor((ms - now) / 1000);
  if (s <= 0) return "expired";
  if (s < 3600) return `in ${Math.max(1, Math.round(s / 60))}m`;
  if (s < 86400) return `in ${Math.round(s / 3600)}h`;
  return `in ${Math.round(s / 86400)}d`;
}

/** A moment to say "since": "24 Dec, 15:40" in the viewer's own words. */
export const momentMs = (ms: number) => new Date(ms).toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

/** The time of day of a moment in Unix seconds, "15:40" in the viewer's own words. */
export const timeOfDay = (s: number) => new Date(s * 1000).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });

/** `ago` for Unix milliseconds. */
export function agoMs(ms: number, now = Date.now()) {
  return ago(ms / 1000, now / 1000);
}

export function formatDate(ts: number) {
  return new Date(ts * 1000).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" });
}

export function formatDateTime(ts: number) {
  return new Date(ts * 1000).toLocaleString("en-US", {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
    timeZone: "UTC",
  });
}
