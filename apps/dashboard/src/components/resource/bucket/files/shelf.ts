import { useEffect, useSyncExternalStore } from "react";
import type { FindOnly, FolderSize, Hidden, ObjectSummary } from "@/lib/storage-api";
import { nameOf } from "../folder";
import { find, objects } from "../older";

export type Item = {
  /** As the bucket has it; a folder's ends with `/`. */
  path: string;
  name: string;
  dir: boolean;
  /** A folder's, all the way down; not known while it isn't counted yet. */
  bytes?: number;
  count?: number;
  /** When a file was changed, or one was last put in a folder (Unix ms). */
  at?: number;
  type?: string | null;
  /** Anyone may open it; a folder: a file put in it now. */
  open: boolean;
};
export type By = "name" | "size" | "modified";
export type Sort = { by: By; desc: boolean };
/** What a list is of: a folder, everything under it (`deep`), or what has `q` in its name. */
export type Ask = { dir: string; q: string; deep: boolean; sort: Sort; /** Only files like this, and no folders. */ only?: FindOnly };

/** One list, as far as it's known. */
export type Listing = {
  items: readonly Item[];
  /** What the folder holds, private files included. */
  size?: FolderSize;
  /** What's in it and isn't this person's to see. */
  hidden: Hidden;
  /** The first count of the bucket is still going. */
  counting: boolean;
  /** Names read so far, where it was looked for. */
  looked: number;
  /** Private files weren't looked at. */
  blind: boolean;
  /** There's more in this order than is kept. */
  cut: boolean;
  more: boolean;
  /** All of it came in one page. */
  whole: boolean;
  heard: boolean;
  asking: boolean;
  error?: Error;
};
const nothing: Listing = { items: [], hidden: { objects: 0, prefixes: 0 }, counting: false, looked: 0, blind: false, cut: false, more: false, whole: false, heard: false, asking: true };

type Entry = { ask: Ask; view: Listing; cursor: string | null; pages: number; readers: number; run?: AbortController };
type Page = Pick<Listing, "size" | "hidden" | "counting" | "looked" | "blind" | "cut"> & { items: Item[]; next: string | null };

/** The most one answer has, and the most that's kept of an order the server can't page through. */
const most = 1000;
/** The server looks for about a second at a time. After this many it waits to be asked again. */
const looks = 10;
const kept = 60;
/** A list longer than this isn't read again behind somebody's back. */
const short = 5;

const keyOf = ({ dir, q, deep, sort, only }: Ask) => [sort.by, +sort.desc, +deep, only?.kind, only?.min_size, only?.since, q, dir].join("\n");
/** In the order of names pages follow each other. In any other, each look has the best of its own part. */
const paged = ({ sort }: Ask) => sort.by === "name" && !sort.desc;

const natural = new Intl.Collator("en", { numeric: true }).compare;
export const compare = ({ by, desc }: Sort) => {
  const way = desc ? -1 : 1;
  return (a: Item, b: Item) =>
    by === "name"
      ? +b.dir - +a.dir || natural(a.path, b.path) * way
      : by === "size"
        ? ((a.bytes ?? 0) - (b.bytes ?? 0)) * way || natural(a.path, b.path)
        : +(a.at === undefined) - +(b.at === undefined) || ((a.at ?? 0) - (b.at ?? 0)) * way || natural(a.path, b.path);
};
const byPath = (a: Item, b: Item) => (a.path < b.path ? -1 : 1);

const file = (o: ObjectSummary): Item => ({ path: o.key, name: nameOf(o.key), dir: false, bytes: o.size, at: o.last_modified, type: o.content_type, open: !!o.public });
function rows(objects: readonly ObjectSummary[], prefixes: readonly string[], open: readonly string[], sizes: Record<string, FolderSize> = {}) {
  const anyone = new Set(open);
  return [
    ...prefixes.map((path): Item => ({ path, name: nameOf(path), dir: true, bytes: sizes[path]?.bytes, count: sizes[path]?.objects, at: sizes[path]?.last_put_at ?? undefined, open: anyone.has(path) })),
    // A folder's own marker isn't a file.
    ...objects.filter((o) => !o.key.endsWith("/")).map(file),
  ];
}

/**
 * What's known of one bucket's files, for as long as Files is on screen. Names of files are what somebody
 * stored, so this is never `lib/known.ts`: it's gone with the component that holds it.
 */
export class Shelf {
  private lists = new Map<string, Entry>();
  private readers = new Set<() => void>();
  /** Counts what was changed here: an answer from before a change isn't shown over it. */
  private turn = 0;

  constructor(readonly bucket: string) {}

  subscribe = (read: () => void) => {
    this.readers.add(read);
    return () => void this.readers.delete(read);
  };
  view = (key: string) => this.lists.get(key)?.view ?? nothing;

  private put(e: Entry, to: Partial<Listing>) {
    e.view = { ...e.view, ...to };
    this.readers.forEach((read) => read());
  }

  /** Reads a list for as long as somebody looks at it. A search nobody looks at any more stops. */
  read(ask: Ask) {
    const key = keyOf(ask);
    let e = this.lists.get(key);
    if (e) this.lists.delete(key);
    else e = { ask, view: nothing, cursor: null, pages: 0, readers: 0 };
    // The last one asked for is the last one forgotten.
    this.lists.set(key, e);
    for (const [k, old] of this.lists) {
      if (this.lists.size <= kept) break;
      if (!old.readers) this.lists.delete(k);
    }
    const it = e;
    it.readers++;
    if (it.readers === 1) void (it.view.heard || it.view.error ? this.renew(it) : this.pull(it));
    return () => {
      if (--it.readers) return;
      it.run?.abort();
      it.run = undefined;
    };
  }

  /** The next page, or a longer look. */
  more(ask: Ask) {
    const e = this.lists.get(keyOf(ask));
    if (e && !e.run && (e.cursor || !e.view.heard)) void this.pull(e);
  }

  private async look({ dir: prefix, q, deep, sort, only }: Ask, cursor: string | null, signal: AbortSignal): Promise<Page> {
    if (!q && !only && sort.by === "name" && !sort.desc) {
      const p = await objects(this.bucket, { prefix, delimiter: deep ? undefined : "/", limit: most, cursor });
      return { items: rows(p.objects, p.prefixes, p.public_prefixes, p.sizes).sort(byPath), size: p.sizes?.[prefix], hidden: p.hidden, counting: !!p.counting, looked: 0, blind: false, cut: false, next: p.next_cursor };
    }
    const p = await find(this.bucket, { prefix, name: q || undefined, deep, only, sort: sort.by, order: sort.desc ? "desc" : "asc", limit: most, cursor }, signal);
    return { items: rows(p.objects, p.prefixes, p.public_prefixes, p.sizes), hidden: nothing.hidden, counting: false, looked: p.looked, blind: p.without_private, cut: p.more, next: p.next_cursor };
  }
  /** One more page after what's there. */
  private join(ask: Ask, was: Listing, p: Page): Listing {
    let items: Item[];
    let cut = was.cut;
    if (paged(ask)) {
      // A folder whose files begin on one page and go on over the next is found twice.
      const had = ask.q ? new Set(was.items.map((i) => i.path)) : null;
      items = [...was.items, ...(had ? p.items.filter((i) => !had.has(i.path)).sort(byPath) : p.items)];
    }
    else {
      const all = new Map([...was.items, ...p.items].map((i) => [i.path, i]));
      items = [...all.values()].sort(compare(ask.sort));
      cut ||= p.cut || items.length > most;
      items = items.slice(0, most);
    }
    const hidden = { objects: was.hidden.objects + p.hidden.objects, prefixes: was.hidden.prefixes + p.hidden.prefixes };
    return { items, size: p.size ?? was.size, hidden, counting: p.counting, looked: was.looked + p.looked, blind: was.blind || p.blind, cut, more: !!p.next, whole: !was.heard && !p.next, heard: true, asking: true };
  }

  private async pull(e: Entry) {
    const run = (e.run = new AbortController());
    const { signal } = run;
    this.put(e, { asking: true, error: undefined });
    try {
      let got = 0;
      for (let n = 0; n < looks; n++) {
        const p = await this.look(e.ask, e.cursor, signal);
        if (signal.aborted) return;
        e.cursor = p.next;
        e.pages++;
        got += p.items.length;
        this.put(e, this.join(e.ask, e.view, p));
        if (!p.next || (paged(e.ask) && got >= 100)) break;
      }
    } catch (error) {
      if (!signal.aborted) this.put(e, { error: error as Error });
    } finally {
      if (e.run === run) {
        e.run = undefined;
        this.put(e, { asking: false });
      }
    }
  }
  /** Reads it again from the start. What's there stays until the new one is complete. */
  private async renew(e: Entry): Promise<void> {
    if (e.pages > short) return;
    e.run?.abort();
    const run = (e.run = new AbortController());
    const { signal } = run;
    const [turn, pages] = [this.turn, Math.max(1, e.pages)];
    let view = nothing;
    let cursor: string | null = null;
    let n = 0;
    try {
      do {
        const p: Page = await this.look(e.ask, cursor, signal);
        if (signal.aborted) return;
        view = this.join(e.ask, view, p);
        cursor = p.next;
        n++;
      } while (cursor && n < pages);
      if (turn !== this.turn) return void setTimeout(() => e.readers && this.renew(e));
      Object.assign(e, { cursor, pages: n });
      this.put(e, { ...view, asking: false });
    } catch (error) {
      // What was heard stays, unless it isn't this person's to see any more.
      const status = (error as { status?: number }).status;
      if (!signal.aborted && (!e.view.heard || status === 401 || status === 403)) this.put(e, { ...nothing, asking: false, error: error as Error });
    } finally {
      if (e.run === run) e.run = undefined;
    }
  }

  /** Something changed: what's on screen is read again, the rest is forgotten. */
  again = () => {
    this.turn++;
    for (const [key, e] of this.lists) {
      if (e.readers) void this.renew(e);
      else this.lists.delete(key);
    }
  };
  /** Somebody else may have changed something: only what's cheap to ask for. */
  glance = () => {
    for (const e of this.lists.values()) if (e.readers && !e.run && e.view.heard && e.pages === 1 && paged(e.ask) && !e.ask.q) void this.renew(e);
  };
  /** These are gone, before the server has said so. */
  drop = (paths: ReadonlySet<string>) => {
    this.turn++;
    const folders = [...paths].filter((p) => p.endsWith("/"));
    const gone = (p: string) => paths.has(p) || folders.some((f) => p.startsWith(f));
    for (const e of this.lists.values()) if (e.view.items.some((i) => gone(i.path))) this.put(e, { items: e.view.items.filter((i) => !gone(i.path)) });
  };
}

/** What a whole listing's hidden files and folders weigh together. */
export function unseenBytes({ items, size, hidden, more }: Listing) {
  if (!size || more || !(hidden.objects + hidden.prefixes)) return undefined;
  return Math.max(0, size.bytes - items.reduce((n, i) => n + (i.bytes ?? 0), 0));
}

/** One list, read while it's asked for (`null`: none). */
export function useListing(shelf: Shelf, ask: Ask | null): Listing {
  const key = ask && keyOf(ask);
  const view = useSyncExternalStore(
    shelf.subscribe,
    () => (key === null ? nothing : shelf.view(key)),
    () => nothing,
  );
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `key` is all of `ask`
  useEffect(() => (ask ? shelf.read(ask) : undefined), [shelf, key]);
  return view;
}
