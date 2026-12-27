/**
 * The files a reviewer marked Viewed in a pull request's diff (GitHub's): kept in this browser per
 * pull request, each file by its path and a fingerprint of its diff, so a file a new revision
 * touches again reads "changed since you viewed" instead of staying ticked.
 */

/** path → the fingerprint of the diff it was viewed at. */
export type ViewedMap = Record<string, string>;
export type Viewed = "viewed" | "changed" | null;

const KEY = (scope: string) => `roll.viewed.${scope}`;

/** A file's diff, fingerprinted (FNV-1a over its patch; its counts when there's no patch). One whose
 *  patch comes after the page brings its own (`lib/diff-later.ts`). */
export function diffPrint(f: { path: string; patch?: string | null; additions: number; deletions: number; later?: { print: string } }): string {
  if (f.later) return f.later.print;
  const text = f.patch ?? `${f.path}\n+${f.additions}\n-${f.deletions}`;
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(36);
}

export function viewedState(map: ViewedMap, f: Parameters<typeof diffPrint>[0]): Viewed {
  const at = map[f.path];
  return at === undefined ? null : at === diffPrint(f) ? "viewed" : "changed";
}

/** Marks `f` viewed at its current diff, or not viewed. */
export function markViewed(map: ViewedMap, f: Parameters<typeof diffPrint>[0], on: boolean): ViewedMap {
  const next = { ...map };
  if (on) next[f.path] = diffPrint(f);
  else delete next[f.path];
  return next;
}

export function readViewed(scope: string): ViewedMap {
  try {
    const raw = localStorage.getItem(KEY(scope));
    return raw ? (JSON.parse(raw) as ViewedMap) : {};
  } catch {
    return {};
  }
}

export function writeViewed(scope: string, map: ViewedMap) {
  try {
    if (Object.keys(map).length) localStorage.setItem(KEY(scope), JSON.stringify(map));
    else localStorage.removeItem(KEY(scope));
  } catch {
    // Private mode or a full quota: the marks last as long as the page.
  }
}

const SYNCED = (scope: string) => `roll.viewed.synced.${scope}`;

/**
 * This browser's marks met with roll's: roll's win. Only the first time a browser meets roll for a
 * pull request do its own marks go up (made before they were kept); after that a mark missing from
 * roll was taken off somewhere else, and stays off.
 */
export function mergeViewed(scope: string, here: ViewedMap, there: ViewedMap): { merged: ViewedMap; up: ViewedMap } {
  let first = true;
  try {
    first = !localStorage.getItem(SYNCED(scope));
    localStorage.setItem(SYNCED(scope), "1");
  } catch {
    // Without storage every visit is a first one: nothing here outlives the page anyway.
  }
  if (!first) return { merged: { ...there }, up: {} };
  const up = Object.fromEntries(Object.entries(here).filter(([path]) => !(path in there)));
  return { merged: { ...here, ...there }, up };
}

const PENDING = (scope: string) => `roll.viewed.pending.${scope}`;

/** Marks this browser made that roll hasn't taken yet (path → its fingerprint, or null: taken
 *  off): they win over roll's when the page meets it again, and go to it again. */
export type ViewedPending = Record<string, string | null>;

export function readPending(scope: string): ViewedPending {
  try {
    const raw = localStorage.getItem(PENDING(scope));
    return raw ? (JSON.parse(raw) as ViewedPending) : {};
  } catch {
    return {};
  }
}

function writePending(scope: string, pending: ViewedPending) {
  try {
    if (Object.keys(pending).length) localStorage.setItem(PENDING(scope), JSON.stringify(pending));
    else localStorage.removeItem(PENDING(scope));
  } catch {
    // Without storage a mark that didn't reach roll lasts as long as the page.
  }
}

/** `map` with what roll hasn't taken yet laid over it. */
export function overPending(map: ViewedMap, pending: ViewedPending): ViewedMap {
  const out = { ...map };
  for (const [path, print] of Object.entries(pending)) {
    if (print === null) delete out[path];
    else out[path] = print;
  }
  return out;
}

/**
 * Send one mark to roll, kept as pending until roll took it (a failed send stays and goes again
 * next time the page meets roll; a newer mark of the same file replaces it).
 */
export function sendMark(scope: string, mark: (path: string, print: string | null) => Promise<unknown>, path: string, print: string | null) {
  writePending(scope, { ...readPending(scope), [path]: print });
  mark(path, print).then(
    () => {
      const now = readPending(scope);
      if (path in now && now[path] === print) {
        delete now[path];
        writePending(scope, now);
      }
    },
    () => {},
  );
}
