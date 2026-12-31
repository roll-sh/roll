/**
 * roll code's call layer: one base URL, its token, and what a request does on the way (`before`)
 * and on a 401 (`onUnauthorized`). `createCodeApi` (code-api.ts) and the shell's few calls
 * (code-shell.ts) are both built on it, so every page reaches code's API without loading the
 * whole client.
 */

import { apiPath } from "./api-path";
import { withSession, readyToWrite } from "./code-token";
import { fetchRoll } from "./html-asks";
import { forRead } from "./in-time";
import { startEarly, viaEarly } from "./prefetch";
import { reaching } from "./reach";
import { Unreachable } from "./roll-api";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly body: unknown,
  ) {
    super(message);
  }

  /** The refusal's code, when the server gave one (`reauth_required`). */
  get code(): string | undefined {
    const code = (this.body as { code?: unknown } | null | undefined)?.code;
    return typeof code === "string" ? code : undefined;
  }
}

/** What a page says while a repository's search index is being built (the API's 503 with `indexing`). */
export const INDEXING = "Search isn't ready for this repository yet. It's being prepared, try again in a few minutes.";
export const isIndexing = (e: unknown) => e instanceof ApiError && e.status === 503 && (e.body as { indexing?: unknown } | null)?.indexing === true;

/**
 * Requests against `base`. Requests aren't cached; pass `token` (or a function that reads it) for
 * private repos and writes. `before` runs ahead of every request. `onUnauthorized` hears every 401.
 */
export function codeCall(base: string, token?: string | (() => string | undefined), before?: () => Promise<unknown>, onUnauthorized?: () => void) {
  const auth = (): Record<string, string> => {
    const t = typeof token === "function" ? token() : token;
    return t ? { authorization: `Bearer ${t}` } : {};
  };
  /** `key`: the request's `Idempotency-Key`. */
  const request = async (method: string, path: string, body?: unknown, signal?: AbortSignal, key?: string): Promise<Response> => {
    await before?.();
    await readyToWrite(method);
    const headers: Record<string, string> = auth();
    if (body !== undefined) headers["content-type"] = "application/json";
    if (key) headers["idempotency-key"] = key;
    return reaching(fetchRoll(
      `${base}${apiPath(path)}`,
      withSession({
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        cache: "no-store",
        signal,
      }),
    )).catch((e) => {
      throw e instanceof TypeError ? new Unreachable() : e;
    });
  };

  // `quiet`: a GET started ahead of the page (`prefetch`), which must never ask for sign-in itself.
  const send = <T>(method: string, path: string, body?: unknown, quiet = false, key?: string): Promise<T> => forRead(method, (signal) => sendOnce<T>(method, path, body, quiet, signal, key));
  const sendOnce = async <T>(method: string, path: string, body: unknown, quiet: boolean, signal?: AbortSignal, key?: string): Promise<T> => {
    const res = await request(method, path, body, signal, key);
    const text = await res.text();
    let data: unknown = null;
    try {
      data = text ? JSON.parse(text) : null;
    } catch {
      data = text;
    }
    if (!res.ok) {
      if (res.status === 401 && !quiet) onUnauthorized?.();
      const message = (data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`;
      throw new ApiError(message, res.status, data);
    }
    return data as T;
  };

  /** A GET a route started early (`prefetch`, lib/prefetch.ts) is taken instead of asked again; any write drops those. */
  const call = <T>(method: string, path: string, body?: unknown, key?: string): Promise<T> => viaEarly(method, `${base}${path}`, () => send<T>(method, path, body, false, key));

  /** Start the GETs a page will make (a route's `loader`: on hover, and as its navigation starts). */
  const prefetch = (...paths: string[]) => {
    for (const path of paths) startEarly(`${base}${path}`, () => send("GET", path, undefined, true));
  };

  return { auth, request, send, call, prefetch };
}
