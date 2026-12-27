/**
 * The token the dashboard sends (`Authorization: Bearer`), kept in this browser's localStorage:
 * rolld's operator token (`ROLL_ADMIN_TOKEN`), which every product's API takes, or a roll code
 * token (`rlc_…` or `ROLL_CODE_TOKEN`), which only roll code takes. Sign-in checks it against
 * `GET /v1/code` and remembers which it is. Components follow changes with `subscribeToken`, and
 * anything that gets a 401 calls `requestSignIn` to open the prompt.
 */
import { useSyncExternalStore } from "react";
import { forgetEarly } from "./prefetch";
import { writeHint } from "./signed-in-hint";
import { stashReturn } from "./return-to";
import { isLeaving } from "./whose-tab";

export const TOKEN_KEY = "roll.code.token";
/** "1" while the saved token is the operator's. */
const OPERATOR = "roll.operator";
const CHANGED = "roll:code-token";
const SIGN_IN = "roll:code-sign-in";

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

export function getToken(): string | undefined {
  return storage()?.getItem(TOKEN_KEY)?.trim() || undefined;
}

export function setToken(token: string | null, operator = false) {
  const s = storage();
  if (!s) return;
  const t = token?.trim();
  if (t) s.setItem(TOKEN_KEY, t);
  else s.removeItem(TOKEN_KEY);
  // A saved token is signed in (lib/signed-in-hint.ts); dropping one leaves it to the session's answer.
  if (t) writeHint(true);
  markOperator(Boolean(t) && operator);
  // Who's asking changed: nothing read for the last caller may be shown to this one (lib/prefetch.ts).
  forgetEarly();
  window.dispatchEvent(new Event(CHANGED));
}

/** The signed-in caller changed without the token changing (a session cookie came or went). */
export function notifyTokenChanged() {
  // Who's asking changed: nothing read for the last caller may be shown to this one (lib/prefetch.ts).
  forgetEarly();
  if (typeof window !== "undefined") window.dispatchEvent(new Event(CHANGED));
}

/** Record whether the saved token is the operator's (what `GET /v1/code` said of it). */
export function markOperator(operator: boolean) {
  const s = storage();
  if (!s) return;
  if (operator) s.setItem(OPERATOR, "1");
  else s.removeItem(OPERATOR);
}

/**
 * `Authorization` for the products' APIs (Postgres, Redis, streams, tasks, queues, storage,
 * nosql): the operator token when one is saved, else nothing (a daemon on loopback is open).
 */
export function operatorHeaders(): Record<string, string> {
  const t = getToken();
  return t && storage()?.getItem(OPERATOR) === "1" ? { authorization: `Bearer ${t}` } : {};
}

/** Whether this browser keeps the operator's token (a page for roll's admins opens to it). */
export function useOperatorToken(): boolean {
  return useSyncExternalStore(
    subscribeToken,
    () => Boolean(operatorHeaders().authorization),
    () => false,
  );
}

/** Calls `fn` when the token changes, here or in another tab. Returns the unsubscribe function. */
export function subscribeToken(fn: () => void) {
  if (typeof window === "undefined") return () => {};
  const onStorage = (e: StorageEvent) => {
    if (e.key === null || e.key === TOKEN_KEY) fn();
  };
  window.addEventListener(CHANGED, fn);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(CHANGED, fn);
    window.removeEventListener("storage", onStorage);
  };
}

// The session's CSRF token (docs/accounts.md, "CSRF"): set from `GET /v1/accounts/session`.
let csrf: string | null = null;
export function setCsrf(token: string | null) {
  csrf = token;
}

// The first write waits for the session: a page that writes as it opens (a team preview's visit,
// sent here by a redirect) went before `GET /v1/accounts/session` answered, without its CSRF
// token, and was refused. Once the session has answered, nothing waits again.
let loadSession: (() => Promise<unknown>) | null = null;
let sessionRead: Promise<unknown> | null = null;
export function setSessionLoader(load: () => Promise<unknown>) {
  loadSession = load;
}
export async function readyToWrite(method: string) {
  if (csrf || !loadSession || ["GET", "HEAD", "OPTIONS"].includes(method.toUpperCase())) return;
  await (sessionRead ??= loadSession().catch(() => {}));
}

/**
 * A request to rolld from the browser: with the session cookie (`credentials: "include"`), and
 * on a write the session's `X-Roll-CSRF`. Every fetch to the API goes through this.
 */
export function withSession(init: RequestInit = {}): RequestInit {
  const write = !["GET", "HEAD", "OPTIONS"].includes((init.method ?? "GET").toUpperCase());
  const headers = write && csrf ? { ...(init.headers as Record<string, string> | undefined), "x-roll-csrf": csrf } : init.headers;
  return { ...init, headers, credentials: "include" };
}

/** Forget a saved operator token (a roll code token stays): a person signing in is who this
 *  browser acts as from then on, never the operator's token they pasted before. */
export function forgetOperatorToken() {
  if (storage()?.getItem(OPERATOR) === "1") setToken(null);
}

/** Whether a person is signed in, asked of the API again (`accounts-session` sets it). */
let signedIn: (() => Promise<boolean>) | null = null;
export function setSignedInCheck(check: () => Promise<boolean>) {
  signedIn = check;
}

/**
 * Ask the sign-in prompt to open (after a 401). A 401 means nobody is signed in only when the
 * session says so: asked again, a person still signed in stays where they are (the route refused
 * them, which its caller shows), never sent to `/signin`, which would send them straight back.
 */
export function requestSignIn() {
  if (typeof window === "undefined") return;
  if (!signedIn) return openSignIn();
  void signedIn().then(
    (yes) => yes || openSignIn(),
    () => openSignIn(),
  );
}

function openSignIn() {
  // Signed out just now, and on the way to where that leads.
  if (isLeaving()) return;
  // In the dashboard, the sign-in page (it takes the operator token only while no sign-in is set up); elsewhere, the token prompt.
  const { pathname, search } = window.location;
  if (pathname === "/dashboard" || pathname.startsWith("/dashboard/")) {
    window.location.assign(`/signin?return_to=${encodeURIComponent(pathname + search)}`);
    return;
  }
  // An OAuth client's consent or a device's page: roll's own sign-in (email, GitHub, Google, a
  // passkey), then back here; never the operator's token prompt a person can't answer.
  if (pathname.startsWith("/oauth/")) {
    const back = pathname + search;
    stashReturn(back);
    window.location.assign(`/signin?return_to=${encodeURIComponent(back.length <= 500 ? back : "/dashboard")}`);
    return;
  }
  window.dispatchEvent(new Event(SIGN_IN));
}

export function onSignInRequest(fn: () => void) {
  if (typeof window === "undefined") return () => {};
  window.addEventListener(SIGN_IN, fn);
  return () => window.removeEventListener(SIGN_IN, fn);
}
