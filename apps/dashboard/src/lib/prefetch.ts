/**
 * Data a page will ask for, started before it asks (Vercel's and Remix's prefetch on intent): a
 * route's `loader` calls `prefetch(paths)`, which TanStack runs when the pointer rests on a link to
 * it (`defaultPreload: "intent"`) and again when the navigation starts. The page's own first GET of
 * the same path then takes that answer instead of starting over, so by the time it renders the data
 * is usually there and its skeleton never shows.
 *
 * Each answer is taken at most once, only within `FRESH_MS` of being started, and any write (a
 * non-GET call) drops every one held: a page never shows data older than a few seconds, or from
 * before a change it made. A started answer that fails is dropped, and the page's own call goes
 * to the network as usual (so a 401 asks for sign-in from the page, never from a hover).
 */

/** How long a started answer may be taken. Pages that poll replace it on their next round. */
export const FRESH_MS = 10_000;

const held = new Map<string, { at: number; answer: Promise<unknown> }>();

/** Start `path`'s GET with `run` unless one started within `FRESH_MS` is still held. No-op on the server. */
export function startEarly(path: string, run: () => Promise<unknown>, now = Date.now()) {
  if (typeof window === "undefined") return;
  const h = held.get(path);
  if (h && now - h.at < FRESH_MS) return;
  const answer = run();
  answer.catch(() => {
    if (held.get(path)?.answer === answer) held.delete(path);
  });
  held.set(path, { at: now, answer });
}

/** The answer started for `path`, taken (it's gone after this), or null when there's none fresh. */
export function takeEarly(path: string, now = Date.now()): Promise<unknown> | null {
  const h = held.get(path);
  if (!h) return null;
  held.delete(path);
  return now - h.at < FRESH_MS ? h.answer : null;
}

/**
 * A client's call, through what was started early: a GET (keyed by `key`, the client's base and
 * path) takes a held answer, or falls back to `fresh` when it failed or there's none; any other
 * method drops everything held first.
 */
export function viaEarly<T>(method: string, key: string, fresh: () => Promise<T>): Promise<T> {
  if (method !== "GET") {
    forgetEarly();
    return fresh();
  }
  const early = takeEarly(key);
  return early ? (early as Promise<T>).catch(fresh) : fresh();
}

/** A write happened: nothing started before it may be shown after it. */
export function forgetEarly() {
  held.clear();
}
