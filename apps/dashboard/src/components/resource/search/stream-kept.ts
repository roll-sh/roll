/** What a cluster has for every data stream in it: the longest any may keep, and how long one keeps that says nothing itself. */
export type Limits = { longest?: string; usual?: string };
/** A stream's own lifecycle. None, or one that's off, deletes nothing whatever the cluster says. */
export type Lifecycle = { enabled?: boolean; data_retention?: string } | undefined;

const LENGTHS = ["1d", "7d", "30d", "90d", "365d"];
/** It deletes nothing now. Choosing anything turns that on. */
export const OFF = "off";

const UNITS: Record<string, [ms: number, one: string]> = { d: [86_400_000, "day"], h: [3_600_000, "hour"], m: [60_000, "minute"], s: [1000, "second"], ms: [1, "millisecond"] };
const parts = (v: string) => {
  const m = /^([\d.]+)(d|h|m|s|ms)$/.exec(v);
  return m && { n: Number(m[1]), ms: UNITS[m[2]][0], one: UNITS[m[2]][1] };
};
export function lengthOf(v: string | undefined) {
  const p = v && parts(v);
  return p ? p.n * p.ms : Infinity;
}
export function inWords(v: string | undefined) {
  if (!v) return "Forever";
  if (v === "365d") return "1 year";
  const p = parts(v);
  return p ? `${p.n} ${p.one}${p.n === 1 ? "" : "s"}` : v;
}

/** How long it really keeps what's written, with `own` as its own setting ("" for none). */
export const inEffect = (own: string, { longest, usual }: Limits): string | undefined => (own ? (lengthOf(longest) < lengthOf(own) ? longest : own) : (usual ?? longest));

/** What's chosen, what can be, and whose word it is where it isn't the stream's own. */
export function keptOf(lifecycle: Lifecycle, limits: Limits) {
  const { longest, usual } = limits;
  if (!lifecycle || lifecycle.enabled === false) return { value: OFF, lasts: undefined, options: [[OFF, "Forever"] as const, ...choices(limits)], says: "" };
  const own = lifecycle.data_retention ?? "";
  const lasts = inEffect(own, limits);
  const capped = !!own && lasts !== own;
  const options = choices(limits);
  if (own && !options.some(([v]) => v === own)) options.push([own, capped ? `${inWords(lasts)}, the longest here` : inWords(own)]);
  const says = capped
    ? `It's set to ${inWords(own)}, but this cluster keeps no stream longer than ${inWords(longest)}.`
    : own || !lasts
      ? ""
      : usual
        ? "Set for the whole cluster, for every stream that has no length of its own."
        : "This cluster keeps no stream longer than that.";
  return { value: own, lasts, options, says };
}

/** The lengths that would hold. "" leaves it to the cluster. */
function choices(limits: Limits): (readonly [string, string])[] {
  const left = inEffect("", limits);
  return [["", left ? `${inWords(left)}, as the cluster says` : "Forever"], ...LENGTHS.filter((v) => lengthOf(v) <= lengthOf(limits.longest)).map((v) => [v, inWords(v)] as const)];
}
