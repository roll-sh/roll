import { useSyncExternalStore } from "react";
import { ApiError } from "@/lib/roll-api";
import { esJson, esReason, indexPath, searchApi } from "@/lib/search-api";
import { aliasBody, LOST, mergeStarted, migrateApi, QUEUED_RETRY_MS, queuedPicks, queueRetryDelay, replaceRow, retryableStart, shouldStartQueued, sourceFrom, taskPoll, taskProgress, type MigrateRequest, type MigrateStarted, type SourceForm, type TaskBody, type TaskProgress, type TaskState } from "@/lib/search-migrate";
import { parsed } from "./requests";

/** One index on its way here, or here. */
export type Row = MigrateStarted & {
  at?: TaskProgress;
  /** What's being done with it now. */
  busy?: "stop" | "step" | "delete" | "name";
  wrong?: string;
  /** The index this copy made and hasn't finished, as the cluster tells it from any other. Only that one may be deleted from here. */
  own?: string;
  /** Its index was deleted from here. */
  deleted?: boolean;
  /** Its old name leads to it too. */
  named?: string;
};
/** What somebody copies into a cluster. */
export type Run = {
  /** Where from, without any login. Not known of one that was found running. */
  form?: SourceForm;
  from: string;
  size?: number;
  rows: Row[];
  wrong?: string;
  /** Somebody saw how they ended. */
  seen?: boolean;
};
export type RowState = TaskState | "waiting";
export const stateOf = (r: Row): RowState => (r.queued ? "waiting" : r.error ? "failed" : r.task ? (r.at?.state ?? "running") : "done");
export const under = (run: Run | undefined) => run?.rows.filter((r) => ["running", "waiting"].includes(stateOf(r))) ?? [];
/** An address as people say it. */
export const plainly = (host: string) => host.replace(/^https:\/\//, "").replace(/:443(?=\/|$)/, "");
/** How far all of it is, by the documents: nothing while how many there are isn't known. */
export function farOf(rows: readonly Row[]) {
  if (rows.some((r) => stateOf(r) !== "done" && !r.at?.total)) return undefined;
  const all = rows.reduce((n, r) => n + (r.at?.total ?? 0), 0);
  return all ? rows.reduce((n, r) => n + (r.at?.copied ?? 0), 0) / all : undefined;
}

type Listed = { nodes?: Record<string, { tasks?: Record<string, NonNullable<TaskBody["task"]>> }> };
export const RUNNING = "/_tasks?detailed=true&actions=*reindex";
/** The copies from elsewhere a cluster is busy with, as its list of tasks names them. */
export function runningIn(list: Listed) {
  return Object.values(list.nodes ?? {}).flatMap((n) =>
    Object.entries(n.tasks ?? {}).flatMap(([task, t]) => {
      const [, from, index, dest] = /^reindex from \[([^\]]+)\]\[([^\]]*)\] to \[([^\]]*)\]$/.exec(t.description ?? "") ?? [];
      if (!from || !index || !dest) return [];
      const host = /(?:^| )host=(\S+)/.exec(from)?.[1];
      return [{ from: host ?? from.replace(/ \(catch up\)$/, ""), row: { index, dest, task, at: taskProgress({ completed: false, task: t }) } as Row }];
    }),
  );
}
type Ask = (path: string) => Promise<{ status: number; body: string }>;
/** Where each of them stands now. The list tells of those that run; one that isn't in it any more is asked for by itself. */
export async function lookedAt(rows: readonly Row[], ask: Ask): Promise<Map<string, TaskProgress>> {
  const out = new Map<string, TaskProgress>();
  const going = rows.filter((r) => r.task && stateOf(r) === "running");
  if (!going.length) return out;
  const list = await ask(RUNNING);
  if (list.status !== 200) return out;
  const now = new Map(runningIn(JSON.parse(list.body) as Listed).map((r) => [r.row.task, r.row.at!]));
  for (const { task } of going) {
    const at = now.get(task!);
    if (at) {
      out.set(task!, at);
      continue;
    }
    const one = await ask(`/_tasks/${encodeURIComponent(task!)}`);
    const poll = taskPoll(one.status, one.body);
    if (poll.kind !== "retry") out.set(task!, poll.kind === "lost" ? LOST : taskProgress(poll.body));
  }
  return out;
}

const MADE = `?filter_path=${encodeURIComponent("*.settings.index.uuid,*.aliases,*.mappings._meta.roll_import.copy")}`;
type Made = { settings?: { index?: { uuid?: string } }; aliases?: object; mappings?: { _meta?: { roll_import?: { copy?: { state?: string; started_ms?: number } } } } };
/** What tells the index of an unfinished copy from any other of its name. Nothing where it was finished meanwhile, or a name leads to it that the copy didn't bring. */
async function markOf(id: string, r: Row): Promise<string | undefined> {
  return (await madeBy(id, r))?.mark;
}
/** The same, and whether the copy itself wrote on it that it ended early, as those from a hosted service do. */
async function madeBy(id: string, r: Row): Promise<{ mark: string; stopped: boolean } | undefined> {
  const { status, body } = await searchApi.request(id, "GET", indexPath(r.dest) + MADE);
  if (status !== 200) return undefined;
  const all = JSON.parse(body) as Record<string, Made>;
  const is = all[r.dest];
  const uuid = is?.settings?.index?.uuid;
  const copy = is?.mappings?._meta?.roll_import?.copy;
  if (Object.keys(all).length !== 1 || !uuid || copy?.state === "done" || Object.keys(is!.aliases ?? {}).some((a) => !r.aliases?.includes(a))) return undefined;
  return { mark: `${uuid} ${copy?.started_ms ?? ""}`, stopped: copy?.state === "stopped" };
}
/** Whether its index may be deleted from here: the copy was begun on this page, made the index itself and has never finished. Where that isn't known, it stays. */
export const canGo = (r: Row) => !!r.own && !r.step && !r.deleted && ["cancelled", "failed"].includes(stateOf(r));

// --- The copies of each cluster, whichever page is open -------------------------------------------

const runs = new Map<string, Run>();
/** The login, kept only here and only while something waits for its turn. */
const waiting = new Map<string, Omit<MigrateRequest, "indices">>();
const timers = new Map<string, ReturnType<typeof setTimeout>>();
const readers = new Set<() => void>();
const said = (e: unknown) => (e instanceof Error ? e.message : String(e));
function put(id: string, run: Run | undefined) {
  if (run) runs.set(id, run);
  else runs.delete(id);
  readers.forEach((r) => r());
}
const change = (id: string, to: (r: Run) => Run) => {
  const run = runs.get(id);
  if (run) put(id, to(run));
};
const one = (id: string, dest: string, patch: Partial<Row>) => change(id, (run) => ({ ...run, rows: run.rows.map((r) => (r.dest === dest ? { ...r, ...patch } : r)) }));
const subscribe = (r: () => void) => (readers.add(r), () => void readers.delete(r));
export const useRun = (id: string) => useSyncExternalStore(subscribe, () => runs.get(id), () => undefined);
export const sawRun = (id: string) => change(id, (r) => ({ ...r, seen: true }));
export function forgetRun(id: string) {
  clearTimeout(timers.get(id));
  waiting.delete(id);
  put(id, undefined);
}

/** Looks at them again and again until all have ended, less often the longer they take: every look is in the cluster's record. */
function follow(id: string) {
  clearTimeout(timers.get(id));
  const began = Date.now();
  let failed = 0;
  let next = 0;
  const look = async () => {
    const run = runs.get(id);
    if (!run) return;
    // With a note, the copy into it was somebody else's.
    for (const r of run.rows)
      if (r.task && r.created && !r.note && !r.step && !r.own && stateOf(r) === "running") {
        const own = await markOf(id, r).catch(() => undefined);
        if (own) one(id, r.dest, { own });
      }
    try {
      const at = await lookedAt(run.rows, (path) => searchApi.request(id, "GET", path));
      for (const [task, { state }] of at) {
        const r = runs.get(id)?.rows.find((o) => o.task === task);
        if (r?.own && state !== "running" && (state === "done" || state === "lost" || (await markOf(id, r).catch(() => undefined)) !== r.own)) one(id, r.dest, { own: undefined });
      }
      if (at.size) change(id, (r) => ({ ...r, rows: r.rows.map((o) => (o.task && at.has(o.task) ? { ...o, at: at.get(o.task) } : o)) }));
    } catch {
      // The next look asks again.
    }
    const rows = runs.get(id)?.rows ?? [];
    const options = waiting.get(id);
    if (options && Date.now() >= next && shouldStartQueued(rows, Object.fromEntries(rows.map((r) => [r.task ?? "", r.at?.state])))) {
      try {
        const { indices } = await migrateApi.start(id, { ...options, indices: queuedPicks(rows) });
        change(id, (r) => ({ ...r, rows: mergeStarted(r.rows, indices) }));
        failed = 0;
      } catch (e) {
        if (retryableStart(e instanceof ApiError ? e.status : undefined)) next = Date.now() + queueRetryDelay(failed++);
        else {
          waiting.delete(id);
          change(id, (r) => ({ ...r, rows: r.rows.map((o) => (o.queued ? { ...o, queued: false, error: said(e) } : o)) }));
        }
      }
    }
    const left = under(runs.get(id));
    if (!left.some((r) => r.queued)) waiting.delete(id);
    if (!left.length) return;
    const long = Date.now() - began;
    timers.set(id, setTimeout(look, left.some((r) => r.queued) || long < 30_000 ? QUEUED_RETRY_MS : long < 300_000 ? 4000 : 15_000));
  };
  void look();
}

export function beginRun(id: string, run: Run, options: Omit<MigrateRequest, "indices">) {
  if (run.rows.some((r) => r.queued)) waiting.set(id, options);
  put(id, run);
  follow(id);
}
/** Those that were started before this page was opened. */
export async function findRun(id: string) {
  if (runs.has(id)) return;
  const list = await searchApi.request(id, "GET", RUNNING);
  if (list.status !== 200 || runs.has(id)) return;
  const all = runningIn(JSON.parse(list.body) as Listed);
  if (!all.length) return;
  put(id, { from: [...new Set(all.map((r) => r.from))].join(", "), rows: all.map((r) => r.row) });
  follow(id);
}

const doing = async (id: string, r: Row, busy: Row["busy"], act: () => Promise<Partial<Row>>) => {
  one(id, r.dest, { busy, wrong: undefined });
  try {
    one(id, r.dest, { busy: undefined, ...(await act()) });
  } catch (e) {
    one(id, r.dest, { busy: undefined, wrong: said(e) });
  }
};
export const stopRow = (id: string, r: Row) =>
  doing(id, r, "stop", async () => {
    await esJson(id, "POST", `/_tasks/${encodeURIComponent(r.task!)}/_cancel`);
    return {};
  });
/** How many documents go with its index, unless that isn't what this copy left any more. */
async function goesWith(id: string, r: Row): Promise<number> {
  const made = canGo(r) ? await madeBy(id, r) : undefined;
  if (!made || made.mark !== r.own) throw new Error("The index isn't as this copy left it, so nothing was deleted. Look at it under Indexes.");
  const intoIt = (t: TaskBody["task"]) => !!t?.description?.endsWith(` to [${r.dest}]`);
  const { nodes } = await esJson<Listed>(id, "GET", RUNNING);
  if (Object.values(nodes ?? {}).some((n) => Object.values(n.tasks ?? {}).some(intoIt))) throw new Error("Something is still being copied into it. Try again once that has ended.");
  // Stopped as its last page came in, it may have finished all the same.
  const task = await searchApi.request(id, "GET", `/_tasks/${encodeURIComponent(r.task!)}`);
  const poll = taskPoll(task.status, task.body);
  // A cluster that slept has forgotten it, and may have given its number to another one since.
  const at = poll.kind === "task" && intoIt(poll.body.task) ? taskProgress(poll.body) : undefined;
  if (!at && !made.stopped) throw new Error("roll can't tell whether that copy finished after all, so nothing was deleted. Look at the index under Indexes.");
  if (at?.state === "done") {
    one(id, r.dest, { at, own: undefined });
    throw new Error("The copy finished after all, so nothing was deleted.");
  }
  await esJson(id, "POST", `${indexPath(r.dest)}/_refresh`);
  return (await esJson<{ count: number }>(id, "GET", `${indexPath(r.dest)}/_count`)).count;
}
export const deleteRow = (id: string, r: Row, sure: (docs: number) => Promise<boolean>) =>
  doing(id, r, "delete", async () => {
    const docs = await goesWith(id, r);
    if (!(await sure(docs))) return {};
    // The question may have stood there for a while.
    if ((await goesWith(id, r)) !== docs) throw new Error("Its documents changed meanwhile, so nothing was deleted. Look at it again first.");
    await esJson(id, "DELETE", indexPath(r.dest));
    return { deleted: true };
  });
/** What a name leads to now besides this copy. */
async function ledTo(id: string, r: Row, alias: string): Promise<string[]> {
  const { status, body } = await searchApi.request(id, "GET", `/_alias/${encodeURIComponent(alias)}`);
  if (status === 404) return [];
  if (status >= 400) throw new Error(esReason(parsed(body), status));
  return Object.keys(JSON.parse(body) as object).filter((i) => i !== r.dest);
}
/** Lets a name lead to it. One that leads elsewhere is moved, once somebody said so: otherwise a search by it would find both. */
export const nameRow = (id: string, r: Row, alias: string, moves: (from: string[]) => Promise<boolean>) =>
  doing(id, r, "name", async () => {
    const from = await ledTo(id, r, alias);
    if (from.length && !(await moves(from))) return {};
    await esJson(id, "POST", "/_aliases", { actions: [...from.map((index) => ({ remove: { index, alias } })), ...aliasBody(alias, r.dest).actions] });
    return { named: alias };
  });
/** Goes on with one that stopped, brings what changed since, or lets its old name lead to it. */
export const stepRow = (id: string, r: Row, step: "copy" | "catch_up" | "cutover", { key, since, alias, moves }: { key?: string; since?: string; alias?: string; moves?: (from: string[]) => Promise<boolean> }) =>
  doing(id, r, "step", async () => {
    if (alias && moves) {
      const from = await ledTo(id, r, alias);
      if (from.length && !(await moves(from))) return {};
    }
    const run = runs.get(id)!;
    const { indices } = await migrateApi.start(id, {
      source: sourceFrom({ ...run.form!, apiKey: key ?? "" }),
      indices: [{ index: r.index, dest: r.dest, ...(alias && { alias }) }],
      step,
      ...(since && { since_attribute: since }),
      ...(run.size && { size: run.size }),
    });
    const now = indices[0];
    if (!now) throw new Error("Nothing was said about it. Try again.");
    if (now.error) throw new Error(now.error);
    // Nothing was begun, and nothing begins it by itself later: whoever pressed does.
    if (now.queued) throw new Error("Others are being copied. Try again when one is done.");
    change(id, (o) => ({ ...o, rows: replaceRow(o.rows, { ...now, ...(now.resumed && { own: r.own }) }) }));
    if (now.task) {
      change(id, (o) => ({ ...o, seen: false }));
      follow(id);
    }
    return {};
  });
