import { createContext, useContext, useMemo, useState } from "react";
import { ahead, saving, setKnown, useKnown, type Heard } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { ApiKey, App, Attempt, FunctionDef, Message, MessageContents, MessageDetail, MsgState, Outcome, Page, PendingOp, Queue, Run as RunRow, RunDetail, RunStatus, Schedule as ScheduleRow, Stats, Step as StepRow, Stopped, TaskEvent, Topic, UsageReport } from "@/lib/tasks-api";
import { TASKS_SERVERS, tasksServersApi, type TasksServer } from "@/lib/tasks-servers";
import { tasksServer } from "@/lib/workspace-resources";
import { workspace } from "@/lib/workspace-store";
import type { Series } from "../numbers";
import type { Draft } from "./start";
import type { Went } from "./went";

/**
 * No answer but an item's own `…/contents` says what runs were given, what they returned or what went
 * wrong in them. Of the rest only who, what, when and how it went is kept: a new field stays out of
 * `lib/known` until it has a place here.
 */

/**
 * What one thing holds, asked for by a click. A server from before `…/contents` has it in its usual answer
 * (`from` makes one of the other). Nothing of that answer is kept.
 */
export async function contentsOf<T>(path: string, from: () => Promise<T> = () => callQuiet<T>(path)): Promise<T> {
  try {
    return await callQuiet<T>(`${path}/contents`);
  } catch (e) {
    if (!(e instanceof ApiError) || e.status !== 404) throw e;
    return from();
  }
}
/** A message as a server from before `…/contents` answers it: whole. */
type WholeMessage = Omit<MessageContents, "attempts"> & { target: { url?: string; headers?: [string, string][] }; queue?: string; attempts_log: MessageContents["attempts"] };
export const messageContents = (path: string) =>
  contentsOf<MessageContents>(path, async () => {
    const { target, queue, attempts_log, group, ...m } = await callQuiet<WholeMessage>(path);
    // Kept there as `<queue>/<group>`.
    return { ...m, url: target.url, headers: target.headers, group: group?.slice((queue ?? "").length + 1), attempts: attempts_log };
  });

/** `default` is the operator's own; every other one has its base under its name. */
export const baseOf = (ref: string) => (ref === "default" ? "/v1/tasks" : `/t/${encodeURIComponent(ref)}/v1/tasks`);

export type Fn = FunctionDef;
/** An address as its scheme and host: a login, a path (a Slack hook's) and a query can each be a key. */
export const plain = (url: string) => (URL.canParse(url) ? new URL(url).origin : "");

export type Waits = Pick<PendingOp, "op" | "until" | "target" | "child_run"> & { step: string };
export type Run = {
  id: string;
  fn: string;
  app: string;
  status: RunStatus;
  /** The event it began with, and how many there were in its batch. */
  event?: { id?: string; name: string };
  events: number;
  at: number;
  began?: number;
  ended?: number;
  waits: readonly Waits[];
  /** How often a step that's tried again has failed, by the step. */
  tries: Readonly<Record<string, number>>;
  parent?: string;
  calls: number;
  /** Where it failed. */
  stopped?: Stopped;
  /** Why it was canceled, when that wasn't somebody's click. */
  why?: string;
  /** The run it goes on from, and the one that took its place. */
  from?: string;
  next?: string;
};
/** Why roll canceled it. A server from before `…/contents` says it as the error. */
const whyEnded = (r: RunRow) => r.reason ?? (r.status === "canceled" ? (r.error as { message?: string } | undefined)?.message : undefined);
const runOf = (r: RunRow): Run => ({
  id: r.id,
  fn: r.function_id,
  app: r.app_id,
  status: r.status,
  event: r.events[0]?.name ? { id: r.events[0].id, name: r.events[0].name } : undefined,
  events: r.events.length,
  at: r.created_at,
  began: r.started_at,
  ended: r.ended_at,
  waits: (r.pending ?? []).map(({ step_id, op, until, target, child_run }) => ({ step: step_id, op, until, target, child_run })),
  tries: r.step_attempts ?? {},
  parent: r.parent?.[0],
  calls: r.invocations,
  stopped: r.stopped,
  why: whyEnded(r) === "canceled" ? undefined : whyEnded(r),
  from: r.retry_of,
  next: r.replaced_by,
});
export const over = (r: Pick<Run, "status">) => r.status === "completed" || r.status === "failed" || r.status === "canceled";

export type Step = { id: string; name: string; op: string; at: number; tries: number; failed: boolean; /** Done in the run this one goes on from. */ kept: boolean };
const stepOf = (s: StepRow): Step => ({ id: s.id, name: s.name ?? s.id, op: s.op, at: s.at, tries: s.attempts, failed: !!s.error, kept: !!s.kept });

export type Try = { at: number; ms: number; /** What it answered; nothing when nobody did. */ status?: number; failed: boolean; next?: number; /** Where redirects led in the end. */ to?: string; /** roll moved to another server while it went on. */ cut?: boolean };
const tryOf = (a: Attempt): Try => ({ at: a.at, ms: a.duration_ms, status: a.status, failed: !a.cut && (!!a.error || (a.status ?? 0) >= 400), cut: a.cut, next: a.next_at, to: a.redirected_to && plain(a.redirected_to) });
const lastOf = (o: Outcome | undefined): Try | undefined => o && { at: o.at, ms: o.duration_ms, status: o.status, failed: !!o.error || (o.status ?? 0) >= 400 };
export type Letter = {
  id: string;
  /** Whom it's for: `http`, whoever pulls the queue, or a part of roll itself. */
  kind: Message["target"]["type"];
  url?: string;
  method?: string;
  queue?: string;
  topic?: string;
  label?: string;
  state: MsgState;
  at: number;
  due: number;
  changed: number;
  tries: number;
  /** roll moved to another server during its last call, and it wasn't sent again yet. */
  cut: boolean;
  /** Until when the call roll cut may still be running where it was sent, canceled or not. */
  still?: number;
  /** It waits behind such a call at least until then. Only known of one that's open. */
  held?: number;
  retries: number;
  timeout: number;
  backoff: Message["backoff"];
  /** How often it was held back since its last try: by a limit, or by the one before it in its group. */
  kept: number;
  size: number;
  type?: string;
  schedule?: string;
  run?: string;
  callback?: string;
  onFailure?: string;
  /** It has a place in a group, or shares limits with others. */
  grouped: boolean;
  flows: readonly { parallelism?: number; rate?: { limit: number; period_ms: number } }[];
  last?: Try;
  expires?: number;
};
/** roll cut its last call short, and there's no call after it. */
const wasCut = (m: Message) => m.attempts > 0 && m.cut?.at(-1) === m.attempts;
const letterOf = (m: Message): Letter => ({
  id: m.id,
  kind: m.target.type,
  ...(m.target.type === "http" && { url: plain(m.target.url), method: m.target.method }),
  queue: m.queue,
  topic: m.topic,
  label: m.label,
  state: m.state,
  at: m.created_at,
  due: m.due_at,
  changed: m.updated_at,
  tries: m.attempts,
  cut: (m.state === "active" || m.state === "pending") && wasCut(m),
  still: wasCut(m) ? m.due_at : undefined,
  held: m.held_until,
  retries: m.retries,
  timeout: m.timeout_ms,
  backoff: m.backoff,
  kept: m.deferrals,
  size: m.body_size,
  type: m.content_type,
  schedule: m.schedule_id,
  run: m.run_id,
  callback: m.callback && plain(m.callback),
  onFailure: m.failure_callback && plain(m.failure_callback),
  grouped: m.grouped ?? "group" in m,
  flows: (m.flows ?? []).map(({ parallelism, rate }) => ({ parallelism, rate })),
  last: lastOf(m.last),
  expires: m.expires_at,
});

/** What a schedule starts. `has`: something is sent with it, which only its own page can ask for. */
export type Starts = { type: "function"; id: string } | { type: "event"; name: string; has: boolean } | { type: "message"; to: "url" | "topic" | "queue"; name: string; method?: string; has: true };
export type Schedule = Pick<ScheduleRow, "id" | "cron" | "tz" | "label" | "paused"> & { starts: Starts; next?: number; last?: number; sent?: string; coming: readonly number[]; /** Its function's own: it comes back when the app is read again. */ own: boolean; /** The service whose key made it. */ by?: string };
function startsOf(t: ScheduleRow["target"]): Starts {
  if (t.type === "function") return { type: "function", id: t.function_id };
  // The data itself, from a server before `…/contents`.
  if (t.type === "event") return { type: "event", name: t.name, has: !!(t.data_bytes ?? (t as { data?: unknown }).data != null) };
  const { url, topic, queue, method } = t.request;
  const to = url ? "url" : topic ? "topic" : "queue";
  return { type: "message", to, name: url ? plain(url) : (topic ?? queue ?? ""), method, has: true };
}
const scheduleOf = (s: ScheduleRow): Schedule => ({ id: s.id, cron: s.cron, tz: s.tz, label: s.label, paused: s.paused, starts: startsOf(s.target), next: s.next_at, last: s.last_at, sent: s.last_message_id, coming: s.upcoming ?? [], own: s.id.startsWith("fn-"), by: s.by });

export type Sent = { id: string; name: string; at: number; runs: readonly string[] };
const sentOf = (e: TaskEvent): Sent => ({ id: e.id, name: e.name, at: e.ts, runs: e.runs ?? [] });

export type List<T> = { list: readonly T[]; more: string | null };
const listOf = <A, B>(p: Page<A>, to: (a: A) => B): List<B> => ({ list: p.items.map(to), more: p.cursor });
const query = (of: Record<string, string | number | undefined>) => {
  const said = Object.entries(of).filter(([, v]) => v !== undefined && v !== "");
  return said.length ? "?" + new URLSearchParams(said.map(([k, v]) => [k, String(v)])) : "";
};

export type RunsOf = { function?: string; status?: string; cursor?: string; limit?: number };
export const read = {
  functions: (base: string) => callQuiet<Fn[]>(`${base}/functions`).then((all) => all.map((f) => ({ ...f, url: f.url && plain(f.url) }))),
  runs: (base: string, of: RunsOf) => callQuiet<Page<RunRow>>(`${base}/runs${query(of)}`).then((p) => listOf(p, runOf)),
  run: (base: string, id: string) => callQuiet<RunDetail>(`${base}/runs/${encodeURIComponent(id)}`).then((r) => ({ ...runOf(r), steps: r.steps.map(stepOf).sort((a, b) => a.at - b.at), letters: r.messages.map(letterOf) })),
  schedules: (base: string) => callQuiet<ScheduleRow[]>(`${base}/schedules`).then((all) => all.map(scheduleOf)),
  events: (base: string, of: { name?: string; cursor?: string; limit?: number }) => callQuiet<Page<TaskEvent>>(`${base}/events${query(of)}`).then((p) => listOf(p, sentOf)),
  letters: (base: string, of: Record<string, string | number | undefined>) => callQuiet<Page<Message>>(`${base}/messages${query(of)}`).then((p) => listOf(p, letterOf)),
  dead: (base: string, of: { queue?: string; cursor?: string; limit?: number } = {}) => callQuiet<Page<Message>>(`${base}/dlq${query({ limit: 100, ...of })}`).then((p) => listOf(p, letterOf)),
  /** Every one, or those of one queue, up to `most` pages of a thousand. */
  allDead: async (base: string, queue?: string, most = Infinity): Promise<List<Letter>> => {
    const list: Letter[] = [];
    let more: string | null = null;
    for (let n = 0; n < most; n++) {
      const p: List<Letter> = await read.dead(base, { queue, limit: 1000, cursor: more ?? undefined });
      list.push(...p.list);
      more = p.more;
      if (!more) break;
    }
    return { list, more };
  },
  letter: (base: string, id: string) => callQuiet<MessageDetail>(`${base}/messages/${encodeURIComponent(id)}`).then((m) => ({ ...letterOf(m), log: m.attempts_log.map(tryOf) })),
};
export type OpenRun = Awaited<ReturnType<typeof read.run>>;
export type OpenLetter = Awaited<ReturnType<typeof read.letter>>;

/** What the page waits for. The lists come with it. */
export const tasksAhead = (ref: string) => {
  const base = baseOf(ref);
  ahead(`${base}/functions`, () => read.functions(base));
};

export const useFunctions = (base: string) => useKnown<Fn[]>(`${base}/functions`, { every: 15_000, read: () => read.functions(base) });
export const useSchedules = (base: string) => useKnown<Schedule[]>(`${base}/schedules`, { every: 15_000, read: () => read.schedules(base) });
/** One run. It's asked for again until it's over, and then it never changes. */
export function useRun(base: string, id: string | undefined): Heard<OpenRun> {
  const path = id ? `${base}/runs/${encodeURIComponent(id)}` : null;
  const known = useKnown<OpenRun>(path, { still: true });
  return useKnown<OpenRun>(path, { every: known.value && over(known.value) ? 0 : 2500, read: () => read.run(base, id!) });
}
/** One message, asked for again until it has come to an end. */
export function useLetter(base: string, id: string): Heard<OpenLetter> {
  const path = `${base}/messages/${encodeURIComponent(id)}`;
  const known = useKnown<OpenLetter>(path, { still: true });
  const goes = !known.value || known.value.state === "pending" || known.value.state === "active";
  return useKnown<OpenLetter>(path, { every: goes ? 2500 : 0, read: () => read.letter(base, id) });
}
/** Messages that used up their tries. */
const useNewestDead = (base: string) => useKnown<List<Letter>>(`${base}/dlq`, { every: 15_000, read: () => read.dead(base) });
export function useDead(base: string): Heard<List<Letter>> {
  const newest = useNewestDead(base);
  // A page of a hundred is asked for often. When there are more, all of them are counted, less often.
  const all = useKnown<List<Letter>>(newest.value?.more ? `${base}/dlq?all` : null, { every: 60_000, read: () => read.allDead(base, undefined, 10) });
  if (!newest.value?.more || !all.value) return newest;
  const has = new Set(all.value.list.map((l) => l.id));
  return { ...newest, value: { list: [...newest.value.list.filter((l) => !has.has(l.id)), ...all.value.list], more: all.value.more }, again: () => Promise.all([newest.again(), all.again()]).then(() => {}) };
}
/** Takes them out of what's shown. */
export function dropDead(base: string, gone: ReadonlySet<string>) {
  for (const path of [`${base}/dlq`, `${base}/dlq?all`]) setKnown<List<Letter>>(path, (all) => all && { ...all, list: all.list.filter((l) => !gone.has(l.id)) });
}
/** Which signing keys there are (by when they were `made`), since when every server of roll runs, when they were last changed, and whether a second change is still to come. `GET …/keys` would open them. */
export type Signed = { made?: number; runs?: number; changed?: number; again: boolean };
export const useSigned = (base: string) => useKnown<Signed>(`${base}/stats?signing`, { every: 30_000, read: () => callQuiet<Stats>(`${base}/stats`).then((s) => ({ made: s.signing?.made_at, runs: s.nodes.length ? Math.max(...s.nodes.map((n) => n.started_at)) : undefined, changed: s.signing?.changed_at ?? undefined, again: !!s.signing?.again })) });
export const useQueues = (base: string | null, every = 10_000) => useKnown<Queue[]>(base && `${base}/queues`, { every });
/** Whether a function is paused: itself, or only its queue, which somebody did by hand. */
export function usePaused() {
  const { base } = useTasks();
  const held = new Set(useQueues(base).value?.flatMap((q) => (q.paused && q.name.startsWith("fn:") ? [q.name.slice(3)] : [])));
  return (f: Pick<Fn, "id" | "paused">) => (f.paused ? "itself" : held.has(f.id) ? "queue" : undefined);
}
/** Their addresses by their host, as everywhere. */
export const useTopics = (base: string) => useKnown<Topic[]>(`${base}/topics`, { every: 30_000, read: () => callQuiet<Topic[]>(`${base}/topics`).then((all) => all.map((t) => ({ ...t, endpoints: t.endpoints.map((e) => ({ ...e, url: plain(e.url) })) }))) });
/** The server itself: what it's called and whether it's protected. */
export const aboutPath = (ref: string) => `${TASKS_SERVERS}/${encodeURIComponent(ref)}`;
export const useAbout = (ref: string) => useKnown<TasksServer>(aboutPath(ref), { every: 30_000, read: () => tasksServersApi.get(ref) });
/** When it was made (unix seconds), where a chart of it begins. */
export const useMade = (ref: string) => (useAbout(ref).value?.created_at ?? 0) / 1000 || undefined;
/**
 * Shows it at once, on the card too, and sends it. Where it isn't saved, reading it again shows what was
 * there. Protecting it changes who may open what it holds: `who` reads that again before it's said to be saved.
 */
export async function change(server: TasksServer, to: Partial<Pick<TasksServer, "name" | "protected">>, who: () => Promise<unknown>) {
  const path = aboutPath(server.id);
  setKnown<TasksServer>(path, (s) => ({ ...s, ...to }));
  const now = await saving(path, () => tasksServersApi.change(server.id, to)).catch((e) => {
    setKnown<TasksServer>(path, () => server);
    throw e;
  });
  workspace.refreshViews([tasksServer(now)]);
  if (to.protected !== undefined) await who();
}
export type Source = Pick<App, "id" | "url" | "synced_at" | "sdk"> & { functions: number };
export const useApps = (base: string) => useKnown<Source[]>(`${base}/apps`, { every: 30_000, read: () => callQuiet<App[]>(`${base}/apps`).then((all) => all.map((a) => ({ id: a.id, url: plain(a.url), synced_at: a.synced_at, sdk: a.sdk, functions: a.functions.length }))) });
/** Without the hash that comes with each. */
export type Key = Omit<ApiKey, "hash">;
export const useKeys = (base: string | null) => useKnown<Key[]>(base && `${base}/api-keys`, { every: 30_000, read: () => callQuiet<ApiKey[]>(`${base}/api-keys`).then((all) => all.map(({ hash: _, ...key }) => key)) });
export const useWorkers = (base: string | null) => useKnown<Stats["nodes"]>(base && `${base}/stats`, { every: 15_000, read: () => callQuiet<Stats>(`${base}/stats`).then((s) => s.nodes) });

/** How many of its last runs a function shows. */
export const strip = 20;
/** Functions the overview has room for. */
export const room = 6;
export type Latest = { /** Each function's last runs, the newest first, as far as they were asked for. */ of: Readonly<Record<string, readonly Run[]>>; failed: readonly Run[]; /** There are older failed ones. */ more: boolean; /** Those with the most to say, first. */ first: readonly string[] };
/** The run a function fails with now, as Tasks says it: one answer for the card, the page's header and its lists. */
export const failing = (f: Pick<Fn, "last"> | undefined) => (f?.last?.status === "failed" ? f.last : undefined);
/** The failed runs nothing took the place of, by function: those with the newest first. */
export const unanswered = (failed: readonly Run[]) => Object.entries(grouped(failed.filter((r) => !r.next))).map(([fn, runs]) => ({ fn, runs }));

function grouped(runs: readonly Run[]) {
  const of: Record<string, Run[]> = {};
  for (const r of runs) (of[r.fn] ??= []).push(r);
  return of;
}
/** One answer for the whole overview: the last runs of all, those that failed, and the rest of what its rows show. */
async function latest(base: string): Promise<Latest> {
  const [fns, recent, failed] = await Promise.all([read.functions(base), read.runs(base, { limit: 100 }), read.runs(base, { status: "failed", limit: 100 })]);
  const of: Record<string, readonly Run[]> = grouped(recent.list);
  const ask = async (some: readonly string[]) => {
    // With nothing older, what's here is all there is.
    if (!recent.more) return;
    await Promise.all(some.filter((id) => (of[id]?.length ?? 0) < strip).map(async (id) => void (of[id] = (await read.runs(base, { function: id, limit: strip })).list)));
  };
  const last = (f: Fn) => Math.max(of[f.id]?.[0].at ?? 0, f.last?.at ?? 0);
  const first = [...fns].sort((a, b) => Number(!!failing(b)) - Number(!!failing(a)) || last(b) - last(a)).map((f) => f.id);
  await ask(first.slice(0, room));
  return { of, failed: failed.list, more: !!failed.more, first };
}
export const useLatest = (base: string) => useKnown<Latest>(`${base}/runs?latest`, { every: 15_000, read: () => latest(base) });

const day = 86_400;
export const spans = { "7d": 7, "30d": 30, "90d": 90 } as const;
export type Span = keyof typeof spans;
/** Tasks counts by the day. Those are real, and what the chart draws until it's asked by the hour. `made`: there's nothing before that, not none. */
export function useDays(base: string, span: Span, made?: number): Heard<Series> {
  const path = `${base}/usage?days=${spans[span]}`;
  const heard = useKnown<Series>(path, {
    every: 60_000,
    read: async () => {
      const { period, daily } = await callQuiet<UsageReport>(path);
      const of = new Map(daily.map((d) => [d.day, d.usage]));
      const days = Array.from({ length: period.days }, (_, i) => of.get(period.start_day + i));
      const each = (key: "runs" | "steps" | "events" | "published" | "deliveries" | "delivered" | "failed_attempts" | "dead" | "bytes_in" | "bytes_out") => days.map((u) => (u?.[key] ?? 0) / day);
      const series = { runs: each("runs"), steps: each("steps"), events: each("events"), messages: each("published"), delivered: each("delivered"), failed_tries: each("failed_attempts"), given_up: each("dead"), tries: each("deliveries"), came: each("bytes_in"), went: each("bytes_out") };
      const totals = Object.fromEntries(Object.entries(series).map(([k, v]) => [k, Math.round(v.reduce((a, n) => a + n, 0) * day)]));
      return { range: span === "7d" ? "7d" : "30d", step_s: day, from: period.start_day * day, to: (period.end_day + 1) * day, awake: days.map(() => 1), series, totals };
    },
  });
  const all = heard.value;
  const value = useMemo(() => all && begun(all, made), [all, made]);
  return { ...heard, value };
}
/** What this one costs roll's operator at AWS's list prices, and the servers all of them share. An estimate, not a bill. */
export function useCost(base: string) {
  const path = `${base}/usage?days=${spans["30d"]}`;
  return useKnown(`${path}&cost`, {
    every: 60_000,
    read: async () => {
      const { cost, period, projected_month_usd } = await callQuiet<UsageReport>(path);
      return { items: cost.items, days: period.days, always: cost.fixed_usd_per_month, what: cost.fixed, month: projected_month_usd, million: cost.usd_per_million_messages };
    },
  });
}
/** Whole days before it was made are left out, unless something was counted in them. */
export function begun(all: Series, made = 0): Series {
  const first = all.awake.findIndex((_, i) => all.from + (i + 1) * day > made || Object.values(all.series).some((of) => of?.[i]));
  if (first < 1) return all;
  const cut = <T,>(of: readonly T[]) => of.map((v, i) => (i < first ? null : v));
  return { ...all, awake: cut(all.awake), series: Object.fromEntries(Object.entries(all.series).map(([k, of]) => [k, of && cut(of)])) };
}

/** A list that goes on: its newest page is live, and older ones are added under it. */
export function usePages<T extends { id: string }>(key: string, first: Heard<List<T>>, ask: (cursor: string) => Promise<List<T>>) {
  const [kept, keep] = useState<{ key: string; list: readonly T[]; more: string | null }>();
  const old = kept?.key === key ? kept : undefined;
  const newest = first.value?.list ?? [];
  const has = new Set(newest.map((r) => r.id));
  const list = old ? [...newest, ...old.list.filter((r) => !has.has(r.id))] : newest;
  const more = old ? old.more : (first.value?.more ?? null);
  const older = async () => {
    const p = await ask(more!);
    keep({ key, list: [...list, ...p.list], more: p.more });
  };
  return { list, older: more ? older : undefined };
}
export const useRuns = (base: string, of: RunsOf) => useKnown<List<Run>>(`${base}/runs${query({ ...of, limit: 50 })}`, { every: 5000, read: () => read.runs(base, { ...of, limit: 50 }) });

export type Tasks = {
  base: string;
  /** Whether this server writes down who opens what it holds. Undefined until it has said. */
  keeps?: boolean;
  fns: readonly Fn[];
  functions: Heard<Fn[]>;
  latest: Heard<Latest>;
  schedules: Heard<Schedule[]>;
  /** What's being done now, by its key. */
  busy: string | null;
  /** Does something, and says over the page what didn't happen when it can't: "The run wasn't canceled". */
  act: <T>(key: string, not: string, work: () => Promise<T>) => Promise<{ got: T } | null>;
  /** How the runs somebody just continued or repeated do, by function. */
  went: Readonly<Record<string, Went>>;
  follow: (fn: string, ids: readonly string[]) => void;
  /** Opens "Run" with this filled in. */
  begin: (draft: Draft) => void;
};
export const OpenTasks = createContext<Tasks | null>(null);
export function useTasks() {
  const t = useContext(OpenTasks);
  if (!t) throw new Error("useTasks is for the page of Tasks");
  return t;
}
