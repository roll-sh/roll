import { setKnown, useKnown } from "@/lib/known";
import { storageApi, type AccessKey, type Bucket, type CreatedKey, type Permission, type StorageInfo, type StorageUsage, type StorageUsageAll } from "@/lib/storage-api";
import type { Bill } from "../../resource/numbers";
import { asked, keeps, openness, spans, type Span } from "../../resource/bucket/data";

/** Each asks only when `runs`: the server refuses everybody who doesn't run this roll. */
export const useBuckets = (runs: boolean) => useKnown<Bucket[]>(runs ? "/v1/storage/buckets?all" : null, { every: 30_000, read: () => asked(storageApi.buckets()) });
const keys = "/v1/storage/keys";
export const useKeys = (runs: boolean) => useKnown<AccessKey[]>(runs ? keys : null, { every: 60_000, read: () => asked(storageApi.keys()) });
const usage = (days: number) => `/v1/storage/usage?days=${days}`;
export const useUsage = (days: number, runs: boolean) => useKnown<StorageUsageAll>(runs ? usage(days) : null, { every: 300_000, read: () => asked(storageApi.usageAll(days)) });

export const useInfo = (runs: boolean) => useKnown<StorageInfo>(runs ? "/v1/storage" : null, { every: 60_000, read: () => asked(storageApi.info()) });

/** A month is metered in whole UTC days, so this one is its days so far. */
export const monthDays = () => new Date().getUTCDate();
export function billOf({ daily, cost }: StorageUsageAll): Bill {
  const month = new Date().toISOString().slice(0, 7);
  const usd = new Map(daily.map((d) => [d.day, d.usd]));
  return {
    month,
    metered: true,
    total_usd: cost.total_usd,
    projected_usd: monthDays() > 1 ? cost.projected_month_usd : null,
    days: Array.from({ length: monthDays() }, (_, i) => `${month}-${String(i + 1).padStart(2, "0")}`).map((day) => ({ day, usd: usd.get(day) ?? 0 })),
    parts: [
      { key: "stored", usd: cost.storage_usd },
      { key: "out", usd: cost.egress_usd + cost.egress_cached_usd },
      { key: "reads", usd: cost.class_b_usd },
      { key: "writes", usd: cost.class_a_usd },
    ],
  };
}

/** A bucket with its branches: they're made from it and paid for with it. */
export type Row = {
  name: string;
  is: ReturnType<typeof openness>;
  branches: number;
  stored: number;
  /** What it stored each day of the range; `null` before it was made. */
  line: (number | null)[];
  /** How much more than at the start of the range: all of it when it was made since. */
  grew: number;
  /** This month so far; not there while it's asked. */
  usd?: number;
  /** Files the last check found missing or cut. */
  damaged: number;
};
const DAY = 86_400_000;

export function rowsOf(buckets: readonly Bucket[], span: Span, range?: StorageUsageAll, month?: StorageUsageAll): Row[] {
  const by = (all?: StorageUsageAll) => new Map<string, StorageUsage>(all?.buckets.map((u) => [u.bucket, u]));
  const [used, paid] = [by(range), by(month)];
  const from = new Map(buckets.map((b) => [b.name, b.parent?.name]));
  /** What it was made from in the end: a branch can have branches. */
  const root = (name: string) => {
    for (let n = 0; n < 100; n++) {
      const up = from.get(name);
      if (up === undefined || !from.has(up)) break;
      name = up;
    }
    return name;
  };
  const sets = Map.groupBy(buckets, (b) => root(b.name));
  const today = Math.floor(Date.now() / DAY);
  const days = Array.from({ length: spans[span] }, (_, i) => new Date((today - spans[span] + 1 + i) * DAY).toISOString().slice(0, 10));
  return buckets
    .filter((b) => root(b.name) === b.name)
    .map((b) => {
      const all = sets.get(b.name)!;
      const stored = all.reduce((n, k) => n + keeps(k), 0);
      const daily = all.map((k) => new Map(used.get(k.name)?.daily.map((d) => [d.day, d.storage_bytes])));
      const line = days.map((day) => (daily.some((d) => d.has(day)) ? daily.reduce((n, d) => n + (d.get(day) ?? 0), 0) : null));
      const first = line.find((n) => n !== null) ?? stored;
      const fresh = b.created_at > Date.now() - spans[span] * DAY;
      return { name: b.name, is: openness(b), damaged: all.reduce((n, k) => n + (k.damaged ?? 0), 0), branches: all.length - 1, stored, line, grew: stored - (fresh ? 0 : first), usd: month && all.reduce((n, k) => n + (paid.get(k.name)?.cost.total_usd ?? 0), 0) };
    });
}
/** What this month's bill has for buckets that aren't there any more. */
export const goneOf = (buckets: readonly Bucket[], month?: StorageUsageAll) => {
  const names = new Set(buckets.map((b) => b.name));
  const gone = month?.buckets.filter((u) => !names.has(u.bucket) && u.cost.total_usd > 0) ?? [];
  return { count: gone.length, usd: gone.reduce((n, u) => n + u.cost.total_usd, 0) };
};

/** Keys that open several buckets, or all there are, first. One bucket's own are in its settings. */
export const wideOf = (keys: readonly AccessKey[]) =>
  keys.filter((k) => !k.buckets || k.buckets.length > 1).sort((a, b) => +!b.buckets - +!a.buckets || (b.last_used_at ?? 0) - (a.last_used_at ?? 0));
/** For one bucket that isn't there, so no bucket's settings have it. */
export const strayOf = (keys: readonly AccessKey[], buckets: readonly Bucket[]) => keys.filter((k) => k.buckets && k.buckets.length < 2 && !buckets.some((b) => b.name === k.buckets![0]));
/** Made more than a week ago and never used: it's either lost or not needed. */
export const idle = (k: AccessKey) => !k.last_used_at && k.created_at < Date.now() - 7 * DAY;
/** The secret is answered this once. The list has the key at once, without it. */
export async function makeKey(name: string, may: Permission, buckets: string[] | null): Promise<CreatedKey> {
  const made = await asked(storageApi.createKey(name, may, buckets));
  const { secret_access_key: _, ...listed } = made;
  setKnown<AccessKey[]>(keys, (was) => [listed, ...was]);
  return made;
}
export async function deleteKey({ id }: AccessKey) {
  await asked(storageApi.deleteKey(id));
  setKnown<AccessKey[]>(keys, (was) => was.filter((k) => k.id !== id));
}
