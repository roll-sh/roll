import type { Project, Secret } from "./data";
import { when } from "./words";

/**
 * Why something that gets values by itself was stopped: `disabled_why` and `paused_why`, taken apart.
 * The server writes them (cutoff.rs, envs.rs, backup.rs, syncs.rs); what isn't known here is said as it came.
 */
export type Stopped =
  | { is: "cut"; env: string; path: string; key?: string; why: string }
  | { is: "folder"; path: string }
  | { is: "credential"; key: string; by: string }
  | { is: "failing"; since: number; error: string }
  | { is: "restored"; empty: boolean }
  | { is: "other"; why: string };

export function stopped(why: string): Stopped {
  let m = /^cut off from ([^\s:]+):(\/\S*)(?: ([^\s:]+))?: ([\s\S]*)$/.exec(why);
  if (m) return { is: "cut", env: m[1], path: m[2], key: m[3], why: m[4].trim() };
  m = /^its folder (\S+) was deleted/.exec(why);
  if (m) return { is: "folder", path: m[1] };
  m = /^(\S+), the \S+ sync's credential, was changed by ([^,]+), who/.exec(why);
  if (m) return { is: "credential", key: m[1], by: m[2] };
  m = /^failing since (\d{4}-\d\d-\d\d) (\d\d:\d\d) UTC: ([\s\S]*?)(?:; an admin resumes it.*)?$/.exec(why);
  if (m) return { is: "failing", since: Date.parse(`${m[1]}T${m[2]}:00Z`), error: m[3] };
  if (why.startsWith("restored ")) return { is: "restored", empty: why.startsWith("restored without") };
  return { is: "other", why };
}

/** What it was cut off from, and which of those are still the value it could read. */
export function cutFrom(s: Extract<Stopped, { is: "cut" }>, at: number, of: Pick<Project, "secrets" | "envs">) {
  const env = of.envs.find((e) => e.slug === s.env)?.name ?? s.env;
  const all: Secret[] = of.secrets.filter((x) => (s.key ? x.path === s.path && x.key === s.key : x.path === s.path || s.path === "/" || x.path.startsWith(s.path + "/")) && x.cells[s.env]);
  const same = all.filter((x) => x.cells[s.env]!.updated_at <= at);
  const from = s.key ? `${s.key} in ${env}` : s.path === "/" ? env : `${s.path.slice(1)} in ${env}`;
  return { env, from, all, same, day: when(at) };
}
