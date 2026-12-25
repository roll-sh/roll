import type { Look } from "@/lib/look";
import { agoMs } from "@/lib/time";
import { baseOf, failing, read as ask, type Fn } from "./data";

/** How Tasks stands: how many functions' last run ended failed. */
export function lookOf(fns: readonly Pick<Fn, "last">[]): Look {
  const bad = fns.filter(failing).length;
  return bad ? { says: `${bad} ${bad > 1 ? "functions fail" : "function fails"}`, tone: "bad", many: bad, at: { place: "failed" } } : { says: "Ready", tone: "good" };
}

/** For its card, with the two numbers its list doesn't have. */
export async function read(ref: string): Promise<Look & { stats: [string, string][] }> {
  const fns = await ask.functions(baseOf(ref));
  const last = Math.max(0, ...fns.map((f) => f.last?.at ?? 0));
  return { ...lookOf(fns), stats: [["functions", String(fns.length)], ...(last ? [["last run", agoMs(last)] as [string, string]] : [])] };
}
