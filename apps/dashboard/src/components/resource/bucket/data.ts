import { createContext, useContext } from "react";
import { ahead, forgetKnown, setKnown, useKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { storageApi, type Bucket, type FindPage, type FolderAccess, type FolderSize, type Hidden, type ObjectSummary, type StorageUsage } from "@/lib/storage-api";
import { bucketLook, keeps, openness, rulesOf } from "@/lib/storage-buckets";
import { StorageError, subscribe } from "@/lib/storage-session";
import { keepUp } from "@/lib/workspace-store";
import { spendAhead, type Series } from "../numbers";

export { bucketLook as lookOf, keeps, openness, rulesOf };

export const pathOf = (name: string) => `/v1/storage/buckets/${encodeURIComponent(name)}`;

// Another account, or a console user who signed in or out: nothing heard before is theirs.
if (typeof window !== "undefined") subscribe(() => (forgetKnown(), void keepUp()));

/** The storage client's own errors, as the page's parts know them: a refusal then reads as one. */
export const asked = <T>(answer: Promise<T>): Promise<T> =>
  answer.catch((e) => {
    // fetch itself fails with a TypeError whose words are the browser's.
    throw e instanceof StorageError ? new ApiError(e.message, e.status, e.code ?? undefined) : e instanceof TypeError ? new Error("Can't reach roll. Check your connection") : e;
  });

/** The bucket, without the secret its webhooks are signed with (Settings asks for that when somebody copies it). */
export type Known = Bucket;
/** Of a server from before rules for folders: its buckets, and whether anyone may open their files. */
const before = new Map<string, boolean>();
/**
 * Whether the server is from before rules for folders (`Bucket.folders`). `older.ts` does what it can with what
 * that one has, and the page leaves the rest out: nothing is asked for that isn't there.
 */
export const isOlder = () => before.size > 0;
export const openBefore = (name: string) => !!before.get(name);
/** Every answer says which server it is. */
export function tellServer(b: Bucket) {
  if (b.folders === undefined) before.set(b.name, openness(b) === "public");
  else before.clear();
}
const bare = (b: Bucket): Known => (tellServer(b), b.notifications?.webhook_secret ? { ...b, notifications: { ...b.notifications, webhook_secret: "" } } : b);
const read = (name: string) => asked(storageApi.bucket(name)).then(bare);
export const useBucket = (name: string) => useKnown<Known>(pathOf(name), { every: 10_000, read: () => read(name) });
type Branches = ReadonlyMap<string, Known>;
const most = 40;
/** The first of a bucket's branches and of theirs, a few asked for at a time. One that doesn't answer is left out. */
export const useBranches = ({ name, branches }: Known) =>
  useKnown<Branches>(`${pathOf(name)}/branches?${branches.length}`, {
    every: 60_000,
    read: async () => {
      const all = new Map<string, Known>();
      for (let level = branches; level.length && all.size < most; ) {
        const ask = level.slice(0, most - all.size);
        const next: string[] = [];
        for (let i = 0; i < ask.length; i += 8) {
          const some = await Promise.allSettled(ask.slice(i, i + 8).map(read));
          for (const b of some) if (b.status === "fulfilled") all.set(b.value.name, b.value), next.push(...b.value.branches);
        }
        level = next.filter((n) => !all.has(n));
      }
      return all;
    },
  });
/** In the order they're listed: each with its own right under it, and how deep it is. */
export function inOrder(main: Bucket, all?: Branches) {
  const rows: { name: string; deep: number; of?: Known }[] = [];
  const add = (names: readonly string[], deep: number) => {
    for (const name of names) {
      if (rows.some((r) => r.name === name)) continue;
      const of = all?.get(name);
      rows.push({ name, deep, of });
      if (of) add(of.branches, deep + 1);
    }
  };
  add(main.branches, 0);
  return rows;
}
/** The buckets it was made from, the nearest first, as far as this person may see them. */
async function madeFrom(name: string) {
  const ids: string[] = [];
  for (let at = await read(name); at.parent && ids.length < 20; ) {
    const { id, name: up } = at.parent;
    ids.push(id);
    const next = await read(up).catch(() => null);
    // Another bucket can have the name by now.
    if (next?.id !== id) break;
    at = next;
  }
  return ids;
}
/** Whether that's a branch of this bucket, or of one of its branches. Not there while it isn't known. */
export function useIsBranch(main?: Known, name?: string): boolean | undefined {
  const near = !!main && !!name && main.branches.includes(name);
  const far = main && name && !near && name !== main.name ? name : null;
  const up = useKnown<string[]>(far && `${pathOf(far)}/from`, { read: () => madeFrom(far!) });
  if (!main || !name) return undefined;
  if (!far) return near;
  return up.value ? up.value.includes(main.id) : up.error ? false : undefined;
}
/** The answer holds the rules that hold now. One that isn't in it wasn't kept, and that's said. */
export function tookThem(now: Bucket, folders: Record<string, FolderAccess | null>) {
  if (Object.entries(folders).some(([f, access]) => (now.folders?.[f] ?? null) !== access)) throw new Error("This server doesn't know rules for folders yet. Nothing was changed");
}
/** What a change answered. */
export const heard = (b: Bucket) => setKnown<Known>(pathOf(b.name), () => bare(b));
export const setBucket = (name: string, to: (b: Known) => Known) => setKnown<Known>(pathOf(name), to);

/** Roll's own records only: no file is listed or opened, and nothing is written in a log. */
export function bucketAhead(name: string) {
  ahead(pathOf(name), () => read(name));
  daysAhead(name, "30d");
  spendAhead(pathOf(name));
}

const DAY = 86_400;
export const spans = { "7d": 7, "30d": 30, "90d": 90 } as const;
export type Span = keyof typeof spans;
const usagePath = (name: string, span: Span) => `${pathOf(name)}/usage?days=${spans[span]}`;
/** Storage is metered by the day (UTC), so a step is a day and what's counted is that day's. A day without a row had no requests. */
export function seriesOf(daily: StorageUsage["daily"], span: Span): Series {
  const of = new Map(daily.map((d) => [d.day, d]));
  const today = Math.floor(Date.now() / 1000 / DAY);
  const rows = Array.from({ length: spans[span] }, (_, i) => of.get(new Date((today - spans[span] + 1 + i) * DAY * 1000).toISOString().slice(0, 10)));
  const series = {
    reads: rows.map((d) => d?.class_b ?? 0),
    writes: rows.map((d) => d?.class_a ?? 0),
    out: rows.map((d) => d?.egress_bytes ?? 0),
    cached: rows.map((d) => d?.egress_cached_bytes ?? 0),
    in: rows.map((d) => d?.bytes_in ?? 0),
    stored: rows.map((d) => d?.storage_bytes ?? null),
    usd: rows.map((d) => d?.usd ?? 0),
  };
  return { range: span === "7d" ? "7d" : "30d", step_s: DAY, from: (today - spans[span] + 1) * DAY, to: (today + 1) * DAY, awake: rows.map(() => 1), series, totals: {} };
}
const days = async (name: string, span: Span) => seriesOf((await asked(storageApi.usage(name, spans[span]))).daily, span);
export const useDays = (name: string, span: Span) => useKnown<Series>(usagePath(name, span), { every: 300_000, read: () => days(name, span) });
export const daysAhead = (name: string, span: Span) => ahead(usagePath(name, span), () => days(name, span));

export type FolderRow = FolderSize & { /** As the bucket has it, with its `/`. */ path: string; /** A file put in it now could be opened by anyone. */ open: boolean };
/** What a bucket holds by its top folders: names of folders and sizes, never a file's name. */
export type Inside = {
  /** The biggest first. */
  folders: readonly FolderRow[];
  /** All of it, and in a branch what it shares too: `Bucket.objects` counts only its own. Not there while it's counted. */
  total?: FolderSize;
  /** Files in no folder. */
  loose: FolderSize;
  /** What's there and isn't this person's to see. */
  hidden: Hidden;
  /** There's more at the top than one answer has: the biggest are here, and `loose` isn't told apart. The same where the server doesn't count folders. */
  more: boolean;
  /** Not even a folder is in it. */
  empty: boolean;
  /** The first count is still going. */
  counting: { done: number; of: number } | null;
};
const page = 1000;
async function inside(name: string): Promise<Inside> {
  const list = await asked(storageApi.objects(name, { delimiter: "/", limit: page }));
  let { prefixes, sizes = {}, public_prefixes: open } = list;
  if (list.next_cursor && list.sizes) ({ prefixes, sizes, open } = await biggest(name));
  const folders = prefixes
    .filter((path) => sizes[path])
    .map((path) => ({ path, ...sizes[path], open: open.includes(path) }))
    .sort((a, b) => b.bytes - a.bytes || b.objects - a.objects);
  // A folder's own marker isn't a file.
  const files = list.objects.filter((o) => !o.key.endsWith("/"));
  return { folders, total: list.sizes?.[""], loose: { objects: files.length, bytes: sum(files) }, hidden: list.hidden, more: !!list.next_cursor || !list.sizes, empty: !list.objects.length && !list.prefixes.length && !list.hidden.objects && !list.hidden.prefixes, counting: list.counting ?? null };
}
const sum = (files: readonly ObjectSummary[]) => files.reduce((n, o) => n + o.size, 0);
/** The server looks for about a second at a time, and each look has the best of its own part. */
async function biggest(name: string) {
  const prefixes: string[] = [];
  const open: string[] = [];
  const sizes: Record<string, FolderSize> = {};
  let cursor: string | null = null;
  for (let look = 0; look < 5; look++) {
    const found: FindPage = await asked(storageApi.find(name, { sort: "size", order: "desc", limit: 50, cursor }));
    prefixes.push(...found.prefixes);
    open.push(...found.public_prefixes);
    Object.assign(sizes, found.sizes);
    cursor = found.next_cursor;
    if (!cursor) break;
  }
  return { prefixes, sizes, open };
}
export const useInside = (name: string) => useKnown<Inside>(`${pathOf(name)}/folders`, { every: 60_000, read: () => inside(name) });

export type Here = {
  /** The card's own bucket. */
  main: Known;
  /** The open one: that, or a branch of it, which is a bucket of its own. */
  bucket: Known;
  /** Reads it again, after something changed it. */
  again: () => Promise<void>;
};
export const BucketHere = createContext<Here | null>(null);
export function useHere() {
  const here = useContext(BucketHere);
  if (!here) throw new Error("useHere is for the bucket's own page");
  return here;
}
export const why = (e: unknown) => {
  const said = e instanceof Error ? e.message : String(e);
  return said.charAt(0).toUpperCase() + said.slice(1);
};
