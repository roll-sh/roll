import { formatBytes } from "@/lib/roll-api";
import { sealed } from "@/lib/storage-buckets";
import { storageApi, type Bucket, type FolderAccess, type Restored } from "@/lib/storage-api";
import { sessionDownload } from "@/lib/storage-session";
import { asked, heard, openness, rulesOf, tookThem, why } from "../data";
import { trail, within } from "../folder";
import type { Item } from "./shelf";
import { some } from "./words";

/** What the server takes in one call. */
const batch = 1000;

/** Whether the bucket keeps what's deleted from it. */
export const keeps = (b: Bucket) => b.versioning === "Enabled" || b.recover_days > 0;
/** What's asked before these go, Undo or not: how much it is, what stops, and until when it can be brought back. */
export function goes(b: Bucket, items: readonly Item[]) {
  const n = items.reduce((n, i) => n + (i.dir ? (i.count ?? 0) : 1), 0);
  const bytes = items.reduce((n, i) => n + (i.bytes ?? 0), 0);
  // A folder that isn't counted yet has more than it says.
  const much = items.some((i) => i.dir && i.count === undefined) ? "Every file in there goes." : `${some(n, "file")}, ${formatBytes(bytes)}.`;
  const [it, is, stops] = n === 1 ? ["it", "It's", "Links to it stop working."] : ["they", "They're", "Links to them stop working."];
  const back =
    b.versioning === "Enabled"
      ? `${n === 1 ? "Its" : "Their"} versions stay, so ${it} can be brought back from the trash.`
      : b.recover_days
        ? `${is} in the trash for ${some(b.recover_days, "day")} and can be brought back until then.`
        : `This bucket keeps nothing that's deleted: ${it} can't be brought back.`;
  return `${much} ${stops} ${back}`;
}

/** What one delete took: a folder or some files, and from when to when (the server's time). */
export type Window = { prefix?: string; keys?: string[]; since: number; until: number; /** Where it goes on. */ cursor?: string | null };
/** Gives back what was taken, or how far it got before it failed. */
export async function remove(b: Bucket, items: readonly Item[]): Promise<Window[]> {
  const files = items.filter((i) => !i.dir).map((i) => i.path);
  const of = [...items.filter((i) => i.dir).map((i) => ({ prefix: i.path })), ...Array.from({ length: Math.ceil(files.length / batch) }, (_, n) => ({ keys: files.slice(n * batch, (n + 1) * batch) }))];
  const out: Window[] = [];
  for (const one of of) {
    const { since, until } = await asked(storageApi.deleteMany(b.name, one));
    out.push({ ...one, since, until });
  }
  return out;
}
export type Back = { restored: number; taken: number };
/** It stopped in the middle: `so` far, and `on` goes on from there. */
export class Halfway extends Error {
  constructor(
    cause: unknown,
    readonly so: Back,
    readonly on: () => Promise<Back>,
  ) {
    super(why(cause));
  }
}
/** Brings back what was deleted then, a thousand files at a time. A file written since stays, and is counted in `taken`. */
export async function bringBack(b: Bucket, windows: readonly Window[], step?: (restored: number) => void, so: Back = { restored: 0, taken: 0 }): Promise<Back> {
  for (const [n, { prefix, keys, since, until, ...from }] of windows.entries()) {
    let cursor = from.cursor ?? null;
    do {
      try {
        const p: Restored = await asked(storageApi.restoreMany(b.name, { ...(keys ? { keys } : { prefix }), since, until, cursor }));
        so = { restored: so.restored + p.restored, taken: so.taken + p.taken };
        cursor = p.next_cursor;
      } catch (e) {
        throw new Halfway(e, so, () => bringBack(b, [{ ...windows[n], cursor }, ...windows.slice(n + 1)], step, so));
      }
      step?.(so.restored);
    } while (cursor);
  }
  return so;
}

/** The private folder something is in, if there is one: that one decides, whatever is said inside it. */
export const privateOver = (b: Bucket, path: string) => Object.keys(rulesOf(b)).find((f) => rulesOf(b)[f] === "private" && path !== f && path.startsWith(f));
/** Whether a new file there could be opened by anyone, as far as the bucket's own settings say. */
export function anyone(b: Bucket, folder: string) {
  if (b.folders === null) return false;
  const rules = Object.keys(rulesOf(b)).filter((f) => folder.startsWith(f));
  if (rules.some((f) => rulesOf(b)[f] === "private")) return false;
  return rules.length > 0 || b.public || b.policy_public;
}
/** What's said where a folder (or all of it, `""`) is private: a branch has the files too, with its own settings. */
export function openInBranches(branches: ReadonlyMap<string, Bucket> | undefined, folder: string, these = "these files") {
  const n = [...(branches?.values() ?? [])].filter((b) => (folder ? !sealed(b) && anyone(b, folder) : openness(b) !== "private")).length;
  return n ? `${some(n, "branch", "branches")} ${n === 1 ? "keeps" : "keep"} ${these} open` : undefined;
}
/** Whoever signs an address gives away what they may open then: turning it private doesn't take that back. */
export const signedStay = (b: Bucket) => `Addresses signed before this keep working until they end${b.signed_until === undefined ? "" : ", or until you end them all in Settings"}.`;
const setFolders = async (name: string, folders: Record<string, FolderAccess | null>) => {
  const now = await asked(storageApi.updateBucket(name, { folders }));
  heard(now);
  tookThem(now, folders);
};
/** Gives back how to undo it. */
export async function setOpen(b: Bucket, folders: readonly string[], open: boolean) {
  const were: Record<string, FolderAccess | null> = {};
  const to: Record<string, FolderAccess | null> = {};
  for (const f of folders) {
    were[f] = rulesOf(b)[f] ?? null;
    const { [f]: _own, ...others } = rulesOf(b);
    // As the folder above it is already: then it needs no rule of its own.
    to[f] = anyone({ ...b, folders: others }, f) === open ? null : open ? "public" : "private";
  }
  await setFolders(b.name, to);
  return () => setFolders(b.name, were);
}

/** The most that's downloaded one by one. A browser asks before it takes many. */
export const downloads = 10;
export async function download(bucket: string, paths: readonly string[], failed: (why: string) => void, version?: string) {
  for (const path of paths) {
    const url = storageApi.downloadUrl(bucket, path, version);
    const a = document.createElement("a");
    a.href = url;
    a.download = path.split("/").pop()!;
    a.onclick = sessionDownload(url, path, failed);
    document.body.append(a);
    a.click();
    a.remove();
    if (paths.length > 1) await new Promise((r) => setTimeout(r, 350));
  }
}

export type Dropped = { path: string; file: File };
/**
 * Which of these files are there already, under `into`. A folder that isn't there says so for all that would
 * go in it, a small one for its files at once, and only in a large one each is asked for. In a private folder
 * whose names somebody may not see, nobody says.
 */
export async function already(b: Bucket, into: string, paths: readonly string[]): Promise<Set<string>> {
  const by = new Map<string, string[]>();
  for (const p of paths) {
    const folder = into + within(p);
    for (const f of trail(folder)) if (f.startsWith(into) && !by.has(f)) by.set(f, []);
    if (!by.has(folder)) by.set(folder, []);
    by.get(folder)!.push(into + p);
  }
  const there = new Set<string>();
  const empty: string[] = [];
  for (const [folder, keys] of [...by].sort(([x], [y]) => x.length - y.length)) {
    if (empty.some((e) => folder.startsWith(e))) continue;
    const said = (code: number) => (e: unknown) => {
      if ((e as { status?: number }).status === code) return null;
      throw e;
    };
    const p = await asked(storageApi.objects(b.name, { prefix: folder, delimiter: "/", limit: 1000 })).catch(said(403));
    if (!p) empty.push(folder);
    else if (!p.next_cursor) {
      if (folder && !p.objects.length && !p.prefixes.length && !p.hidden.objects && !p.hidden.prefixes) empty.push(folder);
      const has = new Set(p.objects.map((o) => o.key));
      keys.forEach((k) => has.has(k) && there.add(k));
    } else {
      const left = [...keys];
      const ask = async () => {
        for (let k = left.pop(); k !== undefined; k = left.pop()) if (await asked(storageApi.object(b.name, k)).catch(said(404))) there.add(k);
      };
      await Promise.all(Array.from({ length: 6 }, ask));
    }
  }
  return there;
}
/** Everything dropped, folders walked through. Its entries have to be taken before anything is waited for. */
export async function walk(list: DataTransferItemList): Promise<Dropped[]> {
  const out: Dropped[] = [];
  const visit = async (entry: FileSystemEntry, base: string): Promise<void> => {
    if (entry.isFile) {
      const file = await new Promise<File>((yes, no) => (entry as FileSystemFileEntry).file(yes, no));
      if (entry.name !== ".DS_Store") out.push({ path: base + entry.name, file });
      return;
    }
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    // A reader hands over a hundred at a time.
    for (;;) {
      const some = await new Promise<FileSystemEntry[]>((yes, no) => reader.readEntries(yes, no));
      if (!some.length) return;
      for (const e of some) await visit(e, base + entry.name + "/");
    }
  };
  const entries = [...list].map((i) => i.webkitGetAsEntry()).filter((e) => e !== null);
  for (const e of entries) await visit(e, "");
  return out;
}
export const plain = (list: FileList): Dropped[] => [...list].filter((f) => f.name !== ".DS_Store").map((file) => ({ path: file.webkitRelativePath || file.name, file }));
