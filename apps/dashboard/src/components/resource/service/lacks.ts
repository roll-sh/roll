import { useMemo } from "react";
import type { Variables } from "@/lib/apps-api";
import { env as envPath } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";

/** By app: the names the one environment has and the other lacks. `null` where that couldn't be read. */
export type Lacks = Readonly<Record<string, string[] | null>>;

/** A link and roll itself give each environment what's its own, so those don't count. */
export function lacksOf(from: Variables["vars"], to: Variables["vars"]): string[] {
  const has = new Set(to.map((v) => v.name));
  return from.filter((v) => v.source !== "link" && v.source !== "roll" && !has.has(v.name)).map((v) => v.name);
}

const EVERY = 10_000;
/**
 * What `to` would go without if an app came to it from `from`: undefined until that was heard since these were asked for, as it
 * decides whether something goes. Names only, and nothing is started or opened for it.
 */
export function useLacks(apps: readonly string[], from: string, to: string): Lacks | undefined {
  const path = apps.length ? `lacks:${from}>${to}?of=${apps.join()}` : null;
  const asked = useMemo(() => ({ path, at: Date.now() }), [path]).at;
  const names = (id: string) =>
    Promise.all([from, to].map((e) => callQuiet<Variables>(`${envPath(id, e)}/variables`))).then(
      ([a, b]) => lacksOf(a.vars, b.vars),
      () => null,
    );
  const { value, error, at } = useKnown<Lacks>(path, { every: EVERY, read: async () => Object.fromEntries(await Promise.all(apps.map(async (id) => [id, await names(id)] as const))) });
  if (error) return Object.fromEntries(apps.map((id) => [id, null]));
  return at >= asked - EVERY / 2 ? value : undefined;
}
