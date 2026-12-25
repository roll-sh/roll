import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ahead, knownNow, setKnown, useKnown, type Heard } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { foldersOf, oneFolder, type Folders } from "@/lib/secrets-folders";
import { FOLDER_PATH, secretsApi, type Cell, type ChangeRequest, type Environment, type Finding, type Grid, type Link, type Overview, type Required, type RevealRequest, type Secret as Written, type Suggestion, type Version } from "@/lib/secrets-api";
import type { Can } from "../page";
import { pathOf, read, type Sent } from "./read";
import { replaces } from "./round";
import { toDoNow } from "./syncs";
import { listed, type Trouble } from "./words";

export { pathOf, read, type Sent };

/** One name in one folder, and what it is in each environment: never its value. */
export type Secret = {
  /** Its folder and name, `/payments/STRIPE_SECRET_KEY`: what the address has in `item`. */
  id: string;
  key: string;
  path: string;
  /** null where it isn't set, nothing where this person can't look. */
  cells: Readonly<Record<string, Cell | null | undefined>>;
  required: boolean;
};
export const idOf = (path: string, key: string) => (path === "/" ? "" : path) + "/" + key;
/** Its folder without the first slash; nothing for the top. */
export const folderOf = (s: Pick<Secret, "path">) => s.path.slice(1);

/** A folder as it's typed, `payments/tax`, the way the server has it. */
export const folderPath = (typed: string) => "/" + typed.trim().replace(/^\/+|\/+$/g, "");
export const folderWrong = (typed: string) => (FOLDER_PATH.test(folderPath(typed)) ? undefined : "Letters, digits, _ and -, with / between folders");

/** Where they're remembered: more than one answer's worth, so it isn't an address of the server's. */
const foldersKey = (project: string) => `${pathOf(project)}/folders`;
/** The folders somebody opened that weren't in the one answer, one after the other. Those from before stay while another is read. */
function useOpened(project: string, all: Folders | undefined) {
  const [asked, ask] = useState<readonly string[]>([]);
  const left = all?.half ? asked.filter((f) => !all.grids.some((g) => g.path === f)) : [];
  const now = useKnown<{ grids: Grid[]; missed?: Error }>(left.length ? `${foldersKey(project)}?of=${left.join()}` : null, {
    read: async () => {
      const grids: Grid[] = [];
      let missed: Error | undefined;
      // One that can't be read keeps nobody from the others.
      for (const f of left) await oneFolder(project, f, read).then((g) => grids.push(g), (e) => (missed ??= e));
      return { grids, missed };
    },
  });
  const before = useRef<Grid[]>([]);
  useEffect(() => {
    if (now.value) before.current = now.value.grids;
  }, [now.value]);
  const open = useCallback((folder: string) => ask((f) => (f.includes(folder) ? f : [...f, folder])), []);
  return { open, grids: left.length ? (now.value?.grids ?? before.current) : none, missed: left.length ? (now.error ?? now.value?.missed) : undefined, again: now.again };
}
const none: Grid[] = [];
const nothing: readonly Finding[] = [];
/** The ones no repository here mentions. It searches all the code, so it's asked for by hand. */
function useUnnamed(project: string) {
  const [last, set] = useState<{ project: string; found: readonly Finding[] }>();
  const unnamed = last?.project === project ? last.found : nothing;
  const search = useCallback(async () => {
    const found = (await read<Finding[]>(`${pathOf(project)}/health?code=1`)).filter((f) => f.issue === "unreferenced" && !f.dismissed);
    set({ project, found });
    return found;
  }, [project]);
  return { unnamed, search };
}

/** Something that needs somebody else's yes: a change to make, or a value to see. */
export type Ask = { id: string; env: string; by: string; yours: boolean; at: number; /** In their words. */ why: string; /** On the last of the newest, where there are more: what the page after it is asked for with. */ next?: string } & ({ change: ChangeRequest; look?: undefined } | { look: RevealRequest; change?: undefined });
/** What roll writes itself where nobody said why (`message` in write.ts and its callers). */
const said = (c: ChangeRequest) => (replaces(c) ? "It gets a new value everywhere it is" : /^(added|changed|deleted|moved|copied|tagged|untagged|removed|linked|unlinked|brought back|own value|note|tags|end|rotated)\b/.test(c.message) ? "" : c.message);
type Page = { requests: ChangeRequest[]; next?: string };
const envPath = (project: string, env: string) => `${pathOf(project)}/environments/${encodeURIComponent(env)}`;
const ofChange = (env: string, c: ChangeRequest): Ask => ({ id: c.id, env, by: c.by, yours: c.yours, at: c.at, why: said(c), change: c });
const ofLook = (env: string, l: RevealRequest): Ask => ({ id: l.id, env, by: l.person, yours: l.yours, at: l.created_at, why: l.reason, look: l });
/** The page after one that said `next`. */
export async function asksBefore(project: string, env: string, next: string) {
  const p = await read<Page>(`${envPath(project, env)}/requests?limit=50&before=${encodeURIComponent(next)}`);
  return { env, next: p.next, asks: p.requests.map((c) => ofChange(env, c)) };
}
/** One as it is now. */
export async function askNow(project: string, env: string, id: string) {
  const path = envPath(project, env), one = encodeURIComponent(id);
  try {
    return ofChange(env, await read<ChangeRequest>(`${path}/requests/${one}`));
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404)) throw e;
    return ofLook(env, await read<RevealRequest>(`${path}/reveal-requests/${one}`));
  }
}
/** One by what the address calls it, however long ago it was: a mail keeps its link. */
export function useOldAsk(project: string, ask: string | undefined): Heard<Ask> {
  const [env, id] = ask?.split(/:(.*)/s) ?? [];
  return useKnown<Ask>(env && id ? `${envPath(project, env)}#ask:${id}` : null, { read: () => askNow(project, env!, id!) });
}
async function asks(project: string, envs: readonly Environment[]): Promise<Ask[]> {
  const all = await Promise.all(
    envs.map(async (e): Promise<Ask[]> => {
      const at = envPath(project, e.slug);
      const page = (more: string) => read<Page>(`${at}/requests?limit=50${more}`);
      const [newest, looks] = await Promise.all([page(""), e.reveal_approval ? read<RevealRequest[]>(`${at}/reveal-requests`) : ([] as RevealRequest[])]);
      // One that still waits may be older than the newest 50, or than the 200 wishes to see a value an answer has.
      if (looks.length >= 200) looks.push(...(await read<RevealRequest[]>(`${at}/reveal-requests?state=open`)).filter((l) => !looks.some((x) => x.id === l.id)));
      const older = newest.next ? await Promise.all([page("&state=open"), page("&state=approved")]) : [];
      const changes = new Map([...older.flatMap((r) => r.requests.map((c) => ofChange(e.slug, c))), ...newest.requests.map((c, i): Ask => ({ ...ofChange(e.slug, c), ...(i === newest.requests.length - 1 && { next: newest.next }) }))].map((a) => [a.id, a]));
      return [...changes.values(), ...looks.map((l) => ofLook(e.slug, l))];
    }),
  );
  return all.flat().sort((a, b) => b.at - a.at);
}

export type Project = {
  overview: Heard<Overview>;
  envs: readonly Environment[];
  /** Those that only hold what's different from another one, as a pull request's does. In no list, and not counted. */
  previews: readonly Environment[];
  /** Only while it's one preview that's looked at (preview.ts): the environment it reads everything else from. */
  reads?: { slug: string; name: string };
  /** The folders that are in it, and not only in the one it reads. */
  made?: readonly string[];
  /** The same, with what this person may do in one folder. */
  within?: (path: string) => Project;
  grids: Heard<Grid[]>;
  /** What the first screen needs: the environments, and every name in them. */
  both: Heard<true>;
  secrets: readonly Secret[];
  folders: readonly string[];
  /** What this person may see of a folder; nothing until it was read. */
  look: (folder: string) => "open" | "closed" | undefined;
  /**
   * There are folders that weren't read. What rests on all of them isn't said and isn't done: that a name isn't there,
   * that an environment is empty, what goes with a folder. `open` reads one, when somebody opens it.
   */
  half: boolean;
  open: (folder: string) => void;
  /** Why one of those that were opened couldn't be read. */
  missed?: Error;
  health: Heard<Finding[]>;
  /** Everything that was found about the secrets here, with what a search of the code found. */
  found: readonly Finding[];
  /** Searches the code for them, and again after every change once it found some. */
  search: () => Promise<readonly Finding[]>;
  /** What can't wait, syncs that don't get there among it, and what can. The header, the list and "To fix" all count these. */
  bad: readonly Trouble[];
  rest: readonly Trouble[];
  asks: Heard<Ask[]>;
  /** Whether this person may see values in an environment, by the one a value is really in. */
  opens: (env: string) => boolean;
  /** Whether they may change them there, and the environments where they may. */
  may: (env: string) => boolean;
  mine: readonly Environment[];
  /** Something was changed: everything here is heard again. The canvas's card reads the same. */
  changed: () => void;
};
/** Reads the folders somebody works in, those that weren't yet. True once what's in them is known. */
export function useFolders(of: Pick<Project, "half" | "look" | "open">, paths: readonly string[]) {
  const { half, look, open } = of;
  const unread = half ? [...new Set(paths)].filter((p) => look(p) === undefined).join() : "";
  useEffect(() => {
    if (unread) unread.split(",").forEach((f) => open(f));
  }, [unread, open]);
  return !unread;
}
/** The same for one. While it's being typed it isn't asked for before it's the name of a folder. */
export const useFolder = (of: Pick<Project, "half" | "look" | "open" | "folders">, path: string) => useFolders(of, of.folders.includes(path) ? [path] : []);
/** Where an environment's values can be copied from: the nearest to the end that has some, which this person opens without somebody's yes. */
export const fillsFrom = (of: Project, to: Environment) => [...of.envs].reverse().find((e) => e !== to && of.opens(e.slug) && !e.reveal_approval && of.secrets.some((s) => s.cells[e.slug]));

export function useProject(project: string, can: Can): Project {
  const base = pathOf(project);
  const overview = useKnown<Overview>(base, { every: 30_000, read: () => read(base) });
  const all = useKnown<Folders>(foldersKey(project), { every: 30_000, read: () => foldersOf(project, read) });
  const opened = useOpened(project, all.value);
  const grids: Heard<Grid[]> = {
    ...all,
    value: useMemo(() => all.value && [...all.value.grids, ...opened.grids], [all.value, opened.grids]),
    again: useCallback(async () => void (await Promise.all([all.again(), opened.again()])), [all.again, opened.again]),
  };
  const half = !!all.value?.half;
  const health = useKnown<Finding[]>(`${base}/health`, { every: 60_000, read: () => read(`${base}/health`) });

  const sent = useKnown<Sent>(`${base}/syncs`, { every: 60_000, read: () => read(`${base}/syncs`) });
  const { unnamed, search } = useUnnamed(project);
  const found = useMemo(() => [...(health.value ?? []), ...unnamed], [health.value, unnamed]);
  const { bad, rest } = useMemo(() => toDoNow(found, sent.value ?? { syncs: [], kinds: [] }), [found, sent.value]);

  const envs = useMemo(() => (overview.value?.environments ?? []).filter((e) => e.kind === "standard").sort((a, b) => a.position - b.position), [overview.value]);
  const previews = useMemo(() => (overview.value?.environments ?? []).filter((e) => e.kind === "ephemeral").sort((a, b) => b.created_at - a.created_at), [overview.value]);
  // An environment that's new here is in no list read before it: its secrets would look like ones nobody may see.
  const names = envs.map((e) => e.slug).join();
  const before = useRef(names);
  useEffect(() => {
    if (before.current && before.current !== names) void grids.again();
    before.current = names;
  }, [names]); // eslint-disable-line react-hooks/exhaustive-deps
  const asked = useKnown<Ask[]>(envs.length ? `${base}/asks?of=${envs.map((e) => e.slug + (e.reveal_approval ? "+" : "")).join()}` : null, { every: 60_000, read: () => asks(project, envs) });
  const opens = useCallback((slug: string) => envs.some((e) => e.slug === slug) && can.in({ name: slug }).contents, [envs, can]);
  const may = useCallback((slug: string) => can.in({ name: slug }).change, [can]);
  const mine = useMemo(() => envs.filter((e) => may(e.slug)), [envs, may]);
  // Which values are the same is something about them, so it's for whoever may see them.
  const told = useCallback((cells: Secret["cells"]) => Object.fromEntries(Object.entries(cells).map(([env, c]) => [env, c && !opens(env) ? { ...c, fp: "" } : c])), [opens]);
  const secrets = useMemo(() => (grids.value ?? []).flatMap((g) => g.rows.map((r): Secret => ({ id: idOf(g.path, r.key), key: r.key, path: g.path, cells: told(r.cells), required: r.required }))), [grids.value, told]);
  const folders = useMemo(() => [...new Set((grids.value ?? []).flatMap((g) => [g.path, ...g.folders]))].filter((f) => f !== "/").sort(), [grids.value]);
  const some = unnamed.length > 0;
  const again = [overview.again, grids.again, health.again, asked.again, sent.again] as const;
  const changed = useCallback(() => (again.forEach((a) => void a()), some && void search().catch(() => {})), [...again, some, search]);
  const look = useCallback((folder: string) => {
    const grid = grids.value?.find((g) => g.path === folder);
    return grid ? (grid.environments.length ? "open" : "closed") : grids.value && !half ? "closed" : undefined;
  }, [grids.value, half]);
  const both: Heard<true> = {
    at: Math.min(overview.at, grids.at),
    ...(overview.value && grids.value && { value: true as const }),
    error: overview.error ?? grids.error,
    again: async () => void (await Promise.all([overview.again(), grids.again()])),
  };
  return { overview, envs, previews, grids, both, secrets, folders, look, half, open: opened.open, missed: opened.missed, health, found, search, bad, rest, asks: asked, opens, may, mine, changed };
}

/**
 * The project, every name in it, where they're sent and what's wrong. They answer names, dates and fingerprints from
 * roll's own records: no value is opened, no database or vendor is asked, and none is written in Activity.
 */
export function secretsAhead(project: string) {
  const base = pathOf(project);
  ahead(base, () => read(base));
  ahead(`${base}/health`, () => read(`${base}/health`));
  ahead(`${base}/syncs`, () => read(`${base}/syncs`));
  // Only where the overview has `names`: else it's read when the page is opened.
  const was = knownNow<Overview>(base);
  if (!was || was.names !== undefined) ahead(foldersKey(project), () => foldersOf(project, read));
}

/** What's on the canvas and could be linked. Asked for only by whoever looks: it names each resource through its product. */
export const useSuggestions = (project: string, may: boolean) => {
  const path = `${pathOf(project)}/suggestions`;
  return useKnown<Suggestion[]>(may ? path : null, { every: 120_000, read: () => read(path) });
};
export const linkedNow = (project: string, s: Suggestion) => setKnown<Suggestion[]>(`${pathOf(project)}/suggestions`, (all) => all.filter((x) => x.kind !== s.kind || x.ref !== s.ref));

/** Which names are asked for, and what their values have to be. */
export const useRequired = (project: string) => {
  const path = `${pathOf(project)}/required`;
  return useKnown<Required[]>(path, { every: 120_000, read: () => read(path) });
};

const keyPath = (project: string, env: string, s: Secret) => `${pathOf(project)}/environments/${encodeURIComponent(env)}/secrets/${encodeURIComponent(s.key)}`;
/** What's known of one name where it's set: who changed it, its note, when it ends. Never its value. */
export function useDetails(project: string, s: Secret, envs: readonly Environment[]) {
  const set = envs.filter((e) => s.cells[e.slug]).map((e) => e.slug);
  // A new version is another question, so what's shown never lags behind the list.
  const at = set.map((e) => `${e}@${s.cells[e]!.version}`).join();
  return useKnown<Record<string, Written>>(set.length ? `${pathOf(project)}/one${s.id}?at=${at}` : null, {
    read: async () => Object.fromEntries(await Promise.all(set.map(async (e) => [e, await read<Written>(`${keyPath(project, e, s)}?path=${encodeURIComponent(s.path)}`)] as const))),
  });
}
export type Past = Version & { envs: string[]; of: { env: string; version: number }[]; now: boolean };
/** What it was, newest first. The same value set in several environments at once is one line. */
export function useHistory(project: string, s: Secret, { envs, opens }: Pick<Project, "envs" | "opens">) {
  const may = envs.filter((e) => s.cells[e.slug] !== undefined).map((e) => e.slug);
  const at = may.map((e) => `${e}@${s.cells[e]?.version ?? 0}`).join();
  return useKnown<Past[]>(`${pathOf(project)}/history${s.id}?at=${at}&open=${may.filter(opens).join()}`, {
    read: async () => {
      const all = await Promise.all(may.map(async (env) => (await read<Version[]>(`${keyPath(project, env, s)}/versions?path=${encodeURIComponent(s.path)}`).catch((e) => (e instanceof ApiError && e.status === 404 ? [] : Promise.reject(e)))).map((v, i) => ({ env, v, now: i === 0 && v.op === "set" }))));
      const out: Past[] = [];
      for (const { env, v, now } of all.flat().sort((a, b) => b.v.at - a.v.at)) {
        const twin = out.find((p) => p.op === v.op && (p.link && v.link ? linkOf(p.link) === linkOf(v.link) : opens(env) && !!p.fp && p.fp === v.fp) && opens(p.of[0].env) === opens(env) && p.by === v.by && p.now === now && Math.abs(p.at - v.at) < 60_000 && !p.envs.includes(env) && p.what.join() === v.what.join());
        if (twin) {
          twin.envs.push(env);
          twin.of.push({ env, version: v.version });
        } else out.push({ ...v, now, envs: [env], of: [{ env, version: v.version }] });
      }
      // In the order the environments stand, not the order they were written in.
      for (const p of out) p.envs.sort((a, b) => may.indexOf(a) - may.indexOf(b));
      return out;
    },
  });
}

export const useApi = (project: string) => useMemo(() => secretsApi(project), [project]);

/** One value and the environments that share it; no cell where there's none. */
export type Run = { envs: Environment[]; cell: Cell | null | undefined };
export const linkOf = (l: Link) => JSON.stringify([l.kind, l.ref, l.field, l.mode, l.options ?? null]);
/** The same value, as far as this person may know: without the right to open it there's no fingerprint to tell by. */
export function same(a: Run["cell"], b: Run["cell"]) {
  if (!a || !b || a.personal || b.personal) return false;
  return a.link || b.link ? !!a.link && !!b.link && linkOf(a.link) === linkOf(b.link) : !!a.fp && a.fp === b.fp;
}
/** Environments beside each other with one value: what a bar runs across. */
export function runs(s: Secret, envs: readonly Environment[]): Run[] {
  const out: Run[] = [];
  for (const env of envs) {
    const cell = s.cells[env.slug];
    const last = out.at(-1);
    if (last && same(last.cell, cell)) last.envs.push(env);
    else out.push({ envs: [env], cell });
  }
  return out;
}
/** The same, wherever the environments stand: what an opened secret lists. One that can be seen is never on a line with one that can't. */
export function values(s: Secret, { envs, opens }: Pick<Project, "envs" | "opens">): Run[] {
  const out: Run[] = [];
  for (const env of envs) {
    const cell = s.cells[env.slug];
    const twin = out.find((r) => (r.cell === null && cell === null) || (same(r.cell, cell) && opens(r.envs[0].slug) === opens(env.slug)));
    if (twin) twin.envs.push(env);
    else out.push({ envs: [env], cell });
  }
  return out;
}
/** The last time any of its values changed, where that was and who did it. */
export function lastChange(s: Secret, envs: readonly Environment[]): { at: number; envs: string; by?: string } | undefined {
  const at = Math.max(0, ...envs.map((e) => s.cells[e.slug]?.updated_at ?? 0));
  const those = envs.filter((e) => s.cells[e.slug]?.updated_at === at);
  return at ? { at, envs: listed(those.map((e) => e.name)), by: s.cells[those[0].slug]?.updated_by } : undefined;
}
/** What a write says it has read, so nobody's newer value is lost: 0 where the folder has none of its own. */
export const versionOf = (cell: Cell | null | undefined) => (cell?.source === "own" ? cell.version : 0);
export const lacks = (s: Secret, envs: readonly Environment[]) => envs.some((e) => s.cells[e.slug] === null);
