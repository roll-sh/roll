/**
 * The part of the accounts client every page carries: who's signed in (`useSession`, the store
 * behind it) and signing out, for the app shell, the sidebar's account and anything that asks.
 * A bundle keeps a module whole, so this is its own file: `accounts-api.ts`, the rest of the
 * client, loads with the account and admin pages. It re-exports all of this, and `accountsApi`
 * holds these calls too.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { SessionState, SignInAnswer } from "./accounts-api";
import { forgetOperatorToken, getToken, notifyTokenChanged, operatorHeaders, setCsrf, setSignedInCheck, withSession, setSessionLoader } from "./code-token";
import { writeHint } from "./signed-in-hint";
import { withReauth } from "./reauth";
import { apiUrl } from "./roll-api";
import { forgetSeqs } from "./secrets-seq";

/** An error from the accounts API, with its `code` (`bad_code`, `invite_invalid`, `csrf`…). */
export class AccountsError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly code?: string,
  ) {
    super(message);
  }
}

/** A call, asking the person to confirm it's them when sudo mode wants it (`lib/reauth.ts`). */
export function accountsCall<T>(method: string, path: string, body?: unknown): Promise<T> {
  return withReauth(() => callOnce<T>(method, path, body), `${method} /v1/accounts${path}`);
}

// With the operator's token kept (no person signed in), it's the caller here as on every product:
// it invites the first person (`/dashboard/people`).
async function callOnce<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers = { ...operatorHeaders(), ...(body === undefined ? {} : { "content-type": "application/json" }) };
  const res = await fetch(
    apiUrl(`/v1/accounts${path}`),
    withSession({
      method,
      headers: Object.keys(headers).length ? headers : undefined,
      body: body === undefined ? undefined : JSON.stringify(body),
      cache: "no-store",
    }),
  );
  const text = await res.text();
  let data: { error?: string; code?: string } | null = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    // Not the API's JSON (a proxy's page): the status says enough.
  }
  if (!res.ok) throw new AccountsError(data?.error ?? `${res.status} ${res.statusText}`.trim(), res.status, data?.code);
  return data as T;
}

export const sessionApi = {
  session: () => accountsCall<SessionState>("GET", "/session"),
  signout: () => accountsCall<null>("POST", "/signout"),
};

// ── the session, for every component ──

type Loaded = SessionState | { status: "loading" } | { status: "offline"; error: string };

let state: Loaded = { status: "loading" };

/** Who `s` is signed in as, else its status. */
const whoOf = (s: Loaded) => (s.status === "signed_in" ? s.user.id : s.status);
let loading: Promise<void> | null = null;
const listeners = new Set<() => void>();

function set(next: Loaded) {
  state = next;
  setCsrf("csrf" in next ? next.csrf : null);
  // The server's hint (lib/signed-in-hint.ts): only once the API has answered either way.
  if (next.status !== "loading" && next.status !== "offline") writeHint(next.status === "signed_in" || Boolean(getToken()));
  for (const l of listeners) l();
}

/** Ask the API who's signed in (again after a sign-in or out), and tell everything that cares. */
export function refreshSession(): Promise<void> {
  loading ??= sessionApi
    .session()
    .then(
      (s) => {
        const was = whoOf(state);
        set(s);
        // The agents, the owner and roll code resolve the caller again when it changed, and the
        // read-your-writes seqs the last account kept go with it (lib/secrets-seq.ts).
        if (was !== "loading" && whoOf(s) !== was) {
          forgetSeqs();
          notifyTokenChanged();
        }
      },
      // A rolld without accounts (older) or out of reach: as signed out, with why.
      (e) => set(e instanceof AccountsError && e.status === 404 ? { status: "anonymous" } : { status: "offline", error: e instanceof Error ? e.message : String(e) }),
    )
    .finally(() => (loading = null));
  return loading;
}

/** The signed-in person's handle (their own roll code owner), once the session has answered; null when nobody is. */
export async function signedInHandle(): Promise<string | null> {
  if (state.status === "loading") await refreshSession();
  return state.status === "signed_in" ? (state.user.handle ?? null) : null;
}

// A write waits for the session's first answer (its CSRF token), asking it if nothing has yet.
setSessionLoader(() => (state.status === "loading" ? refreshSession() : Promise.resolve()));

// A 401 sends to sign-in only when nobody is signed in now (`requestSignIn`).
setSignedInCheck(() => refreshSession().then(() => state.status === "signed_in"));

/** Take an answer from a sign-in route as the session now. A person's own sign-in replaces an
 *  operator token this browser kept: from now on it acts as them. */
export function acceptSignIn(answer: SignInAnswer) {
  forgetOperatorToken();
  if (whoOf(state) !== whoOf(answer)) forgetSeqs();
  set(answer);
  notifyTokenChanged();
}

/** Sign out: the session ends, and so does what this tab kept for it (lib/secrets-seq.ts). */
export async function signOut() {
  await sessionApi.signout().catch(() => {});
  forgetSeqs();
  set({ status: "anonymous" });
  notifyTokenChanged();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};
const server: Loaded = { status: "loading" };

/** Who's signed in (loading it the first time anything asks). */
export function useSession(): Loaded {
  const s = useSyncExternalStore(subscribe, () => state, () => server);
  useEffect(() => {
    if (state.status === "loading" && !loading) void refreshSession();
  }, []);
  return s;
}
/** Somebody signed in who doesn't run this roll: some routes answer them otherwise than its own admins. */
export const usePerson = () => {
  const s = useSession();
  return s.status === "signed_in" && !s.user.admin;
};
