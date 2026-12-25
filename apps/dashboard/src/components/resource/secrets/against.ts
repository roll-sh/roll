import { useState } from "react";
import { noticeFailed } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { FileDiff } from "@/lib/secrets-api";
import { useApi, type Project, type Secret } from "./data";
import { listed } from "./words";

/** One name of what was pasted that's already where it goes. */
export type There = { key: string; value: string; cells: Secret["cells"] };
/** What one environment said, and what it was asked about: another paste, folder or version is another question. */
type Answer = { of: string; diff: FileDiff };

/**
 * Which pasted names have another value where they already are. The server compares and says names
 * only. It's a look at values all the same, so nothing asks by itself, and it stands in Activity.
 */
export function useAgainst(project: string, of: Project, { text, path, into, there }: { text: string; path: string; into: readonly string[]; there: readonly There[] }) {
  const api = useApi(project);
  const [answers, setAnswers] = useState<Readonly<Record<string, Answer>>>({});
  const [busy, setBusy] = useState(false);
  const own = (env: string) => there.filter((t) => t.cells[env]);
  const question = (env: string) => JSON.stringify([text, path, own(env).map((t) => [t.key, t.cells[env]!.version])]);
  const open = into.filter((env) => of.opens(env) && own(env).length);
  const heard = (env: string) => (answers[env]?.of === question(env) ? answers[env].diff : undefined);
  const nameOf = (env: string) => of.envs.find((e) => e.slug === env)?.name ?? env;

  /** Where it's another value, or `null` where that isn't known everywhere it is. */
  const differs = (t: There) => {
    const at = into.filter((env) => t.cells[env]);
    const other = at.filter((env) => heard(env)?.changed.includes(t.key));
    return other.length || at.every((env) => heard(env)?.same.includes(t.key)) ? other : null;
  };
  const said = (t: There) => {
    const other = differs(t);
    if (!other) return into.some((env) => t.cells[env] && heard(env)) ? "Can't be compared" : null;
    if (!other.length) return "The same there";
    return other.length < into.length ? `Different in ${listed(other.map(nameOf))}` : "Different there";
  };
  const ask = async () => {
    setBusy(true);
    try {
      const all = await toDo("Compare what you pasted", () => Promise.all(open.map(async (env) => [env, { of: question(env), diff: await api.diffFile(env, { json: Object.fromEntries(own(env).map((t) => [t.key, t.value])), path }) }] as const)));
      setAnswers(Object.fromEntries(all));
    } catch (e) {
      noticeFailed("Couldn't compare them", e);
    }
    setBusy(false);
  };
  return { said, busy, other: there.filter((t) => differs(t)?.length).map((t) => t.key), asked: open.length > 0 && open.every(heard), ask: open.length ? ask : undefined };
}
