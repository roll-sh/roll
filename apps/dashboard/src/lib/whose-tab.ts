/**
 * A tab is one person's at a time. What the pages remember of them (what was read, what was typed, what
 * runs) sits in dozens of places in its memory, so it isn't emptied place by place: once they sign out,
 * or somebody else signs in, the page is loaded anew, which empties one written tomorrow as well. The same
 * person signing in again finds everything as it was. `accounts-session.ts` says who it is.
 *
 * What pages keep in the browser's storage goes with its person too: put aside when somebody else signs in
 * here, and back when they return.
 */

const PERSON = "roll.person";
const ASIDE = "roll.aside.";
/** What signs somebody in is dropped, never put aside. */
const DROPPED = ["roll.code.token", "roll.operator", "roll.storage.session"];
/** What a tab takes along when somebody signs in: where they were going, and when it last loaded itself anew. */
const ALONG = ["roll.return-to", "roll.invite-link", "roll:stale-build-reload"];

/** Asked of whatever can't wait for the page to load: what was typed. */
export const LET_GO = "roll:let-go";
/** Asked as soon as they press "Sign out", before roll has answered: a value on the clipboard. */
export const LEAVES = "roll:leaves";

let mine: string | undefined;
let leaving = false;
// Here before anything that asks "Leave this page?": Chrome calls the window's own listeners in the order they came, `capture` or not.
if (typeof window !== "undefined") window.addEventListener("beforeunload", (e) => leaving && e.stopImmediatePropagation(), { capture: true });

/** Whose this tab is: whoever signed in here last. */
export const tabOf = () => mine;
/** The page is on its way out: nothing else sends it anywhere. */
export const isLeaving = () => leaving;

type Kept = "localStorage" | "sessionStorage";
/** Whose the browser's storage is, or this tab's own. */
const whose = (storage: Kept) => {
  try {
    return window[storage].getItem(PERSON);
  } catch {
    return null;
  }
};
const name = (storage: Kept, id: string) => {
  try {
    window[storage].setItem(PERSON, id);
    return true;
  } catch {
    return false;
  }
};

function changeHands(to: string) {
  try {
    for (const key of Object.keys(sessionStorage)) if (!ALONG.includes(key)) sessionStorage.removeItem(key);
  } catch {
    // Blocked: it keeps nothing.
  }
  name("sessionStorage", to);
  const from = whose("localStorage");
  if (!from || from === to || !name("localStorage", to)) return;
  // One at a time, and first away and then back: with no room left, what doesn't fit is all that's lost.
  const move = (key: string, as: string) => {
    const value = localStorage.getItem(key);
    localStorage.removeItem(key);
    try {
      if (value !== null) localStorage.setItem(as, value);
    } catch {}
  };
  const [theirs, back] = [`${ASIDE}${from}.`, `${ASIDE}${to}.`];
  const keys = Object.keys(localStorage).filter((key) => key !== PERSON);
  for (const key of keys) if (DROPPED.includes(key)) localStorage.removeItem(key);
    else if (!key.startsWith(ASIDE)) move(key, theirs + key);
  for (const key of keys) if (key.startsWith(back)) move(key, key.slice(back.length));
}

/** `id` is signed in. True: this tab, or what the browser keeps, was somebody else's, and the page has to be loaded anew (`loadAnew`). */
export function arrives(id: string): boolean {
  const memory = mine !== undefined && mine !== id;
  mine = id;
  // Somebody else's name in a storage, where it can be changed: where it can't, the page would load for ever.
  const others = (["sessionStorage", "localStorage"] as const).filter((s) => {
    const was = whose(s);
    return was ? was !== id && name(s, was) : (name(s, id), false);
  });
  if (!memory && !others.length) return false;
  atTheEnd(id);
  return true;
}
/** The last moment: what's on the page writes until then. */
const atTheEnd = (to: string) => window.addEventListener("pagehide", () => changeHands(to), { once: true });

/** Somebody signs out; false: they couldn't, and stay with what they had. */
export function leave(yes: boolean) {
  leaving = yes;
  if (yes) window.dispatchEvent(new Event(LEAVES));
}

/** Empties what can't wait for the page to load. */
export function letGo() {
  leave(true);
  window.dispatchEvent(new Event(LET_GO));
}

/** Loads `to`, or this page again, with nothing remembered. It doesn't ask first: who that would keep it for has left. */
export function loadAnew(to?: string) {
  letGo();
  if (to) window.location.assign(to);
  // Not `reload`, which may put what was typed back into the page's fields.
  else window.location.replace(window.location.pathname + window.location.search);
}

/** Whether closing the tab would ask first: something typed isn't saved, or something still runs. */
export const unfinished = () => !window.dispatchEvent(new Event("beforeunload", { cancelable: true }));

/** `moved`: somebody else signed in, in another tab. */
export function onOtherTab(moved: () => void) {
  window.addEventListener("storage", (e) => {
    if (e.key !== PERSON || !e.newValue || !mine || e.newValue === mine) return;
    atTheEnd(e.newValue);
    moved();
  });
}
