/**
 * For a team's own tests against a roll preview (docs/previews.md, "Automation" and "Snapshots
 * from the team's own tests"): the project's bypass secret, or CI's own OIDC token, sent to the
 * preview's own origin only, and pictures for the preview's visual review. No dependency: Playwright's page is taken by the
 * few methods used.
 */

/** The header the project's bypass secret goes in. */
export const BYPASS_HEADER = "x-roll-preview-bypass";

/** The header CI's OIDC token goes in (a project's `bypass_issuers`). */
export const OIDC_HEADER = "x-roll-preview-oidc";

/** The audience a `bypass_issuers` rule takes by default. */
export const OIDC_AUDIENCE = "roll-previews";

/**
 * CI's own OIDC token instead of the secret: in GitHub Actions the job's, asked from GitHub
 * (the job needs `permissions: id-token: write`) and asked again a minute before it expires;
 * elsewhere `ROLL_PREVIEW_OIDC` (GitLab's `id_tokens:`, say), taken as it is.
 */
export interface OidcOptions {
  oidc: true;
  /** The token's `aud`, the rule's `audience` (default: `roll-previews`). */
  audience?: string;
}

/** How CI gets into a private preview: the project's bypass secret, or its OIDC token. */
export type BypassWith = string | OidcOptions;

/** What of a Playwright `Route` the bypass uses. */
export interface RouteLike {
  request(): { headers(): Record<string, string> };
  continue(options: { headers: Record<string, string> }): Promise<void>;
}

/** What of a Playwright `Page` these use. */
export interface PageLike {
  url(): string;
  route(url: string, handler: (route: RouteLike) => Promise<void> | void): Promise<void>;
  screenshot(options: { fullPage?: boolean; animations?: "disabled" | "allow" }): Promise<Uint8Array>;
}

export interface SnapshotOptions extends Partial<OidcOptions> {
  /** The project's bypass secret (default: `ROLL_PREVIEW_BYPASS`); with `oidc`, CI's OIDC token instead. */
  secret?: string;
  /**
   * The head the test ran against, a changeset or git commit: roll refuses a picture of another
   * head. By default `ROLL_PREVIEW_HEAD`, then a pull request event's head commit (on
   * `pull_request` workflows `GITHUB_SHA` is GitHub's merge commit, never the head), then
   * `GITHUB_SHA`.
   */
  head?: string;
  /** Where the preview is (default: the page's own origin). */
  baseURL?: string;
}

/** What roll answered: the page of the visual review and the head it's kept at. */
export interface Snapshot {
  page: string;
  head: string;
}

/** A variable of the process the tests run in (Node), if there is one. */
const env = (k: string): string | undefined => (globalThis as { process?: { env: Record<string, string | undefined> } }).process?.env[k] || undefined;

/** The head a CI run tested: see [`SnapshotOptions.head`]. */
export async function ciHead(): Promise<string | undefined> {
  const own = env("ROLL_PREVIEW_HEAD");
  if (own) return own;
  const path = env("GITHUB_EVENT_PATH");
  if (path && /^pull_request/.test(env("GITHUB_EVENT_NAME") ?? "")) {
    try {
      // Named at run time: the package has no Node types, and runs only where Node is.
      const fs = "node:fs/promises";
      const { readFile } = (await import(fs)) as { readFile(path: string, encoding: "utf8"): Promise<string> };
      const sha = JSON.parse(await readFile(path, "utf8"))?.pull_request?.head?.sha;
      if (typeof sha === "string" && /^[0-9a-f]{40}$/.test(sha)) return sha;
    } catch {
      // No event file to read: GITHUB_SHA, as on other events.
    }
  }
  return env("GITHUB_SHA");
}

/** A token's `exp` (unix seconds), read without verifying it: only to know when to ask again. */
function expiry(token: string): number | undefined {
  try {
    const part = token.split(".")[1].replace(/-/g, "+").replace(/_/g, "/");
    const exp = JSON.parse(atob(part.padEnd(part.length + ((4 - (part.length % 4)) % 4), "=")))?.exp;
    return typeof exp === "number" ? exp : undefined;
  } catch {
    return undefined;
  }
}

/** GitHub's tokens by where they're asked and for which audience: kept until a minute before `exp`. */
const tokens = new Map<string, { token: Promise<string>; until: number }>();

/**
 * CI's OIDC token for a project's `bypass_issuers` (see [`OidcOptions`]). Never logged, and never
 * in an error: a refusal says only GitHub's status.
 */
export async function oidcToken(audience: string = OIDC_AUDIENCE): Promise<string> {
  const url = env("ACTIONS_ID_TOKEN_REQUEST_URL");
  const auth = env("ACTIONS_ID_TOKEN_REQUEST_TOKEN");
  if (!url || !auth) {
    const own = env("ROLL_PREVIEW_OIDC");
    if (own) return own;
    throw new Error(
      env("GITHUB_ACTIONS")
        ? "bypass: GitHub gives this job no OIDC token (add `permissions: id-token: write` to the workflow or job)"
        : "bypass: no OIDC token (in GitHub Actions, give the job `permissions: id-token: write`; elsewhere set ROLL_PREVIEW_OIDC)",
    );
  }
  const ask = new URL(url);
  ask.searchParams.set("audience", audience);
  const key = ask.toString();
  const kept = tokens.get(key);
  if (kept && Date.now() < kept.until) return kept.token;
  const token = (async () => {
    const r = await fetch(ask, { headers: { authorization: `bearer ${auth}`, accept: "application/json" }, redirect: "error" });
    if (!r.ok) throw new Error(`bypass: GitHub refused the job's OIDC token (${r.status})`);
    const value = ((await r.json()) as { value?: unknown })?.value;
    if (typeof value !== "string" || !value) throw new Error("bypass: GitHub's answer held no OIDC token");
    return value;
  })();
  // Asked once by every request that waits on it; a failure is asked again next time.
  tokens.set(key, { token, until: Infinity });
  try {
    const value = await token;
    const exp = expiry(value);
    tokens.set(key, { token, until: exp === undefined ? 0 : exp * 1000 - 60_000 });
    return value;
  } catch (e) {
    tokens.delete(key);
    throw e;
  }
}

/**
 * The header that gets a request into a private preview: the project's bypass secret (default:
 * `ROLL_PREVIEW_BYPASS`), or with `{ oidc: true }` CI's OIDC token, current at each call. For a
 * test's own `fetch` (or Playwright's `request`) to the preview's origin; send it nowhere else.
 */
export async function bypassHeaders(how: BypassWith | undefined = env("ROLL_PREVIEW_BYPASS")): Promise<Record<string, string>> {
  if (typeof how === "object") return { [OIDC_HEADER]: await oidcToken(how.audience) };
  if (!how) throw new Error("bypass: no secret (set ROLL_PREVIEW_BYPASS, or use { oidc: true })");
  return { [BYPASS_HEADER]: how };
}

/**
 * The project's bypass secret (or with `{ oidc: true }` CI's OIDC token) on every request to the
 * preview's own origin (`baseURL`'s), and on none elsewhere: a page can send a header set for the
 * whole browser anywhere.
 */
export async function bypass(page: PageLike, baseURL: string, how: BypassWith | undefined = env("ROLL_PREVIEW_BYPASS")): Promise<void> {
  // Said at once, not at the first request: a test fails where it was set up.
  await bypassHeaders(how);
  const origin = new URL(baseURL).origin;
  await page.route(`${origin}/**`, async (route) => route.continue({ headers: { ...route.request().headers(), ...(await bypassHeaders(how)) } }));
}

/** A picture (PNG bytes) sent as page `snap:<name>` of the preview's visual review. */
export async function sendSnapshot(baseURL: string, name: string, png: Uint8Array, options: SnapshotOptions = {}): Promise<Snapshot> {
  const auth = await bypassHeaders(options.oidc ? { oidc: true, audience: options.audience } : (options.secret ?? env("ROLL_PREVIEW_BYPASS")));
  const url = new URL("/__roll/snapshot", new URL(baseURL).origin);
  url.searchParams.set("name", name);
  const head = options.head ?? (await ciHead());
  if (head) url.searchParams.set("head", head);
  const r = await fetch(url, { method: "POST", headers: { ...auth, "content-type": "image/png" }, body: new Blob([new Uint8Array(png)], { type: "image/png" }), redirect: "error" });
  const text = await r.text();
  if (r.status !== 201) {
    // A picture of another head than the preview's: say which head the test sent, and from where.
    const said = r.status === 409 && head ? ` (sent head ${head}${env("GITHUB_EVENT_NAME") ? ` on a ${env("GITHUB_EVENT_NAME")} event` : ""}; set ROLL_PREVIEW_HEAD or the head option to the commit the preview runs)` : "";
    throw new Error(`snapshot ${name}: ${r.status} ${text.slice(0, 300)}${said}`);
  }
  return JSON.parse(text) as Snapshot;
}

/** The page as it is now (whole, animations stopped), sent as `snap:<name>`. */
export async function snapshot(page: PageLike, name: string, options: SnapshotOptions = {}): Promise<Snapshot> {
  const png = await page.screenshot({ fullPage: true, animations: "disabled" });
  return sendSnapshot(options.baseURL ?? page.url(), name, png, options);
}
