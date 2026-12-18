import { SecretsError } from "./errors.js";
import { openSealed, publicKey } from "./seal.js";
import { redacted } from "./redact.js";
import { renewIn, rereads, retryable, retryIn } from "./leases.js";
import type { Deleted, ExportFormat, Lease, Problem, SealedValues, Secret, SecretInfo, Totp, TransitPublicKey, Values, ValuesDelta, Written } from "./types.js";

export type ClientOptions = {
  /** rolld's API, e.g. `https://api.roll.example` (no trailing `/v1`). */
  api: string;
  /** A roll token (`rlt_…`) with a rule on the project, or the operator token. */
  token: string;
  /** The project's id (`prj_…`). A scoped token knows its own project, so it may be left out. */
  project?: string;
  /**
   * For tests and other runtimes; the global `fetch` by default. Every call to roll goes through it
   * with `redirect: "manual"`, whatever it would do: roll never redirects, and a 3xx is a
   * `SecretsError` (code `redirect`).
   */
  fetch?: typeof fetch;
  /**
   * Keep `values()` answers this long (ms) and answer from memory meanwhile; after that, ask
   * again with the digest it was read against, and an unchanged folder costs a 304 that reads,
   * issues and audits nothing. A folder holding dynamic credentials is never kept (they end with
   * their lease). Off by default.
   */
  cacheTtlMs?: number;
  /** How many folders `cacheTtlMs` keeps; past it, the one read longest ago goes. No cap by default. */
  cacheSize?: number;
  /** For tests: the clock (ms) the cache's TTL is measured with; `Date.now` by default. */
  now?: () => number;
  /**
   * How many times a read (a GET) is tried again when roll didn't answer or answered 5xx, after
   * 250 ms and then 500 ms (with jitter), as every roll client does: 2 by default, 0 for none. Never
   * a write, and never a 4xx.
   */
  retries?: number;
  /**
   * Talk to a plain `http://` API on another machine, the token in the clear (a network you trust,
   * local development; when unset, `ROLL_INSECURE_HTTP=1` in the environment). Without it, only `https://` or
   * loopback: anything else throws `SecretsError` (400, `config`), as every roll client does.
   */
  insecureHttp?: boolean;
  /**
   * How long one request may take (ms) before it's a `SecretsError` with the code `timeout`, as
   * every roll client's: 30 s by default, plus the wait of a long-polled digest; 0 for none. Each
   * try of a read has its own.
   */
  timeoutMs?: number;
};

export type WatchOptions = {
  path?: string;
  /** How often the digest is checked (default 5 s). */
  intervalMs?: number;
  /** With a consumer (`app:web`), values come from `resolve` and dynamic leases are the consumer's. */
  consumer?: string;
  /** The values at the start, and again each time they change. */
  onChange: (values: Values) => void | Promise<void>;
  /**
   * A check, a fetch or a lease renewal that failed; the watch goes on. A change that doesn't
   * resolve keeps the previous values and is read again after a backoff, as a read that failed is,
   * until it resolves (the digest may not move when a link recovers).
   */
  onError?: (error: unknown) => void;
  /**
   * How often a lease whose end the answer doesn't say (a server before `lease_ends`) is renewed
   * (default 10 minutes), until a renewal says when it ends. A lease whose end is known is renewed
   * at two thirds of the life it has left, as `roll run --watch` renews.
   */
  renewMs?: number;
  /**
   * Revoke the watch's dynamic credentials' leases when it no longer hands them out: the ones a
   * change replaced once `onChange` has taken the new values, and the current ones when it stops
   * (the promise `stop` returns waits for those). Off by default: a lease then ends with its TTL.
   */
  revokeOnStop?: boolean;
};

const enc = encodeURIComponent;
const bytes = (d: Uint8Array | string) => (typeof d === "string" ? new TextEncoder().encode(d) : d);
const toB64 = (d: Uint8Array) => {
  let bin = "";
  for (const b of d) bin += String.fromCharCode(b);
  return btoa(bin);
};
const fromB64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const qs = (q: Record<string, string | undefined>) => {
  const parts = Object.entries(q)
    .filter(([, v]) => v !== undefined && v !== "")
    .map(([k, v]) => `${enc(k)}=${enc(v as string)}`);
  return parts.length ? `?${parts.join("&")}` : "";
};

/** Whether `api` is plain `http://` to anything but this machine: a token sent there crosses the network in the clear. */
export function plainHttpElsewhere(api: string): boolean {
  let u: URL;
  try {
    u = new URL(api);
  } catch {
    return false;
  }
  if (u.protocol !== "http:") return false;
  const host = u.hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return !(host === "localhost" || host === "::1" || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host));
}

/** `api` as a client may use it: refused when it's plain http:// elsewhere and `insecure` isn't set. */
function checkedApi(api: string, insecure?: boolean): string {
  insecure ??= ["1", "true", "yes"].includes(processEnv("ROLL_INSECURE_HTTP").toLowerCase());
  if (!insecure && plainHttpElsewhere(api)) {
    throw new SecretsError(`${api} is plain http:// to another machine: the token would cross the network in the clear. Use https://, or set insecureHttp (ROLL_INSECURE_HTTP=1) on a network you trust`, 400, "config");
  }
  return api;
}

/** A request that got no answer as a `SecretsError` (status 0, `timeout` or `io`); an abort the caller asked for stays as it is. */
function unanswered(e: unknown, signal?: AbortSignal | null): unknown {
  if (e instanceof SecretsError || signal?.aborted || (e instanceof Error && e.name === "AbortError")) return e;
  const timeout = e instanceof Error && e.name === "TimeoutError";
  return new SecretsError(timeout ? "roll secrets didn't answer in time" : `roll secrets didn't answer: ${e instanceof Error ? e.message : "unknown error"}`, 0, timeout ? "timeout" : "io", null, e);
}

const RETRY_MS = 250;

/** How long one request may take by default (`ClientOptions.timeoutMs`). */
const TIMEOUT_MS = 30_000;

/** A fetch whose request may take `waitMs` more than the timeout (a long poll's wait). */
type Fetcher = (url: string, init: RequestInit, waitMs?: number) => Promise<Response>;

/**
 * `f` with each request ended after `timeoutMs` (plus its `waitMs`): a `TimeoutError` that
 * `unanswered` makes the code `timeout`. The caller's own `signal` still aborts it.
 */
function timed(f: typeof fetch, timeoutMs: number): Fetcher {
  return (url, init, waitMs = 0) => {
    if (!(timeoutMs > 0)) return f(url, init);
    const timeout = AbortSignal.timeout(timeoutMs + waitMs);
    return f(url, { ...init, signal: init.signal ? either(init.signal, timeout) : timeout });
  };
}

/** A signal that aborts when either does (`AbortSignal.any`, which Node has only from 20.3). */
function either(a: AbortSignal, b: AbortSignal): AbortSignal {
  if (typeof AbortSignal.any === "function") return AbortSignal.any([a, b]);
  const c = new AbortController();
  for (const s of [a, b]) {
    if (s.aborted) {
      c.abort(s.reason);
      break;
    }
    s.addEventListener("abort", () => c.abort(s.reason), { once: true });
  }
  return c.signal;
}

const REDIRECTS = new Set([301, 302, 303, 307, 308]);

/**
 * `f` never following a redirect, as the Go client's `noRedirects`: a followed 307 or 308 sends the
 * body again wherever it points (a login's OIDC token, any host). A 3xx (a browser's opaque
 * redirect too) is a `SecretsError` naming the status, nothing of its body.
 */
function noRedirects(f: typeof fetch): typeof fetch {
  return (async (url: string | URL | Request, init?: RequestInit) => {
    const res = await f(url, { ...init, redirect: "manual" });
    if (res.type !== "opaqueredirect" && !REDIRECTS.has(res.status)) return res;
    await res.body?.cancel().catch(() => {});
    const status = res.type === "opaqueredirect" ? "a redirect" : `${res.status} ${res.statusText}`.trim();
    throw new SecretsError(`roll secrets answered ${status}: a redirect is never followed (the token would go with it), so set the API's URL to where it points`, res.status, "redirect");
  }) as typeof fetch;
}

/** `doFetch` with a read tried again `retries` times when roll didn't answer or answered 5xx (`ClientOptions.retries`). */
async function fetchRetrying(doFetch: Fetcher, retries: number, url: string, init: RequestInit, waitMs = 0): Promise<Response> {
  const read = (init.method ?? "GET") === "GET";
  for (let n = 0; ; n++) {
    let res: Response;
    try {
      res = await doFetch(url, init, waitMs);
    } catch (e) {
      const err = unanswered(e, init.signal);
      if (!read || n >= retries || !(err instanceof SecretsError) || err.status !== 0 || err.code === "redirect") throw err;
      await new Promise((r) => setTimeout(r, RETRY_MS * 2 ** n * (0.5 + Math.random())));
      continue;
    }
    if (read && res.status >= 500 && n < retries) {
      await res.body?.cancel().catch(() => {});
      await new Promise((r) => setTimeout(r, RETRY_MS * 2 ** n * (0.5 + Math.random())));
      continue;
    }
    return res;
  }
}

/** A response's text; a body that stops coming (the timeout, the network) is `unanswered`. */
const textOf = (res: Response, signal?: AbortSignal | null) => res.text().catch((e: unknown) => Promise.reject(unanswered(e, signal)));

/**
 * A success's body, parsed. One that doesn't parse (a proxy's page, a body cut short) is a
 * `SecretsError` that holds none of it: `JSON.parse`'s `SyntaxError` can quote the text, so it's
 * neither the message nor the `cause`.
 */
function parseAnswer(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    throw new SecretsError("the answer isn't JSON", 0, "invalid");
  }
}

/** An answer that isn't 2xx as a `SecretsError`: roll's message and code, or the status. */
function failure(res: Response, text: string): SecretsError {
  let err: { error?: string; code?: string } = {};
  try {
    err = JSON.parse(text);
  } catch {
    // not JSON: the status says it
  }
  const after = res.status === 429 ? res.headers.get("retry-after")?.trim() : undefined;
  const retryAfter = after && /^\d+$/.test(after) ? Number(after) : null;
  return new SecretsError(err.error ?? `${res.status} ${res.statusText}`.trim(), res.status, err.code ?? null, retryAfter);
}

/**
 * How long a watch waits after a round that failed (`failures` in a row), as the Go, Python, Java,
 * .NET and Ruby clients do: 1 s doubling with each failure, with jitter, never past the interval;
 * at least a 429's `Retry-After` (at most an hour); and a refused token (401, 403) the whole
 * interval, since asking again soon won't change it. A watch never stops by itself: `onError` sees
 * each failure, and a token given `reveal` back recovers without a restart.
 */
function watchBackoff(error: unknown, failures: number, every: number): number {
  const d = Math.min(every, 1000 * 2 ** Math.min(failures - 1, 20));
  const backoff = d / 2 + (Math.random() * d) / 2;
  if (!(error instanceof SecretsError)) return backoff;
  if (error.status === 401 || error.status === 403) return every;
  if (error.status === 429 && error.retryAfter !== null) return Math.max(Math.min(error.retryAfter, 3600) * 1000, backoff);
  return backoff;
}

/**
 * The associated data rolld seals a resolve's values with when asked for `seal_version` 2
 * (crates/roll-secrets/src/api.rs, `resolve`): the folder in its one spelling, so a box for another
 * folder of the environment doesn't open as this one.
 */
const sealContext = (project: string, environment: string, path: string | undefined, consumer: string) => {
  const folder = path || "/";
  return `roll-secrets:v2:${project}:${environment}:${folder.length > 1 && folder.endsWith("/") ? folder.slice(0, -1) : folder}:${consumer.trim()}`;
};

/** Where a workload's OIDC token comes from: called again for each login (a file replaced on disk, a fresh CI token). */
export type TokenSource = () => string | Promise<string>;

export type LoginOptions = Omit<ClientOptions, "token"> & {
  /** The workload identity's id (`idn_…`). */
  identity: string;
  /** Called for a fresh OIDC token at each login: this first one, then before the roll token ends and when the server refuses it. */
  tokenSource: TokenSource;
};

/**
 * A logged-in client's token, kept fresh as the Go and Python clients keep theirs: a new login once
 * less than a fifth of its life (at least a minute) is left, or when the server refuses it.
 */
function relogin(base: string, identity: string, source: TokenSource, doFetch: Fetcher) {
  let token = "";
  let issued = 0;
  let expires = 0;
  let project: string | null = null;
  let pending: Promise<string> | null = null;
  async function login(): Promise<string> {
    const oidc = (await source()).trim();
    const res = await doFetch(`${base}/v1/secrets/login`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ identity, token: oidc }),
      cache: "no-store",
    }).catch((e: unknown) => {
      throw unanswered(e);
    });
    const text = await textOf(res);
    if (!res.ok) throw failure(res, text);
    const a = parseAnswer(text) as { token?: string; project?: string | null; expires_at?: number | null };
    if (!a.token) throw new SecretsError("the login answered no token", 502);
    [token, issued, expires, project] = [a.token, Date.now(), a.expires_at ?? 0, a.project ?? null];
    return token;
  }
  // One login at a time, whoever asks.
  const renew = () => (pending ??= login().finally(() => (pending = null)));
  return {
    renew,
    project: () => project,
    /** The token, renewed first when it's ending, or when `stale` (the one the server refused) is still it. */
    async token(stale?: string): Promise<string> {
      const margin = Math.max(60_000, (expires - issued) / 5);
      // An answer without an expiry is renewed only when the server refuses it.
      const ending = expires > 0 && Date.now() > expires - margin;
      const refused = stale !== undefined && stale === token;
      if (refused || ending) {
        try {
          return await renew();
        } catch (e) {
          // Renewing early that fails keeps the token it has until it really ends.
          if (refused || Date.now() >= expires) throw e;
        }
      }
      return token;
    },
  };
}

/**
 * A client logged in as a workload identity (docs/secrets.md, "Workload identities") with the
 * workload's own OIDC token from `tokenSource`: nothing long-lived in its settings. It logs in again
 * before the roll token ends and when the server refuses it, asking `tokenSource` afresh each time.
 * The project is the identity's unless `project` says otherwise. Throws `SecretsError` when the
 * first login fails.
 */
export async function loginWithIdentity(options: LoginOptions): Promise<SecretsClient> {
  const { identity, tokenSource, ...rest } = options;
  const login = relogin(checkedApi(options.api, options.insecureHttp).replace(/\/+$/, ""), identity, tokenSource, timed(noRedirects(options.fetch ?? fetch), options.timeoutMs ?? TIMEOUT_MS));
  await login.renew();
  return makeClient({ ...rest, token: "", project: options.project ?? login.project() ?? undefined }, login);
}

/** Reads one setting; the process's environment (trimmed) by default. */
export type Getenv = (key: string) => string;

const processEnv: Getenv = (key) => ((globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env?.[key] ?? "").trim();

/**
 * The workload's OIDC token as `fromEnv` finds it, as the Go and Python clients do: `ROLL_OIDC_TOKEN`,
 * the file `ROLL_OIDC_TOKEN_FILE` names (read now: a projected token is replaced on disk), or GitHub
 * Actions' token for the audience `ROLL_OIDC_AUDIENCE` (by default the API's own URL: a token minted
 * for one roll server isn't good at another).
 */
export async function oidcTokenFromEnv(api: string, getenv: Getenv = processEnv, fetchFn: typeof fetch = fetch): Promise<string> {
  const direct = getenv("ROLL_OIDC_TOKEN");
  if (direct) return direct;
  const file = getenv("ROLL_OIDC_TOKEN_FILE");
  if (file) {
    // Node only (a browser has no token file): imported by name, so the package needs no Node types.
    const fsModule: string = "node:fs/promises";
    const { readFile } = (await import(fsModule)) as { readFile: (path: string, encoding: "utf8") => Promise<string> };
    return (await readFile(file, "utf8")).trim();
  }
  const requestUrl = getenv("ACTIONS_ID_TOKEN_REQUEST_URL");
  const bearer = getenv("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
  if (!requestUrl || !bearer) {
    throw new Error("ROLL_IDENTITY is set but there's no OIDC token: set ROLL_OIDC_TOKEN or ROLL_OIDC_TOKEN_FILE, or run in GitHub Actions with `permissions: id-token: write`");
  }
  const audience = getenv("ROLL_OIDC_AUDIENCE") || api.replace(/\/+$/, "");
  const res = await fetchFn(`${requestUrl}${requestUrl.includes("?") ? "&" : "?"}audience=${encodeURIComponent(audience)}`, { headers: { authorization: `Bearer ${bearer}` } });
  if (!res.ok) throw new Error(`GitHub Actions didn't issue an OIDC token (${res.status})`);
  const body = (await res.json()) as { value?: unknown };
  if (typeof body.value !== "string" || !body.value) throw new Error("GitHub Actions answered no OIDC token");
  return body.value;
}

/**
 * A client from the process's settings, as the Go and Python clients' `FromEnv`/`from_env`:
 * `ROLL_API_URL`, then `ROLL_TOKEN`, or `ROLL_IDENTITY` for a workload identity (its OIDC token from
 * `oidcTokenFromEnv`, asked afresh at each login), and `ROLL_PROJECT` if set.
 */
export async function fromEnv(options: { getenv?: Getenv; fetch?: typeof fetch; cacheTtlMs?: number } = {}): Promise<SecretsClient> {
  const env = options.getenv ?? processEnv;
  const fetchFn = options.fetch ?? fetch;
  const api = env("ROLL_API_URL");
  if (!api) throw new Error("ROLL_API_URL isn't set");
  const project = env("ROLL_PROJECT") || undefined;
  const insecureHttp = ["1", "true", "yes"].includes((env("ROLL_INSECURE_HTTP") ?? "").toLowerCase());
  const token = env("ROLL_TOKEN");
  if (token) return createClient({ api, token, project, fetch: options.fetch, cacheTtlMs: options.cacheTtlMs, insecureHttp });
  const identity = env("ROLL_IDENTITY");
  if (identity) return loginWithIdentity({ api, identity, tokenSource: () => oidcTokenFromEnv(api, env, fetchFn), project, fetch: options.fetch, cacheTtlMs: options.cacheTtlMs, insecureHttp });
  throw new Error("set ROLL_TOKEN, or ROLL_IDENTITY for a workload identity");
}

/**
 * A client for one project's secrets (docs/secrets.md, "Consumption"): its environments' values,
 * the runtime resolve (sealed to a key only this process holds, if asked), the digest that changes
 * when the values would, a watch that follows it, one key's record and stored value, and one key's
 * writes.
 */
/** How far behind the kept `X-Roll-Seq` the home's answer may be (a minute of beats; a home node's
 * answer may trail another's by a beat or two): further back, its beacon went back. */
const SEQ_BACK = 60;

export function createClient(options: ClientOptions) {
  return makeClient(options);
}

/** What a watch holds of a folder's last answer: its values and every key's stamp. `off`: a rolld without the delta route. */
type Held = { last: { values: Values; digest: string; basis?: string; stamps: Record<string, string> } | null; off: boolean };

function makeClient(options: ClientOptions, login?: ReturnType<typeof relogin>) {
  const base = checkedApi(options.api, options.insecureHttp).replace(/\/+$/, "");
  const rawFetch = timed(noRedirects(options.fetch ?? fetch), options.timeoutMs ?? TIMEOUT_MS);
  const retries = Math.max(0, options.retries ?? 2);
  const doFetch: Fetcher = (url, init, waitMs) => fetchRetrying(rawFetch, retries, url, init, waitMs);
  let project: Promise<string> | null = options.project ? Promise.resolve(options.project) : null;
  /**
   * Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest `X-Roll-Seq`
   * an answer carried, sent back as `X-Roll-Min-Seq`, so a read region never answers older than
   * what this client wrote or read.
   */
  let seq = 0;
  const minSeq = (): Record<string, string> => (seq ? { "x-roll-min-seq": String(seq) } : {});
  const saw = (res: Response) => {
    const s = res.headers.get("x-roll-seq");
    if (!s || !/^\d{1,15}$/.test(s)) return;
    // The home's answer (no `X-Roll-Region`) much further back: its beacon went back (a restore,
    // a reset), so the kept one would send every read home.
    seq = !res.headers.has("x-roll-region") && Number(s) + SEQ_BACK < seq ? Number(s) : Math.max(seq, Number(s));
  };

  /** `send` with the client's token; a logged-in client's that the server refuses is renewed, then tried once more. */
  async function authed(send: (token: string) => Promise<Response>): Promise<Response> {
    if (!login) return send(options.token);
    const token = await login.token();
    const res = await send(token);
    if (res.status !== 401) return res;
    await res.body?.cancel();
    return send(await login.token(token));
  }

  /** `waitMs`: how long the server may hold the request on purpose (a long poll), on top of the timeout. */
  async function call(method: string, path: string, body?: unknown, raw = false, signal?: AbortSignal, waitMs = 0): Promise<unknown> {
    const res = await authed((token) =>
      doFetch(
        `${base}${path}`,
        {
          method,
          headers: { authorization: `Bearer ${token}`, ...minSeq(), ...(body === undefined ? {} : { "content-type": "application/json" }) },
          body: body === undefined ? undefined : JSON.stringify(body),
          cache: "no-store",
          signal,
        },
        waitMs,
      ),
    );
    saw(res);
    const text = await textOf(res, signal);
    if (!res.ok) throw failure(res, text);
    return raw ? text : text ? parseAnswer(text) : null;
  }

  /** The project: as given, or the scoped token's own (`GET /v1/secrets/whoami`). */
  function projectId(): Promise<string> {
    project ??= (call("GET", "/v1/secrets/whoami") as Promise<{ project?: string | null }>).then((w) => {
      if (!w.project) throw new SecretsError("this token isn't scoped to a project: pass `project`", 400, "project");
      return w.project;
    });
    return project;
  }
  const env = async (e: string) => `/v1/secrets/projects/${enc(await projectId())}/environments/${enc(e)}`;

  /**
   * `fresh`: skip `cacheTtlMs` (a watch that saw the digest move reads anew). `dynamic: false`:
   * no dynamic credential is issued (for a reader that can't renew a lease): those keys are left
   * out and named in `Values.dynamic`, and such an answer can be kept.
   */
  function values(environment: string, o?: { path?: string; format?: undefined; resolve?: boolean; dynamic?: boolean; fresh?: boolean }): Promise<Values>;
  function values(environment: string, o: { path?: string; format: ExportFormat; resolve?: boolean; dynamic?: boolean }): Promise<string>;
  async function values(environment: string, o: { path?: string; format?: ExportFormat; resolve?: boolean; dynamic?: boolean; fresh?: boolean } = {}): Promise<Values | string> {
    const url = `${await env(environment)}/values${qs({ path: o.path, format: o.format, resolve: o.resolve === false ? "false" : undefined, dynamic: o.dynamic === false ? "false" : undefined })}`;
    if (!options.cacheTtlMs || o.format || o.fresh) {
      const v = (await call("GET", url, undefined, !!o.format)) as Values | string;
      // A fresh read is the newest answer: a kept one for the same folder goes.
      if (o.fresh) cache.delete(url);
      return typeof v === "string" ? v : redacted(v);
    }
    return redacted(structuredClone(await cached(url, options.cacheTtlMs, o.dynamic === false)));
  }

  /**
   * `environment`'s values under `path` as text in `format`: `dotenv`, `shell`, `json`, `yaml`,
   * `docker` (an `--env-file`) or `kubernetes` (a Secret), as the other clients' `export`. Never
   * kept by `cacheTtlMs`.
   */
  async function exportValues(environment: string, format: ExportFormat, o: { path?: string; resolve?: boolean; dynamic?: boolean } = {}): Promise<string> {
    return values(environment, { ...o, format });
  }

  /** Values kept for `ttl` ms, then revalidated with their digest (a 304 keeps them). */
  const cache = new Map<string, { values: Values; etag: string | null; at: number }>();
  const now = options.now ?? Date.now;
  async function cached(url: string, ttl: number, noDynamic: boolean): Promise<Values> {
    const hit = cache.get(url);
    if (hit && now() - hit.at < ttl) return hit.values;
    const sep = url.includes("?") ? "&" : "?";
    const res = await authed((token) =>
      doFetch(`${base}${url}${sep}digest=1`, {
        method: "GET",
        headers: { authorization: `Bearer ${token}`, ...minSeq(), ...(hit?.etag ? { "if-none-match": `"${hit.etag}"` } : {}) },
        cache: "no-store",
      }),
    );
    saw(res);
    if (res.status === 304 && hit) {
      hit.at = now();
      return hit.values;
    }
    const text = await textOf(res);
    if (!res.ok) throw failure(res, text);
    const v = parseAnswer(text) as Values;
    const etag = res.headers.get("etag")?.replace(/^W\//, "").replace(/"/g, "") ?? null;
    // Never kept: dynamic credentials (they end with their lease; with `dynamic=false` there are
    // none, only their names) or a key that didn't resolve (the digest may not move when the link
    // recovers).
    if ((v.dynamic.length && !noDynamic) || v.problems.length) cache.delete(url);
    else {
      if (!cache.has(url) && options.cacheSize && cache.size >= options.cacheSize) {
        let oldest: string | null = null;
        for (const [k, x] of cache) if (oldest === null || x.at < cache.get(oldest)!.at) oldest = k;
        if (oldest !== null) cache.delete(oldest);
      }
      cache.set(url, { values: v, etag, at: now() });
    }
    return v;
  }

  /**
   * A watch's read of the values through `…/values/delta`: with the answer it holds (no problems,
   * a basis), only what changed, merged into it; otherwise, or when rolld answers the full set, the
   * whole answer, kept for next time. A rolld without the route: fresh reads from then on.
   */
  async function deltaValues(environment: string, path: string | undefined, held: Held): Promise<Values> {
    if (held.off) return values(environment, { path, fresh: true });
    const e = await env(environment);
    const h = held.last;
    const claim = h?.basis && !h.values.problems.length ? { digest: h.digest, basis: h.basis, stamps: h.stamps } : {};
    let a: Partial<ValuesDelta> & Values;
    try {
      a = (await call("POST", `${e}/values/delta${qs({ path })}`, claim)) as ValuesDelta;
    } catch (err) {
      if (!(err instanceof SecretsError) || ![404, 405, 413].includes(err.status)) throw err;
      held.off = true;
      held.last = null;
      return values(environment, { path, fresh: true });
    }
    // The newest answer: a kept one for the folder goes.
    cache.delete(`${e}/values${qs({ path })}`);
    const { delta, digest, basis, removed, stamps, ...v } = a;
    let kept = stamps ?? {};
    if (delta && h) {
      const all = { ...h.values.values };
      kept = { ...h.stamps };
      for (const k of removed ?? []) {
        delete all[k];
        delete kept[k];
      }
      Object.assign(all, v.values);
      Object.assign(kept, stamps);
      v.values = all;
    }
    held.last = { values: v, digest: digest ?? "", basis, stamps: kept };
    return redacted(structuredClone(v));
  }

  const secretUrl = async (environment: string, key: string, path?: string, suffix = "", q: Record<string, string | undefined> = {}) =>
    `${await env(environment)}/secrets/${enc(key)}${suffix}${qs({ path, ...q })}`;

  /**
   * `key`'s record as `path`'s folder (the root by default) sees it, without its value: its
   * version, comment, link kind and where it's set (`source`: its own, a base's or an import's).
   * null when the folder has no such key.
   */
  async function secret(environment: string, key: string, o: { path?: string } = {}): Promise<SecretInfo | null> {
    let s: Secret;
    try {
      s = (await call("GET", await secretUrl(environment, key, o.path))) as Secret;
    } catch (e) {
      if (e instanceof SecretsError && e.status === 404) return null;
      throw e;
    }
    const { key: k, path, type, version, comment, tags, source, updated_at, updated_by, expires_at, link } = s;
    return { key: k, path, type, version, comment, tags, source, updated_at, updated_by, expires_at: expires_at ?? null, link_kind: link?.kind ?? null };
  }

  /**
   * `key`'s value as stored, references left as written (`resolve=false`). A reveal: the token
   * needs `reveal`, the read is audited, and `cacheTtlMs` never keeps it. A linked key's value
   * still comes from its link. A key that doesn't read (sensitive, a link that failed) is a
   * `SecretsError` with the code `unresolved`; errors never hold the value.
   */
  async function storedValue(environment: string, key: string, o: { path?: string } = {}): Promise<string> {
    const r = (await call("GET", await secretUrl(environment, key, o.path, "/value", { resolve: "false" }))) as { value?: unknown; problems?: Problem[] } | null;
    const problem = r?.problems?.[0];
    if (problem) throw new SecretsError(`${key} doesn't read: ${problem.problem}`, 409, "unresolved");
    if (typeof r?.value !== "string") throw new SecretsError(`the answer for ${key} has no value`, 502);
    return r.value;
  }

  /**
   * Sets `key` to `value` in `path`'s folder (the root by default), replacing a link the key had;
   * `comment` and the change's `message` are optional. Answers the change and the key's new
   * version; the same value again writes nothing (`change: null`). A protected environment, or a
   * folder that needs approval, is a `SecretsError` with the code `approval_required` (open a
   * change request instead). Errors never hold the value. Drops the cached reads.
   */
  async function set(environment: string, key: string, value: string, o: { path?: string; comment?: string; message?: string } = {}): Promise<Written> {
    try {
      return (await call("PUT", await secretUrl(environment, key, o.path), { value, link: null, comment: o.comment, message: o.message })) as Written;
    } finally {
      cache.clear();
    }
  }

  /**
   * Deletes `key` from `path`'s folder. A key that isn't there (or only shows through a base or an
   * import) is `{deleted: false}`, not an error; `approval_required` as for `set`. Drops the cached
   * reads.
   */
  async function del(environment: string, key: string, o: { path?: string } = {}): Promise<Deleted> {
    try {
      const w = (await call("DELETE", await secretUrl(environment, key, o.path))) as Written;
      return { deleted: true, change: w.change };
    } catch (e) {
      if (e instanceof SecretsError && e.status === 404) return { deleted: false, change: null };
      throw e;
    } finally {
      cache.clear();
    }
  }

  function resolve(environment: string, o: { consumer: string; path?: string; sealTo?: undefined }): Promise<Values>;
  function resolve(environment: string, o: { consumer: string; path?: string; sealTo: string }): Promise<SealedValues>;
  async function resolve(environment: string, o: { consumer: string; path?: string; sealTo?: string }): Promise<Values | SealedValues> {
    const sealed = o.sealTo === undefined ? {} : { seal_to: o.sealTo, seal_version: 2 };
    const r = (await call("POST", `${await env(environment)}/resolve`, { consumer: o.consumer, path: o.path, ...sealed })) as Values | SealedValues;
    return o.sealTo === undefined ? redacted(r as Values) : r;
  }

  /** A TOTP key's current code (docs/secrets.md, "TOTP keys"): needs reveal, audited without the code. */
  async function totp(environment: string, key: string, o: { path?: string } = {}): Promise<Totp> {
    return (await call("GET", `${await env(environment)}/secrets/${enc(key)}/totp${qs({ path: o.path })}`)) as Totp;
  }

  /**
   * The folder's digest. With `since` and `waitSeconds` (at most 25), a long poll: it answers as
   * soon as the digest differs from `since`, or with the same one when the wait runs out.
   */
  async function digest(environment: string, path?: string, o: { since?: string; waitSeconds?: number; signal?: AbortSignal } = {}): Promise<string> {
    const wait = o.since && o.waitSeconds ? { since: o.since, wait: String(Math.min(25, Math.max(1, Math.round(o.waitSeconds)))) } : {};
    const waitMs = wait.wait ? Number(wait.wait) * 1000 : 0;
    return ((await call("GET", `${await env(environment)}/digest${qs({ path, ...wait })}`, undefined, false, o.signal, waitMs)) as { digest: string }).digest;
  }

  async function renew(lease: string, ttlMinutes?: number): Promise<Lease> {
    return (await call("POST", `/v1/secrets/projects/${enc(await projectId())}/leases/${enc(lease)}/renew`, ttlMinutes ? { ttl_minutes: ttlMinutes } : {})) as Lease;
  }

  /** Ends a dynamic lease now (`DELETE …/leases/{id}`): its credential stops working. */
  async function revoke(lease: string): Promise<void> {
    await call("DELETE", `/v1/secrets/projects/${enc(await projectId())}/leases/${enc(lease)}`);
  }

  /**
   * Calls `onChange` with the values now, then follows the digest and calls it again whenever they
   * change, renewing the dynamic leases of the latest values meanwhile, each at two thirds of the
   * life it has left (as `roll run --watch` does; a renewal that fails is tried again with a
   * backoff, well before the lease ends). It long-polls (a change arrives within a second or two);
   * a server that answers at once is asked again every `intervalMs`. Returns the function that
   * stops it, whose promise settles once `revokeOnStop` has revoked the leases.
   */
  function watch(environment: string, o: WatchOptions): () => Promise<void> {
    const every = Math.max(1, o.intervalMs ?? 5000);
    const fail = o.onError ?? (() => {});
    let stopped = false;
    // Stopping abandons a held long poll (nothing is called back after stop).
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    // The latest values' leases, each with when it's next renewed.
    let due = new Map<string, { end: number | null; at: number; failures: number }>();
    let renewTimer: ReturnType<typeof setTimeout> | undefined;
    let renewing = false;
    // A lease that can't be renewed: the next round reads again for a new credential, whatever
    // the digest says.
    let reread = false;
    // Leases handed to `onChange` and not revoked (`revokeOnStop`).
    let handed = new Set<string>();
    let last: string | null = null;
    // Always a fresh read: the digest moved, so a kept answer is the old one. Only what changed
    // since the values this watch holds.
    const held: Held = { last: null, off: false };
    const load = () => (o.consumer ? resolve(environment, { consumer: o.consumer, path: o.path }) : deltaValues(environment, o.path, held));
    const schedule = () => {
      clearTimeout(renewTimer);
      if (stopped || renewing || !due.size) return;
      const next = Math.min(...[...due.values()].map((d) => d.at));
      renewTimer = setTimeout(renewDue, Math.min(2 ** 31 - 1, Math.max(0, next - Date.now())));
    };
    const renewDue = async () => {
      renewing = true;
      for (const [id, d] of due) {
        if (stopped || d.at > Date.now()) continue;
        try {
          const l = await renew(id);
          d.end = typeof l?.expires_at === "number" ? l.expires_at : d.end;
          d.failures = 0;
          const wait = renewIn(d.end, Date.now(), Math.max(1, o.renewMs ?? 600_000));
          if (wait === null) due.delete(id);
          else d.at = Date.now() + wait;
        } catch (e) {
          if (!stopped) fail(e);
          const status = e instanceof SecretsError ? e.status : 0;
          const after = e instanceof SecretsError && e.retryAfter !== null ? Math.min(e.retryAfter, 3600) * 1000 : null;
          const wait = retryable(status) ? retryIn(++d.failures, d.end, Date.now(), after, Math.random()) : null;
          if (wait === null) due.delete(id);
          else d.at = Date.now() + wait;
          if (wait === null && rereads(status)) reread = true;
        }
      }
      renewing = false;
      schedule();
    };
    const take = async (v: Values) => {
      const next = new Map<string, { end: number | null; at: number; failures: number }>();
      for (const id of v.leases) {
        const end = v.lease_ends?.[id] ?? null;
        const wait = renewIn(end, Date.now(), Math.max(1, o.renewMs ?? 600_000));
        const kept = due.get(id);
        if (kept) next.set(id, kept);
        else if (wait !== null) next.set(id, { end, at: Date.now() + wait, failures: 0 });
      }
      due = next;
      schedule();
      if (o.revokeOnStop) for (const id of v.leases) handed.add(id);
      await o.onChange(v);
      // Taken: the leases it replaced are no longer in use.
      if (o.revokeOnStop) {
        const now = new Set(v.leases);
        for (const id of handed) if (!now.has(id)) revoke(id).catch(fail);
        handed = now;
      }
    };
    // Rounds that failed in a row: the wait after one grows with them (`watchBackoff`).
    let failures = 0;
    const tick = async () => {
      if (stopped) return;
      // How soon to ask again: at once after a held or changed answer, else `every`.
      let next = every;
      try {
        const asked = Date.now();
        const now = await digest(environment, o.path, last === null ? { signal: abort.signal } : { since: last, waitSeconds: 25, signal: abort.signal });
        if (stopped) return;
        if (last !== null && (now !== last || Date.now() - asked >= 1000)) next = 0;
        if (last === null || now !== last || reread) {
          const before = last;
          const wanted = reread;
          reread = false;
          last = now;
          // A load that failed (the network, the server), or a change that doesn't resolve, keeps
          // what's running and is read again after a backoff, until it resolves: the digest may
          // not move when a link recovers (as `roll run --watch`).
          const v = await load().catch((e) => {
            last = before;
            reread ||= wanted;
            throw e;
          });
          if (v.problems.length) {
            last = before;
            reread ||= wanted;
            throw new SecretsError(`${environment} doesn't resolve: ${v.problems.map((p) => `${p.key}: ${p.problem}`).join("; ")}`, 409, "unresolved");
          }
          // A callback that throws waits for the next change (the first: the next round).
          await take(v).catch((e) => {
            if (before === null) last = null;
            fail(e);
          });
        }
        failures = 0;
      } catch (e) {
        // Never at once after a failed read: the digest still differs, so that would loop.
        next = watchBackoff(e, ++failures, every);
        fail(e);
      }
      if (!stopped) timer = setTimeout(tick, next);
    };
    void tick();
    return async () => {
      stopped = true;
      abort.abort();
      clearTimeout(timer);
      clearTimeout(renewTimer);
      if (o.revokeOnStop) await Promise.all([...handed].map((id) => revoke(id).catch(() => {})));
      handed.clear();
    };
  }

  /**
   * An encryption key (docs/secrets.md, "Encryption keys"): the key stays in roll; data goes there
   * and back. Strings are sent as UTF-8; decrypt answers bytes.
   */
  function transit(name: string) {
    const at = async (op: string) => `/v1/secrets/projects/${enc(await projectId())}/transit/${enc(name)}/${op}`;
    const post = async <T>(op: string, body: unknown) => (await call("POST", await at(op), body)) as T;
    return {
      encrypt: async (data: Uint8Array | string, context?: string) => (await post<{ ciphertext: string }>("encrypt", { plaintext: toB64(bytes(data)), context })).ciphertext,
      decrypt: async (ciphertext: string, context?: string) => fromB64((await post<{ plaintext: string }>("decrypt", { ciphertext, context })).plaintext),
      /** Over the bytes as given, by the key's type (Ed25519; RSA-PSS or ECDSA DER, Vault's defaults): anyone with `publicKeys()` checks it. */
      sign: async (data: Uint8Array | string) => (await post<{ signature: string }>("sign", { input: toB64(bytes(data)) })).signature,
      verify: async (data: Uint8Array | string, signature: string) => (await post<{ valid: boolean }>("verify", { input: toB64(bytes(data)), signature })).valid,
      /** HMAC-SHA256, the same for the same input: a lookup column over encrypted fields. */
      hmac: async (data: Uint8Array | string) => (await post<{ hmac: string }>("hmac", { input: toB64(bytes(data)) })).hmac,
      publicKeys: async () => (await call("GET", await at("public"))) as TransitPublicKey[],
    };
  }

  /**
   * A sealed resolve's values, opened with the key pair whose public key was `sealTo`, only as what
   * was asked: the box must be sealed for this project, `environment`, folder (`path`, the root by
   * default) and `consumer` (the context the answer carries isn't trusted). Throws `SecretsError` (code `sealed_context`) for an answer
   * sealed for anything else.
   */
  async function open(r: SealedValues, secretKey: Uint8Array, asked: { environment: string; consumer: string; path?: string }): Promise<Record<string, string>> {
    const context = sealContext(await projectId(), asked.environment, asked.path, asked.consumer);
    if (r.context !== context) throw new SecretsError(`the sealed values are for ${r.context}, not ${context}`, 502, "sealed_context");
    let plain: Uint8Array;
    try {
      plain = openSealed(r.sealed, secretKey, context);
    } catch {
      throw new SecretsError(`the sealed values don't open as ${context}`, 502, "sealed_context");
    }
    let values: unknown;
    try {
      values = JSON.parse(new TextDecoder().decode(plain));
    } catch {
      values = null;
    }
    if (!values || typeof values !== "object" || Array.isArray(values)) throw new SecretsError("the sealed values aren't a map", 502);
    return values as Record<string, string>;
  }

  /**
   * `resolve` with the values sealed to `secretKey`'s public key on the server and opened here (they
   * are never in the clear between the two), as the other clients' `resolveSealed`: opened only
   * as the project, environment, folder and consumer asked for. `p256`: the key is a P-256 one
   * (`generateKeyPair({ p256: true })`), sealed `roll-seal-v2-p256`.
   */
  async function resolveSealed(environment: string, o: { consumer: string; path?: string; secretKey: Uint8Array; p256?: boolean }): Promise<Values> {
    const r = await resolve(environment, { consumer: o.consumer, path: o.path, sealTo: publicKey(o.secretKey, { p256: o.p256 }) });
    const values = await open(r, o.secretKey, { environment, consumer: o.consumer, path: o.path });
    const { sealed: _sealed, context: _context, ...rest } = r;
    return redacted({ ...rest, values });
  }

  return { values, export: exportValues, secret, storedValue, set, delete: del, resolve, resolveSealed, digest, totp, renew, revoke, watch, open, transit, project: projectId };
}

export type SecretsClient = ReturnType<typeof createClient>;
