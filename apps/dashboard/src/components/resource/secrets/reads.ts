import { useKnown } from "@/lib/known";
import type { Insights } from "@/lib/secrets-api";
import { pathOf, read, type Secret } from "./data";
import { many, when } from "./words";

const DAY = 86_400_000;
export type Read = { env: string; times: number; last: number | null; by: string | null; /** How far back reads are known. */ since: number };

/** How often a name was read, where it's set: from Activity, so asking opens nothing and isn't recorded. The rest of its folder comes along, so the next secret says it at once. */
export function useReads(project: string, s: Secret, envs: readonly string[]) {
  const at = (env: string) => `${pathOf(project)}/environments/${encodeURIComponent(env)}/insights?path=${encodeURIComponent(s.path)}`;
  const all = useKnown<Insights[]>(envs.length ? `reads:${envs.map(at).join()}` : null, { every: 60_000, read: () => Promise.all(envs.map((e) => read<Insights>(at(e)))) });
  return all.value?.flatMap((i, n): Read[] => {
    const k = i.keys.find((k) => k.key === s.key);
    return k && envs[n] ? [{ env: envs[n], times: k.reads_30d, last: k.last_read_at, by: k.last_read_by, since: i.reads_since }] : [];
  });
}

/** "Read 214 times in 30 days, last by api in Production, 2h ago": what somebody wants to know before they delete it. */
export function sayReads(all: readonly Read[], { who, nameOf, added, now = Date.now() }: { who: (id: string) => string; nameOf: (env: string) => string; /** When it was made, if that's known. */ added?: number; now?: number }): string | undefined {
  if (!all.length) return undefined;
  const days = Math.max(1, Math.floor((now - Math.max(...all.map((r) => r.since))) / DAY));
  const last = all.filter((r) => r.last).sort((a, b) => b.last! - a.last!)[0];
  if (!last) return added && added > now - days * DAY ? "Nobody has read it yet" : `Nobody read it in ${many(days, "day")}`;
  const times = all.reduce((n, r) => n + r.times, 0);
  const where = all.length > 1 ? ` in ${nameOf(last.env)}` : "";
  const by = last.by && !last.by.startsWith("project:") ? ` by ${who(last.by)}` : " by another project";
  // Read through another folder or a preview, it has a last time and isn't counted.
  return times ? `Read ${times === 1 ? "once" : many(times, "time")} in ${many(Math.min(30, days), "day")}, ${times === 1 ? "" : "last "}${by.trim()}${where}, ${when(last.last!, now)}` : `Last read${by}${where}, ${when(last.last!, now)}`;
}
