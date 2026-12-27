import type { ChangeDetail } from "@/lib/secrets-api";
import type { Secret } from "./data";
import { listed } from "./words";

/** `linked`: of what comes back, the names that are linked again. */
type Changes = { older: string[]; back: string[]; gone: string[]; linked: string[] };

/**
 * What going back to just before a change does to each name, from how the environment stood right
 * after it. Told by versions, so also where the values themselves are nobody's to see.
 */
export function wayBack(change: Pick<ChangeDetail, "items" | "state">, env: string, secrets: readonly Secret[]): Changes {
  const at = (x: { path: string; key: string }) => (x.path === "/" ? "" : x.path) + "/" + x.key;
  const out: Changes = { older: [], back: [], gone: [], linked: [] };
  const now = new Map(secrets.flatMap((s) => (s.cells[env]?.source === "own" ? [[at(s), { ...s.cells[env]!, key: s.key }] as const] : [])));
  const then = new Map((change.state ?? []).map((r) => [at(r), r]));
  const its = new Map(change.items.filter((i) => i.type === "shared").map((i) => [at(i), i]));
  for (const id of new Set([...then.keys(), ...its.keys(), ...now.keys()])) {
    const [is, was, item] = [now.get(id), then.get(id), its.get(id)];
    const key = (is ?? was ?? item)!.key;
    // Before a change to its link it's only sure where that change took the link out.
    const linked = item ? item.what.includes("link") && !was?.link : !!was?.link;
    const existed = item ? !item.what.includes("added") : !!was;
    if (existed && linked && !(is?.link && was?.link && is.link.kind === was.link.kind && is.link.ref === was.link.ref)) out.linked.push(key);
    if (!existed) {
      if (is) out.gone.push(key);
    } else if (!is) out.back.push(key);
    // A login roll manages isn't taken back: the one from then doesn't work any more.
    else if (is.link?.mode === "managed" && (!was?.link || was.link.ref === is.link.ref)) continue;
    else {
      const fp = item ? item.from_fp : was!.fp;
      const same = fp && is.fp ? fp === is.fp : !item && was!.version === is.version;
      if (!same) out.older.push(key);
    }
  }
  return out;
}

const some = (names: readonly string[]) => (names.length > 4 ? `${names.slice(0, 3).join(", ")} and ${names.length - 3} more` : listed(names));
/** The same as sentences, for the question before it's done. */
export const backSays = ({ older, back, gone }: Omit<Changes, "linked">) =>
  [
    older.length && `${some(older)} ${older.length === 1 ? "gets its older value" : "get their older values"}.`,
    back.length && `${some(back)} ${back.length === 1 ? "comes" : "come"} back.`,
    gone.length && `${some(gone)} ${gone.length === 1 ? "is" : "are"} deleted.`,
  ]
    .filter(Boolean)
    .join(" ");

/** Why somebody who may only write can't: deleting and linking are an admin's. Nothing when they can. */
export const backTakes = ({ gone, linked }: Pick<Changes, "gone" | "linked">) => listed([gone.length && `deletes ${some(gone)}`, linked.length && `links ${some(linked)} again`].filter((x) => typeof x === "string"));

/** It added something everybody has: taking it back deletes that, which is a right of its own. */
export const adds = (items: readonly { type: string; what: readonly string[] }[]) => items.some((i) => i.type === "shared" && i.what.includes("added"));
