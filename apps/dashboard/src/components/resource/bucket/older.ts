import { unlessClosed } from "@/lib/not-open";
import { storageApi, type AccessKey, type BucketKeys, type CreatedKey, type FindOnly, type FindPage, type ObjectList } from "@/lib/storage-api";
import { asked, isOlder, openBefore } from "./data";
import { kindOf } from "./files/look";
import { nameOf, trail, within } from "./folder";

/**
 * The bucket's lists and keys, also from a server from before rules for folders (`isOlder`), out of what that
 * one has. Goes away once every server has them.
 */

/** Which files anyone can open isn't said there: it's all of them or none, as the bucket's own settings are. */
const told = (name: string, p: ObjectList): ObjectList => (openBefore(name) ? { ...p, objects: p.objects.map((o) => ({ ...o, public: true })), public_prefixes: p.prefixes } : p);
export const objects = async (name: string, opts: Parameters<typeof storageApi.objects>[1]) => {
  const p = await asked(storageApi.objects(name, opts));
  return isOlder() ? told(name, p) : p;
};

type Look = NonNullable<Parameters<typeof storageApi.find>[1]>;
const like = ({ kind, min_size = 0, max_size = Infinity, since = 0, before = Infinity }: FindOnly, o: ObjectList["objects"][number]) =>
  o.size >= min_size && o.size <= max_size && o.last_modified >= since && o.last_modified <= before && (!kind || kindOf({ name: nameOf(o.key), type: o.content_type }) === kind);
/** Reads the names itself, a thousand a look. The order is whoever asks: each look has all of its own part. */
async function through(name: string, { prefix = "", name: typed, deep, only, limit, cursor }: Look): Promise<FindPage> {
  const q = typed?.toLowerCase();
  const p = await objects(name, { prefix, delimiter: deep || q ? undefined : "/", limit, cursor });
  const has = (path: string) => !q || nameOf(path).toLowerCase().includes(q);
  // Folders are only there as the way to a file.
  const folders = q ? [...new Set(p.objects.flatMap((o) => trail(o.key.endsWith("/") ? o.key : within(o.key))))].filter((f) => f.length > prefix.length && has(f)) : p.prefixes;
  return {
    objects: p.objects.filter((o) => has(o.key) && (!only || like(only, o))),
    prefixes: only ? [] : folders,
    public_prefixes: openBefore(name) ? folders : [],
    looked: p.objects.length,
    more: false,
    without_private: false,
    next_cursor: p.next_cursor,
  };
}
export const find = (name: string, opts: Look, signal?: AbortSignal) => (isOlder() ? through(name, opts) : asked(storageApi.find(name, opts, signal)));

/** Out of the account's keys, which only whoever runs this roll is told: everybody else is refused once and not asked again. */
async function among(name: string): Promise<BucketKeys> {
  const all = await unlessClosed("storage keys", () => asked(storageApi.keys()));
  const own = (k: AccessKey) => k.buckets?.length === 1 && k.buckets[0] === name;
  const every = all.filter((k) => !k.buckets).length;
  return { keys: all.filter(own), others: every + all.filter((k) => k.buckets?.includes(name) && !own(k)).length, every: { keys: every, roles: 0 } };
}
export const keysOf = (name: string) => (isOlder() ? among(name) : asked(storageApi.bucketKeys(name)));
export const makeKey = (bucket: string, name: string, right: "read" | "write"): Promise<CreatedKey> => asked(isOlder() ? storageApi.createKey(name, right, [bucket]) : storageApi.createBucketKey(bucket, name, right));
export const endKey = (bucket: string, id: string) => asked(isOlder() ? storageApi.deleteKey(id) : storageApi.endBucketKey(bucket, id));
