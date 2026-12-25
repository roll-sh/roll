type Spot = { id: string; here: boolean; env: string; path: string; /** Its value's fingerprint, where this person may know it. */ fp?: string };

/**
 * Which places start ticked. Production's key and Staging's are often two: where it's known which one leaked,
 * it's that one's, whatever has the same value here, and the environment of the same name elsewhere.
 */
export function startsOn(spots: readonly Spot[], leaked: readonly { env: string; path: string }[]): ReadonlySet<string> {
  const those = spots.filter((s) => s.here && leaked.some((l) => l.env === s.env && l.path === s.path));
  if (!those.length) return new Set(spots.map((s) => s.id));
  const fps = new Set(those.map((s) => s.fp).filter(Boolean));
  const mine = spots.filter((s) => s.here && (those.includes(s) || (s.fp && fps.has(s.fp))));
  const envs = new Set(mine.map((s) => s.env));
  return new Set([...mine, ...spots.filter((s) => !s.here && envs.has(s.env))].map((s) => s.id));
}

/** The value that's being replaced: the places known to have it, and its fingerprints. `all`: no place has one this person can't tell. */
export type Old = { at: ReadonlySet<string>; fps: ReadonlySet<string>; all: boolean };
export function theOld(spots: readonly Spot[], leaked: readonly { env: string; path: string }[]): Old {
  const those = spots.filter((s) => s.here && leaked.some((l) => l.env === s.env && l.path === s.path));
  return { at: new Set(those.map((s) => s.id)), fps: new Set(those.flatMap((s) => s.fp || [])), all: those.length > 0 && those.every((s) => s.fp) };
}

/**
 * What a place that's left out holds, against the one that leaked. Said only from fingerprints this person may know
 * on both sides: anything else could let somebody think a place is safe that isn't.
 */
export function against(spot: Spot, old: Old): "same" | "other" | "unknown" {
  if (old.at.has(spot.id)) return "same";
  if (!spot.here || !spot.fp) return "unknown";
  if (old.fps.has(spot.fp)) return "same";
  return old.all ? "other" : "unknown";
}
