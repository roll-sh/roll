/**
 * Data a page will ask for, started before it asks (Vercel's and Remix's prefetch on intent): a
 * route's `loader` calls `prefetch(paths)`, which TanStack runs when the pointer rests on a link to
 * it (`defaultPreload: "intent"`) and again when the navigation starts. The page's own first GET of
 * the same path then takes that answer instead of starting over, so by the time it renders the data
 * is usually there and its skeleton never shows.
 *
 * Going back to a page (Linear's instant revisits): when the path was answered within
 * `REVISIT_MS`, the page's first GET takes that last answer at once, and the request just started
 * is held for its next round, so a page that polls shows the fresh data a moment later. Routes of
 * pages that don't poll (secrets) start with `instant` off.
 *
 * Each answer is taken at most once, only within `FRESH_MS` of being started, and any write (a
 * non-GET call) drops every one held and every last answer: a page never shows data from before a
 * change it made. A started answer that fails is dropped, and the page's own call goes to the
 * network as usual (so a 401 asks for sign-in from the page, never from a hover).
 *
 * A page opened by its address has no hover: there the loader runs on the server, and the page's HTML
 * asks for the same paths while its code still comes (lib/html-asks.ts).
 */
import { forgetAsks, want } from "./html-asks";

/** How long a started answer may be taken. Pages that poll replace it on their next round. */
export const FRESH_MS = 10_000;
/** How old a last answer may be to show at once on a revisit. */
export const REVISIT_MS = 60_000;

const held = new Map<string, { at: number; answer: Promise<unknown>; next?: Promise<unknown> }>();
const last = new Map<string, { at: number; value: unknown }>();
/** Only what a route asked to show instantly is remembered: a fixed set of list reads, never a
 *  reveal or anything else a page fetches. */
const revisitable = new Set<string>();

const remember = (key: string, value: unknown) => {
  if (revisitable.has(key)) last.set(key, { at: Date.now(), value });
};

/**
 * Start `key`'s GET with `run` unless one started within `FRESH_MS` is still held. With `instant`
 * and a last answer younger than `REVISIT_MS`, that answer is what the page takes first. On the
 * server it's the page's HTML that starts it.
 */
export function startEarly(key: string, run: () => Promise<unknown>, instant = true, now = Date.now()) {
  // What a client adds to its key after the URL is who asks, whom only the browser knows.
  if (typeof window === "undefined") return want(key.split("|")[0]);
  if (instant) revisitable.add(key);
  const h = held.get(key);
  if (h && now - h.at < FRESH_MS) return;
  const answer = run().then((v) => {
    remember(key, v);
    return v;
  });
  answer.catch(() => {
    const e = held.get(key);
    if (e?.answer === answer) held.delete(key);
    else if (e?.next === answer) delete e.next;
  });
  const seen = instant ? last.get(key) : undefined;
  held.set(key, seen && now - seen.at < REVISIT_MS ? { at: now, answer: Promise.resolve(seen.value), next: answer } : { at: now, answer });
}

/** The answer started for `key`, taken (a revisit's fresh one stays for the next take), or null. */
export function takeEarly(key: string, now = Date.now()): Promise<unknown> | null {
  const h = held.get(key);
  if (!h) return null;
  held.delete(key);
  if (now - h.at >= FRESH_MS) return null;
  if (h.next) held.set(key, { at: now, answer: h.next });
  return h.answer;
}

/**
 * A client's call, through what was started early: a GET (keyed by `key`, the client's base and
 * path) takes a held answer, or falls back to `fresh` when it failed or there's none; any other
 * method drops everything held first. Every answer from the network is remembered for revisits.
 */
export function viaEarly<T>(method: string, key: string, fresh: () => Promise<T>): Promise<T> {
  if (method !== "GET") {
    forgetEarly();
    return fresh();
  }
  const network = () =>
    fresh().then((v) => {
      remember(key, v);
      return v;
    });
  const early = takeEarly(key);
  return early ? (early as Promise<T>).catch(network) : network();
}

/** A write happened: nothing answered before it may be shown after it. */
export function forgetEarly() {
  held.clear();
  last.clear();
  forgetAsks();
}

/**
 * A route loader's prefetch through its product's client, loaded on demand: a client imported by a
 * loader goes into the entry every page downloads, while the page's own chunk needs it anyway. Never
 * waits (the navigation doesn't) and never throws (the page's own call reports a failure). A loader
 * returns it: on the server it's waited for, so what it starts is in the page's HTML.
 */
export function prefetchVia<M>(load: () => Promise<M>, start: (m: M) => unknown): Promise<unknown> | undefined {
  const started = load().then(start).catch(() => {});
  if (typeof window === "undefined") return started;
}
