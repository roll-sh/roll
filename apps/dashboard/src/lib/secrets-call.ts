/**
 * roll secrets' call layer: `req` (shared in-flight GETs, early answers keyed by who's asking) and
 * `send`, with `SecretsError` keeping the API's `code`. `secrets-api.ts` (the whole client, with
 * the secrets pages) and `secrets-home.ts` (Home's few calls) are both built on it, so Home reaches
 * the secrets API without loading the client.
 */

import { withSession } from "./code-token";
import { noteRefusal } from "./elevation-offer";
import { fetchRoll } from "./html-asks";
import { forRead } from "./in-time";
import { viaEarly } from "./prefetch";
import { reaching } from "./reach";
import { noteRevealAsk } from "./reveal-ask";
import { withReauth } from "./reauth";
import { apiHeaders, onApiStatus, apiUrl, ROLL_API } from "./roll-api";
import { sawSeq, withMinSeq } from "./secrets-seq";

/** An answer that isn't 2xx: the API's `error`, its `code` (`approval_required`, `stale`, `conflict`…) and the status. */
export class SecretsError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly code: string | null,
  ) {
    super(message);
    this.name = "SecretsError";
  }
}

/** A write to a protected environment: it needs a change request with the same operations. */
export const needsApproval = (e: unknown): e is SecretsError => e instanceof SecretsError && e.code === "approval_required";

/**
 * Like `call` in roll-api.ts, but keeps the error's `code`, which the approval flow needs. Through
 * `viaEarly` (lib/prefetch.ts), keyed by who's asking too: another token never takes an answer
 * started for someone else. Identical GETs in flight share one request (two panels reading the
 * same list, React's double effects in development); a write lets the next GET start afresh. A
 * protected environment's step-up (`step_up_required`) asks the person to confirm it's them, then
 * the call runs once more (`withReauth`).
 */
export function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  const key = earlyKey(path);
  const once = () => withReauth(() => send<T>(method, path, body));
  if (method !== "GET") {
    inflight.clear();
    return viaEarly(method, key, once);
  }
  const on = inflight.get(key);
  if (on) return on as Promise<T>;
  const answer = viaEarly(method, key, once);
  inflight.set(key, answer);
  const done = () => inflight.get(key) === answer && inflight.delete(key);
  answer.then(done, done);
  return answer;
}

const inflight = new Map<string, Promise<unknown>>();

export const earlyKey = (path: string) => `${ROLL_API}${path}|${JSON.stringify(apiHeaders())}`;

// `quiet`: started early, so it never asks for sign-in itself.
export const send = <T>(method: string, path: string, body?: unknown, quiet = false): Promise<T> => forRead(method, (signal) => sendOnce<T>(method, path, body, quiet, signal));
async function sendOnce<T>(method: string, path: string, body: unknown, quiet: boolean, signal?: AbortSignal): Promise<T> {
  const res = await reaching(fetchRoll(
    apiUrl(path),
    withSession({
      method,
      headers: withMinSeq(path, apiHeaders(body)),
      body: body === undefined ? undefined : JSON.stringify(body),
      cache: "no-store",
      signal,
    }),
  ));
  sawSeq(path, res.headers);
  if (!quiet) onApiStatus(res.status);
  const text = await res.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    if (res.ok) throw new Error(`${method} ${path}: the response isn't JSON`);
  }
  if (!res.ok) {
    const err = (data ?? {}) as { error?: string; code?: string };
    noteRefusal(res.status, data);
    noteRevealAsk(res.status, path, data);
    // The server's sentence says how to ask in a terminal. The page asks by itself (`AskFirst`).
    throw new SecretsError(err.code === "lasting_approval_required" ? "Somebody else has to say yes first" : err.error ?? (`${res.status} ${res.statusText}`.trim() || "request failed"), res.status, err.code ?? null);
  }
  return data as T;
}

