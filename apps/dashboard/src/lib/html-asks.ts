/**
 * What a page reads first, asked for beside its code and not after it.
 *
 * A page opened by its address comes as HTML, then as its code, and only that asks the API. So on the
 * server a route's `loader` writes down what it would start early (`prefetch`, lib/prefetch.ts), and a
 * script in the page's head asks for that while the code still comes, with the person's session, as the
 * page itself would. `askSoon` does the same for a card whose page's code isn't here yet.
 *
 * Whoever asks for the same at the start, by whichever client (`fetchRoll`), gets that answer. One that
 * nobody wanted is dropped, and so are all of them when something is changed (`forgetEarly`).
 */
/** A request that went out already, when, and what ends it. */
type Asked = { at: number; answer: Promise<Response>; stop: AbortController; taken?: boolean };
declare global {
  interface Window {
    rollAsks?: Record<string, Asked>;
  }
}

/** How long an answer waits for whoever wants it. */
const KEPT_MS = 10_000;
/** A page and the canvas under it both start with a product's list: they ask this close to each other. */
const ALIKE_MS = 3_000;
/** What the HTML asked for is older when the code took its time. Past this the page asks itself. */
const OLD_MS = 30_000;
/** A page needs a handful at first. */
const MOST = 12;

// ── on the server ──

let list: () => string[] | undefined = () => undefined;
/** Where this request's are written down (router.tsx). None where nobody is signed in. */
export const wantedIn = (of: typeof list) => void (list = of);
/** The page being drawn will read this. */
export function want(url: string) {
  const all = list();
  // An id from an address that would lead to another route (`..`) isn't written as the browser writes it.
  if (all && all.length < MOST && !all.includes(url) && URL.canParse(url) && new URL(url).href === url) all.push(url);
}
/** The script for the page's head. Its nonce is the caller's to give. */
export function asksScript(tokenKey: string): string {
  const all = list();
  return all?.length ? `;(${ask})(${JSON.stringify(all).replace(/</g, "\\u003c")},${JSON.stringify(tokenKey)})` : "";
}
/** Written into the page as it stands here, so it uses nothing outside itself. */
function ask(urls: string[], tokenKey: string) {
  try {
    // A token goes in a header, which only the page's code writes.
    if (localStorage.getItem(tokenKey)) return;
  } catch {
    // No storage, so no token.
  }
  const by: Record<string, Asked> = {};
  for (const url of urls) {
    const stop = new AbortController();
    by[url] = { at: Date.now(), answer: fetch(url, { credentials: "include", cache: "no-store", signal: stop.signal }), stop };
    by[url].answer.catch(() => {});
  }
  window.rollAsks = by;
}

// ── in the browser ──

const asks = new Map<string, Asked>();
/** When the answer that was taken last had been asked for. */
let began = 0;
/** By who asks, too: somebody else's token never gets an answer that isn't for it. */
const keyOf = (url: string, headers: RequestInit["headers"]) => (headers && Object.keys(headers).length ? `${url} ${JSON.stringify(headers)}` : url);
function keep(key: string, asked: Asked) {
  asks.set(key, asked);
  setTimeout(() => asks.get(key) === asked && drop(key), KEPT_MS);
}
function drop(key: string) {
  const asked = asks.get(key);
  if (!asked?.taken) asked?.stop.abort();
  asks.delete(key);
}
if (typeof window !== "undefined" && window.rollAsks) {
  for (const [url, asked] of Object.entries(window.rollAsks)) {
    keep(url, asked);
    if (Date.now() - asked.at > OLD_MS) drop(url);
  }
}

/** Asks now for what's read in a moment, as its client would (`init`). */
export function askSoon(url: string, init: RequestInit) {
  const key = keyOf(url, init.headers);
  if (asks.has(key)) return;
  const stop = new AbortController();
  const answer = fetch(url, { ...init, signal: stop.signal });
  answer.catch(() => {});
  keep(key, { at: Date.now(), answer, stop });
}
/** `fetch` for roll's API: a read that was asked for already gets that answer. */
export function fetchRoll(url: string, init: RequestInit): Promise<Response> {
  const key = keyOf(url, init.headers);
  const asked = (init.method ?? "GET") === "GET" && asks.get(key);
  if (!asked) return fetch(url, init);
  // What goes on from the live feed's place has to be read after that (loadWorkspace): one gets it, and the next asks.
  if (url.includes("/v1/workspace/")) asks.delete(key);
  else if (!asked.taken) setTimeout(() => asks.get(key) === asked && asks.delete(key), ALIKE_MS);
  asked.taken = true;
  began = asked.at;
  // Each may give it up for itself.
  const { signal } = init;
  const gaveUp = new Promise<never>((_, no) => (signal?.aborted ? no(signal.reason) : signal?.addEventListener("abort", () => no(signal.reason))));
  // A no is asked for again: it may be from before somebody signed in.
  const again = () => fetch(url, init);
  return Promise.race([asked.answer, gaveUp]).then((res) => (res.ok ? res.clone() : again()), again);
}
/** Something was changed, or somebody else looks now. `url`: only what was asked there. */
export function forgetAsks(url?: string) {
  for (const key of [...asks.keys()]) if (!url || key.split(" ")[0] === url) drop(key);
}
/** Whether a page began with answers from well before now. A live feed that opens only tells what comes after, so its page asks once more. */
export function beganEarlier() {
  const ago = Date.now() - began;
  return ago > 1_000 && ago < OLD_MS + KEPT_MS;
}
