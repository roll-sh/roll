import { useMemo, useRef } from "react";
import { ahead, askNow, sameEyes, useKnown, type Heard } from "@/lib/known";
import { numbersQuery, spendQuery, type NotMetered, type Numbers, type NumbersRange, type Spend } from "@/lib/numbers-api";
import { noRoute, unlessClosed } from "@/lib/not-open";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { Asked } from "./address";
import { begins } from "./trace";

/** What `/numbers` answers. */
export const RANGES: readonly NumbersRange[] = ["1h", "6h", "24h", "7d", "30d"];
/**
 * How long a chart can be. No `/numbers` goes back 90 days: a page has them only where its server says so in
 * another way, and asks for them by name (`useWindow(asked, usual, "90d")`, `<Ranges most="90d">`).
 */
export type Range = NumbersRange | "90d";
const LENGTHS: readonly Range[] = [...RANGES, "90d"];
/** How long each is, in seconds. */
export const SPAN: Readonly<Record<Range, number>> = { "1h": 3600, "6h": 21_600, "24h": 86_400, "7d": 604_800, "30d": 2_592_000, "90d": 7_776_000 };
/** Those up to `most` that something made at `since` (unix seconds) is old enough for: more than the one before would show. */
export function rangesTo(most: Range, since = 0): Range[] {
  const age = Date.now() / 1000 - since;
  return LENGTHS.slice(0, LENGTHS.indexOf(most) + 1).filter((_, i) => !i || age > SPAN[LENGTHS[i - 1]]);
}

/** A server that keeps no numbers, or none for this person yet: the page leaves the part out and still looks finished. */
export const none = Symbol("none");
export type OrNone<T> = T | typeof none;
async function orNone<T>(path: string): Promise<OrNone<T>> {
  // The same for every one of a product: "redis numbers".
  const [, , product, ...rest] = path.split("?")[0].split("/");
  try {
    return await unlessClosed(`${product} ${rest.at(-1)}`, () => callQuiet<T>(path));
  } catch (e) {
    if (noRoute(e) || (e instanceof ApiError && e.code === "numbers_off")) return none;
    throw e;
  }
}
export type Series = Numbers<string>;
export type Bill = Spend<string>;

/** What an address asks for: how long, when it ended if that's over, and the moment in it that it's about. */
export type Window<R extends Range = NumbersRange> = { range: R; to?: number; at?: number };
const moment = (s: string | undefined) => (s && /^\d{9,11}$/.test(s) ? Number(s) : undefined);
/**
 * A moment that's longer ago than the range shows has as much after it as before it. One that asks for longer than
 * `most`, the longest its page has, gets that.
 */
export function windowOf(asked: Asked, usual?: NumbersRange): Window;
export function windowOf(asked: Asked, usual: NumbersRange | undefined, most: Range): Window<Range>;
export function windowOf({ range: asked, to, at: about }: Asked, usual: NumbersRange = "24h", most: Range = "30d"): Window<Range> {
  const known = LENGTHS.find((r) => r === asked) ?? usual;
  const range = SPAN[known] > SPAN[most] ? most : known;
  const at = moment(about);
  // Before the last 90 days there's nothing, so those always end now.
  if (range === "90d") return { range, to: undefined, at };
  const now = Math.floor(Date.now() / 1000);
  return { range, to: moment(to) ?? (at && now - at > SPAN[range] ? Math.min(now, at + SPAN[range] / 2) : undefined), at };
}
export function useWindow(asked: Asked, usual?: NumbersRange): Window;
export function useWindow(asked: Asked, usual: NumbersRange | undefined, most: Range): Window<Range>;
export function useWindow({ range, to, at }: Asked, usual?: NumbersRange, most: Range = "30d"): Window<Range> {
  return useMemo(() => windowOf({ range, to, at }, usual, most), [range, to, at, usual, most]);
}

const inNumbers = (range: Range): range is NumbersRange => range !== "90d";
/** The same once, for a card on the canvas. */
export const numbersOf = (of: string, { range, to }: Window) => orNone<Series>(`${of}/numbers${numbersQuery(range, to)}`);
/**
 * The numbers of the resource at `of` (its own route, as `/v1/projects/prj_x/branches/br_y`), asked
 * again while somebody looks. A window that's over stands still. There are none of 90 days, so nothing is asked.
 */
export function useNumbers(of: string | null, { range, to }: Window<Range>): Heard<OrNone<Series>> {
  const path = of && inNumbers(range) ? `${of}/numbers${numbersQuery(range, to)}` : null;
  const every = to ? 0 : range === "1h" || range === "6h" ? 30_000 : range === "24h" ? 60_000 : 300_000;
  const heard = useKnown<OrNone<Series>>(path, { every, read: () => orNone<Series>(path!) });
  return of && !path ? { ...heard, value: none } : heard;
}
/**
 * The range a chart opens with: a day, or less where there's less than that to see, as on the first
 * day of a thing made at `since`, or of a server that keeps numbers. It stays while somebody looks.
 */
export function useUsual(of: string | null, since = 0): NumbersRange {
  const path = of && `${of}/numbers${numbersQuery("24h")}`;
  const { value } = useKnown<OrNone<Series>>(path, { read: () => orNone<Series>(path!) });
  const day = value === none ? undefined : value;
  const first = day?.awake.findIndex((a) => a !== null) ?? -1;
  const start = Math.max(since, day && first > 0 ? day.from + first * day.step_s : 0);
  const id = `${path} ${!!day}`;
  const kept = useRef<{ id: string; range: NumbersRange }>(undefined);
  if (kept.current?.id !== id) {
    const long = Date.now() / 1000 - start;
    kept.current = { id, range: (["1h", "6h"] as const).find((r) => long < SPAN[r]) ?? "24h" };
  }
  return kept.current.range;
}
/** What it cost each day of a month ("2026-11"), or of this one. `More` is what a product adds to it. */
export function useSpend<More = object>(of: string | null, month?: string): Heard<OrNone<(Bill & More) | NotMetered>> {
  type Answer = OrNone<(Bill & More) | NotMetered>;
  const path = of && `${of}/spend${spendQuery(month)}`;
  return useKnown<Answer>(path, { every: 300_000, read: () => orNone(path!) as Promise<Answer> });
}
/** The same, before somebody asks: for `before`, and for a range that's pointed at. */
export function numbersAhead(of: string, { range, to }: Window<Range> = { range: "24h" }) {
  if (!inNumbers(range)) return;
  const path = `${of}/numbers${numbersQuery(range, to)}`;
  ahead(path, () => orNone(path));
}
/**
 * The numbers of something the address only has the name of, asked for at once. Whoever learns whose
 * they are hands them over: `numbersSoon("…/branches/main", window)("…/branches/br_1")`.
 */
export function numbersSoon(of: string, { range, to }: Window) {
  const which = `/numbers${numbersQuery(range, to)}`;
  const same = sameEyes();
  const came = orNone<Series>(of + which);
  came.catch(() => {});
  return (is: string) => {
    // It didn't work by that name: asked as always.
    if (same()) askNow(() => ahead(is + which, () => came.catch(() => orNone<Series>(is + which))));
  };
}
export function spendAhead(of: string) {
  const path = `${of}/spend`;
  ahead(path, () => orNone(path));
}

/** What was counted since it was made, and a little before. Nothing was there then, which isn't a count of nothing. */
export function sinceMade(numbers: Series, since = 0): Series {
  const { from, step_s, awake, series } = numbers;
  const made = Math.floor((since - from) / step_s);
  if (made <= 0 || made >= awake.length) return numbers;
  const start = begins(from, from + awake.length * step_s, since, step_s);
  const first = (start - from) / step_s;
  const cut = (of: readonly (number | null)[]) => of.slice(first).map((n, i) => (first + i < made ? null : n));
  return { ...numbers, from: start, awake: cut(awake), series: Object.fromEntries(Object.entries(series).map(([key, of]) => [key, of && cut(of)])) };
}

/** Why a step has no value: it slept, nobody knows, or it was awake with nothing to measure (no p95 without a query). */
export function gapAt(numbers: Series, i: number): "asleep" | "unknown" | "nothing" {
  const awake = numbers.awake[i];
  return awake === 0 ? "asleep" : awake ? "nothing" : "unknown";
}
/** It ended so many steps ago that it's more than a reading on its way: those take a minute or two, and the last step isn't over. */
export const isOld = ({ awake, step_s }: Pick<Series, "awake" | "step_s">, i: number) => (awake.length - 1 - i) * step_s > Math.max(300, 2 * step_s);
/**
 * Where it ran and none of `keys` has a value, nobody measured it. That's not known then, and not that
 * there was nothing to measure. The last minutes of one that's measured are only on their way.
 */
export function measured(numbers: Series, keys: readonly string[]): Series {
  const has = numbers.awake.map((_, i) => keys.some((key) => (numbers.series[key]?.[i] ?? null) !== null));
  const last = has.lastIndexOf(true);
  const coming = last >= 0 && !isOld(numbers, last);
  const awake = numbers.awake.map((a, i) => (a && !has[i] && !(coming && i > last) ? null : a));
  return awake.every((a, i) => a === numbers.awake[i]) ? numbers : { ...numbers, awake };
}
/**
 * Where a series stands now. Its last step is what the thing has right now. Where that couldn't be read
 * it's the last one there is; when it sleeps now, or there's none at all, it's the last step. `runs`: it's
 * known to, whatever its last step says.
 */
export function newest(numbers: Series, values: readonly (number | null)[], runs?: boolean): number {
  const last = numbers.awake.length - 1;
  const heard = numbers.awake[last] === 0 && !runs ? -1 : values.findLastIndex((v) => v !== null);
  return heard < 0 ? last : heard;
}
/** For a question that says what's known: null when nobody knows, or it takes longer than somebody who pressed should wait. */
export const inHand = <T,>(asked: Promise<T>): Promise<T | null> => Promise.race([asked.catch(() => null), new Promise<null>((late) => setTimeout(late, 600, null))]);
/**
 * What a series says now, for a question that names a number. Only a 0 in its last minute is none: a
 * series that ends in null, or isn't there, wasn't read yet, as in the first minutes after something woke.
 * `beside` is one that's read in the same moments: where that was, and this isn't there, there's nothing to count.
 */
export async function nowOf(of: string, key: string, beside?: string): Promise<number | null> {
  const numbers = await inHand(numbersOf(of, { range: "1h" }));
  if (!numbers || numbers === none) return null;
  const { [key]: values, [beside ?? ""]: other } = numbers.series;
  return values ? (values.at(-1) ?? null) : other?.slice(0, -3).some((v) => v !== null) ? 0 : null;
}
/** About how much was counted since a moment. Null where nobody counts it, or didn't all of that time: a part of it would read as all. */
export async function countedSince(of: string, key: string, since: number): Promise<number | null> {
  const range = RANGES.find((r) => Date.now() / 1000 - since < SPAN[r]) ?? "30d";
  const numbers = await numbersOf(of, { range });
  if (numbers === none || !numbers.series[key]) return null;
  const { from, to, step_s, series, awake } = numbers;
  // Asleep, nothing was. Awake with no count, or not known at all, it's missing, but for the last minutes, which are on their way.
  const missing = (n: number | null, i: number) => n === null && awake[i] !== 0 && from + (i + 1) * step_s > since && isOld(numbers, i);
  if (since < from || series[key]!.some(missing)) return null;
  return series[key]!.reduce((all: number, second, i) => {
    const start = from + i * step_s;
    return all + (second ?? 0) * Math.max(0, Math.min(start + step_s, to) - Math.max(start, since));
  }, 0);
}
/** Of what a page can show, in its order, what this answer has. The first is the open chart. */
export const counted = <R extends { key: string }>(numbers: Series, readings: readonly R[]): R[] => readings.filter((r) => numbers.series[r.key]);
