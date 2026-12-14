/**
 * The release a release's "Changes since" compares from: the newest published one before it by
 * version when both tags are versions (`v1.2.4`, cut after `v2.0.0`, is since `v1.2.3`), else the
 * one made before it. Pure, so it's unit-tested.
 */

import type { Release } from "./code-api";

type Version = [number, number, number, string | null];

/** `v1.2.3`, `1.2`, `release-1.2.3-rc.1` → its numbers and pre-release; null when it isn't one. */
function version(tag: string): Version | null {
  const m = /(\d+)\.(\d+)(?:\.(\d+))?(?:-([0-9A-Za-z.-]+))?$/.exec(tag);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3] ?? 0), m[4] ?? null] : null;
}

function compare(a: Version, b: Version): number {
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return (a[i] as number) - (b[i] as number);
  // A pre-release comes before its release.
  if (a[3] === b[3]) return 0;
  if (a[3] === null) return 1;
  if (b[3] === null) return -1;
  return a[3] < b[3] ? -1 : 1;
}

/** `releases` newest made first (as the API lists them); `i` the release asked about. */
export function sinceTag(releases: readonly Release[], i: number): string | null {
  const r = releases[i];
  const published = releases.filter((o, j) => j !== i && !o.draft && o.changeset);
  const mine = version(r.tag);
  if (mine) {
    let best: [Version, string] | null = null;
    for (const o of published) {
      const v = version(o.tag);
      if (v && compare(v, mine) < 0 && (!best || compare(v, best[0]) > 0)) best = [v, o.tag];
    }
    if (best) return best[1];
  }
  return releases.slice(i + 1).find((o) => !o.draft && o.changeset)?.tag ?? null;
}
