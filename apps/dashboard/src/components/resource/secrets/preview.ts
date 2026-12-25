import { useMemo } from "react";
import { useKnown } from "@/lib/known";
import type { Action, Cell, Environment, Folder, Secret as Written } from "@/lib/secrets-api";
import type { Can } from "../page";
import { idOf, pathOf, read, type Project, type Secret } from "./data";

/** The names it has in each folder that was read, wherever they come from. */
type Names = Record<string, readonly string[]>;
type Own = { rows: Written[]; can: Record<string, readonly Action[]>; names: Names };
/** What's set in it, and what its folders take in from others, folder by folder, with what this person may do in each. */
async function ownIn(at: string, path = "/"): Promise<Own> {
  const q = `?path=${encodeURIComponent(path)}`;
  const [{ folders, can }, rows] = await Promise.all([read<{ folders: Folder[]; can: Action[] }>(`${at}/folders${q}`), read<Written[]>(`${at}/secrets${q}`)]);
  const under = await Promise.all(folders.map((f) => ownIn(at, f.path)));
  return {
    // Somebody's own value stands over everybody's, as it does in the project's list. What's taken in says the folder it's kept in, not this one.
    rows: [...rows.filter((s) => s.source.kind !== "base" && !s.overridden).map((s) => ({ ...s, path })), ...under.flatMap((u) => u.rows)],
    can: Object.assign({ [path]: can }, ...under.map((u) => u.can)),
    names: Object.assign({ [path]: rows.map((s) => s.key) }, ...under.map((u) => u.names)),
  };
}
/** The same for folders it doesn't have itself. One that can't be read stays out: nobody knows then. */
const namesIn = async (at: string, folders: readonly string[]): Promise<Names> =>
  Object.fromEntries(
    (await Promise.all(folders.map((f) => read<Written[]>(`${at}/secrets?path=${encodeURIComponent(f)}`).then((rows) => [[f, rows.map((s) => s.key)] as const], () => [])))).flat(),
  );
const cellOf = (s: Written, seen: boolean): Cell => ({
  fp: seen ? s.fp : "",
  version: s.version,
  updated_at: s.updated_at,
  updated_by: s.updated_by,
  link: s.link,
  reference: s.references.length > 0,
  source: s.source.kind,
  comment: !!s.comment,
  personal: s.type === "personal",
  ...(s.expires_at && { expires_at: s.expires_at }),
});

type Rights = Pick<Project, "opens" | "may" | "mine">;
type Seen = { of: Project; can: Can; /** The whole project with this one beside its environments: for Activity, and going back there. */ beside: Project };
/**
 * The project as one preview has it: that's its only environment, and everything on the page works on it as on any other.
 * What it reads from the environment it's made from is there by its name, without a value of its own.
 */
export function usePreview(of: Project, project: string, can: Can, slug: string | undefined): Seen | undefined {
  const e = slug ? of.previews.find((p) => p.slug === slug) : undefined;
  const at = e && `${pathOf(project)}/environments/${encodeURIComponent(e.slug)}`;
  const own = useKnown<Own>(at ? `${at}/own` : null, { every: 30_000, read: () => ownIn(at!) });
  const others = own.value ? of.folders.filter((f) => !own.value!.can[f]) : [];
  const theirs = useKnown<Names>(at && others.length ? `${at}/names?${others.join("&")}` : null, { every: 30_000, read: () => namesIn(at!, others) });
  // The list draws again only when one of these is another.
  const now = useMemo(() => (e ? seenIn(of.envs, of.secrets, of.folders, e, own.value, theirs.value) : undefined), [of.envs, of.secrets, of.folders, e, own.value, theirs.value]);
  const may = useMemo(() => (now ? { ...can, ...now.can(can.manage), anywhere: now.can(can.manage) } : can), [now, can]);
  if (!now) return undefined;
  const changed = () => (of.changed(), void own.again(), void theirs.again());
  const view: Project = {
    ...of,
    ...now.view,
    both: { ...of.both, value: of.both.value && own.value && true, error: own.value ? of.both.error : (own.error ?? of.both.error), again: async () => void (await Promise.all([of.both.again(), own.again()])) },
    // A folder the project has too is only open once the project's list has read it: what's read from there is in that one.
    look: (folder) => (own.value?.can[folder] && (of.look(folder) || !of.folders.includes(folder)) ? "open" : of.look(folder)),
    health: { ...of.health, error: undefined, value: none },
    found: of.found.filter((f) => f.environment === slug),
    bad: [],
    rest: [],
    asks: { ...of.asks, value: [] },
    changed,
  };
  view.within = (path) => ({ ...view, ...now.within(path) });
  const { opens, may: writes } = now.view;
  return { of: view, can: may, beside: { ...of, envs: [...of.envs, ...now.view.envs], secrets: now.beside, opens: (s) => of.opens(s) || opens(s), may: (s) => (s === slug ? writes(s) : of.may(s)), changed } };
}
const none: never[] = [];

function seenIn(envs: Project["envs"], all: Project["secrets"], folders: Project["folders"], e: Environment, own: Own | undefined, theirs: Names | undefined) {
  const base = envs.find((x) => x.slug === e.base);
  const env: Environment = { ...e, name: e.slug };
  const rights = (may: (right: Action) => boolean): Rights => ({
    opens: (slug) => slug === e.slug && may("reveal"),
    may: (slug) => slug === e.slug && may("write"),
    mine: may("write") ? [env] : [],
  });
  const has = (right: Action) => Object.values(own?.can ?? {}).some((c) => c.includes(right));
  // What the environment it's made from takes in comes along as taken in too: that's read from there, like the rest.
  const there = new Map(all.map((s) => [s.id, base && s.cells[base.slug]]));
  const along = (s: Written, from = there.get(idOf(s.path, s.key))) => s.source.kind === "import" && from?.source === "import" && from.version === s.version && from.updated_at === s.updated_at;
  const its = new Map((own?.rows ?? []).filter((s) => !along(s)).map((s) => [idOf(s.path, s.key), { id: idOf(s.path, s.key), key: s.key, path: s.path, required: false, cells: { [e.slug]: cellOf(s, !!own?.can[s.path]?.includes("reveal")) } } satisfies Secret]));
  const known = new Set(all.map((s) => s.id));
  /** Kept out of previews: it's asked there, and the server doesn't have it for this one. */
  const kept = (s: Secret) => (own?.names[s.path] ?? theirs?.[s.path])?.includes(s.key) === false;
  const made = Object.keys(own?.can ?? {}).filter((f) => f !== "/");
  return {
    can: (manage: boolean) => ({ change: has("write"), contents: has("reveal"), manage }),
    view: {
      ...rights(has),
      envs: [env],
      reads: base ?? { slug: e.base ?? "", name: e.base ?? "" },
      secrets: [...its.values(), ...all.filter((s) => base && s.cells[base.slug] && !its.has(s.id) && !kept(s)).map((s) => ({ ...s, cells: { [e.slug]: null }, required: false }))],
      folders: [...new Set([...folders, ...made])].sort(),
      made,
    },
    beside: [...all.map((s) => ({ ...s, cells: { ...s.cells, [e.slug]: its.get(s.id)?.cells[e.slug] ?? null } })), ...[...its.values()].filter((s) => !known.has(s.id))],
    /** The nearest folder that was read says it: one that isn't there yet is let in as the one it would be in. */
    within: (path: string) => {
      let p = path;
      while (p && !own?.can[p]) p = p.slice(0, p.lastIndexOf("/"));
      return rights((right) => !!own?.can[p || "/"]?.includes(right));
    },
  };
}
