import type { Environment } from "@/lib/secrets-api";

const at = (project: string) => `roll:secrets-into:${project}`;
/** Where somebody put the last one here, in this browser. */
const last = (project: string): string[] => {
  try {
    const was: unknown = JSON.parse(localStorage.getItem(at(project)) ?? "[]");
    return Array.isArray(was) ? was.filter((e) => typeof e === "string") : [];
  } catch {
    return [];
  }
};
export const wentInto = (project: string, envs: readonly string[]) => {
  try {
    localStorage.setItem(at(project), JSON.stringify(envs));
  } catch {
    // Asked again next time.
  }
};
/** Where a new one goes at first: the environment that was asked for, else where the last one went. Of several, none is guessed. */
export function startsIn(project: string, mine: readonly Pick<Environment, "slug">[], asked?: string | null): string[] {
  const all = mine.map((e) => e.slug);
  if (asked && all.includes(asked)) return [asked];
  const was = last(project).filter((e) => all.includes(e));
  return was.length ? was : all.length === 1 ? all : [];
}
