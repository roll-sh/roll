import { useMemo, useRef } from "react";
import { as, type Reading } from "./chart";
import type { Series } from "./numbers";

const units = [
  ["sec", 1],
  ["min", 60],
  ["hour", 3600],
  ["day", 86_400],
] as const;
/** The first unit in which `most` a second is at least 1. Less than one a day is said by the day. */
const unitFor = (most: number) => (most ? (units.find(([, s]) => most * s > 0.999) ?? units[3]) : units[0]);

/** A series the server keeps by the second. `bytes`: it's read as a size. `like`: another one it's compared with, and read in the unit of where that says something. */
export type Pace = Pick<Reading, "key" | "name" | "wrong"> & { bytes?: boolean; like?: string };
/** As the chart reads it: "36 / day" where a second of it would be 0.00042. The most in what's shown picks the unit for all of it. */
export function paced(numbers: Pick<Series, "series"> | null | undefined, { bytes, like, ...r }: Pace): Reading {
  const most = (key: string) => Math.max(0, ...(numbers?.series[key] ?? []).map((v) => v ?? 0));
  const own = most(r.key);
  const both = unitFor(Math.max(own, like ? most(like) : 0));
  const [unit, seconds] = own && own * both[1] < 0.1 ? unitFor(own) : both;
  const { read, ...how }: Omit<Reading, "key" | "name"> = bytes ? as.bytes : as.rate;
  return {
    ...r,
    ...how,
    from: (at) => at(r.key)! * seconds,
    read: (v, at) => [read(v, at).join(""), ` / ${unit}`],
    axis: (v) => read(v, () => null).join(""),
  };
}
/** The readings of a page's rates. Keep `of` outside the component. */
export function usePaced(numbers: Series | null | undefined, of: readonly Pace[]): readonly Reading[] {
  // While another range is on its way the chart still shows the last one, so this does too.
  const last = useRef(numbers);
  if (numbers) last.current = numbers;
  const shown = last.current;
  return useMemo(() => of.map((r) => paced(shown, r)), [shown, of]);
}
