import type { Look } from "@/lib/look";
import { groups, inTrouble, type Groups } from "./data";

/** How a stream stands, from who reads it. */
export function lookOf(all: Groups): Look {
  const bad = inTrouble(all);
  if (!bad.length) return { says: "Ready", tone: "good" };
  return { says: bad.length > 1 ? `${bad.length} groups are behind` : `${bad[0].id} is behind`, short: bad.length > 1 ? `${bad.length} groups behind` : "1 group behind", tone: "bad", many: bad.length, at: { place: "groups", item: bad[0].id } };
}

/** For its card. */
export const read = async (ref: string) => lookOf(await groups(ref, true));
