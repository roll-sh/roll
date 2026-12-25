import { ACTIONS, needsProject, productName, type Action, type OAuthClient, type Preset, type Rule } from "./access-api";

/** What the consent screen says, in a person's words (docs/mcp.md, "Authorization"). Reading sees what's there; opening what's in it is `reveal` (docs/permissions.md, "Actions"). */

const CAN: Record<Action, string> = {
  read: "See what you have, with its settings, logs and code",
  write: "Create and change things",
  delete: "Delete things",
  reveal: "Open rows, files and messages, and read passwords and secrets",
  deploy: "Ship to production",
  admin: "Manage people, tokens and settings",
  scan: "Check text for leaked secrets",
};
const DOING: Record<Action, string> = {
  read: "looking at anything",
  write: "changing things",
  delete: "deleting things",
  reveal: "opening rows, files or messages, reading secrets",
  deploy: "shipping to production",
  admin: "managing people and tokens",
  scan: "checking text for secrets",
};
const CANT: Partial<Record<Action, string>> = { write: "change things", delete: "delete things", reveal: "open rows, files or messages, read secrets", deploy: "ship to production", admin: "manage people and tokens" };

const list = (words: string[]) => (words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} or ${words[words.length - 1]}`);

export interface PlainRules {
  /** What it does without asking, one line each. */
  can: string[];
  /** What it asks its person about first; none: null. */
  asks: string | null;
  /** What it can't do at all; nothing left out: null. */
  cant: string | null;
  /** Where the rules hold, when not everywhere ("Only in development"). */
  only: string[];
}

/** Rules in a person's words. An action some rule allows is allowed; one only ever asked for asks. */
export function plainRules(rules: Rule[], askOtherwise = false): PlainRules {
  const effect = (a: Action) => (rules.some((r) => r.actions[a] === "allow") ? "allow" : rules.some((r) => r.actions[a] === "ask") ? "ask" : null);
  const of = (e: "allow" | "ask" | null) => ACTIONS.filter((a) => effect(a) === e);
  const asks = of("ask").map((a) => DOING[a]);
  const left = of(null).flatMap((a) => CANT[a] ?? []);
  const only: string[] = [];
  const products = [...new Set(rules.map((r) => r.product))];
  if (products.length && !products.includes("*")) only.push(`Only ${list(products.map(productName))}`);
  const envs = [...new Set(rules.flatMap((r) => r.environments ?? []))];
  if (envs.length && rules.every((r) => r.environments?.length)) only.push(`Only in ${list(envs)}`);
  return {
    can: of("allow").map((a) => CAN[a]),
    asks: askOtherwise ? "Asks you first for anything else" : asks.length ? `Asks you before ${list(asks)}` : null,
    cant: askOtherwise || !left.length || !rules.length ? null : `Can't ${list(left)}`,
    only,
  };
}

/** The consent screen's short names for the presets it offers as tabs. */
const TAB: Record<string, string> = { "read-only": "Read only", agent: "Read and write", development: "Development only", previews: "Previews only", "as-you": "Works as you", developer: "Ask me first", full: "Full access" };
export const tabName = (p: Preset) => TAB[p.id] ?? p.name;

/**
 * The tabs a consent offers: read only and read and write, and whatever else the client asked for.
 * One project is a place, not a kind of access: it's read and write with the project picked below.
 */
export function tabsFor(scope: string | null | undefined, presets: Preset[]): Preset[] {
  const asked = (scope ?? "").split(/\s+/);
  const ids = ["read-only", "agent", ...presets.map((p) => p.id).filter((id) => asked.includes(id) && id !== "project")];
  const tabs = [...new Set(ids)].flatMap((id) => presets.find((p) => p.id === id) ?? []);
  return tabs.length ? tabs : presets.slice(0, 1);
}

/** `roll login`'s tabs: its own two, and whatever else it asked for (`--scope`). */
export function cliTabs(scope: string | null | undefined, presets: Preset[]): Preset[] {
  const asked = (scope ?? "").split(/\s+/);
  const tabs = presets.filter((p) => p.id === "as-you" || p.id === "developer" || (asked.includes(p.id) && p.id !== "project"));
  return tabs.sort((a, b) => Number(b.id === "as-you") - Number(a.id === "as-you") || Number(b.id === "developer") - Number(a.id === "developer"));
}

/** What `roll login`'s two choices mean: their rules, line by line, would say less than they do. */
export const CLI_WORDS: Record<string, Pick<PlainRules, "can" | "asks">> = {
  "as-you": {
    can: ["Reads, changes, pushes and deploys wherever you can, production too"],
    asks: "Asks you before it deletes, puts a folder from this computer into production, opens a protected environment, or changes members, tokens or settings",
  },
  developer: {
    can: ["Opens and changes what isn't protected"],
    asks: "Asks you in the browser before a push, a deploy, a delete or a change to production, whether you typed it or an agent did",
  },
};

/** Whether these rules let a client deploy to production with nobody asked. */
export function deploysUnasked(rules: Rule[]): boolean {
  return rules.some(
    (r) =>
      r.actions.deploy === "allow" &&
      (r.product === "*" || r.product === "apps") &&
      !r.unprotected &&
      (!r.environments || r.environments.some((e) => e === "production" || (e.endsWith("*") && "production".startsWith(e.slice(0, -1))))),
  );
}

/** How much someone gives: one of the tabs, maybe in one project, or rules of their own (`tab` null). */
export interface Choice {
  tab: Preset | null;
  /** The project picked, "" for all of them, null until something is picked. */
  project: string | null;
  /** The client asked for one project: nothing is allowed until one is picked, or all of them. */
  one?: boolean;
  custom: Rule[];
  /** The preset `custom` came from in the builder, until it's changed there. */
  from?: string | null;
}
/** Whether it still has to be said where it works: never everywhere by leaving it out. */
export const wantsProject = (c: Choice) => c.project === null && c.tab !== null && (Boolean(c.one) || needsProject(c.tab));
export const rulesOfChoice = (c: Choice): Rule[] => (!c.tab ? c.custom : wantsProject(c) ? [] : rulesIn(c.tab, c.project ?? ""));

/** A preset's rules, in one project or everywhere. */
export function rulesIn(p: Preset, project: string): Rule[] {
  return p.rules.map((r) => ({ ...r, resources: r.resources === "*" || r.resources === "project" ? (project ? [{ project }] : "*") : r.resources }));
}

/** Where a redirect goes, as a person would say it: a site, this computer, or an app on it. */
export function returnsTo(uri: string): string {
  try {
    const u = new URL(uri);
    if (u.protocol === "https:") return u.host;
    if (u.protocol === "http:") return "an app on this computer";
    return `the ${u.protocol.slice(0, -1)} app on this device`;
  } catch {
    return uri;
  }
}

/** Whether the browser leaves for a site; an app on the computer takes over and this tab stays. */
export const leavesForSite = (uri: string) => uri.startsWith("https://");

/** Whose a client is, for the "not affiliated" line: the address that publishes it (whoever controls it does), or nobody roll can name. */
export function madeBy(c: Pick<OAuthClient, "id">): string {
  if (c.id.startsWith("https://")) return `is from ${new URL(c.id).host}`;
  if (c.id.startsWith("http://")) return "runs on this computer";
  return "registered itself and picked its own name";
}

const LOCAL = /^(localhost|127(\.\d+){3}|\[::1\])$/;

/** The site someone typed ("northwind.dev", "http://localhost:3000") as its client ID, or null. */
export function siteOf(text: string): string | null {
  const t = text.trim();
  if (!t || /\s/.test(t)) return null;
  try {
    const u = new URL(/^https?:\/\//i.test(t) ? t : LOCAL.test(t.split(/[:/]/)[0]) ? `http://${t}` : `https://${t}`);
    const bare = u.pathname === "/" && !u.search && !u.hash && !u.username && !u.password;
    const known = LOCAL.test(u.hostname) || (u.protocol === "https:" && /\.[a-z][a-z0-9-]+$/i.test(u.hostname));
    return bare && known ? u.origin : null;
  } catch {
    return null;
  }
}

/** Whether a site may have people sent to `uri` (the API's own rule, `site::redirect_ok`). */
export function siteRedirectOk(site: string, uri: string): boolean {
  try {
    const u = new URL(uri);
    const path = u.pathname.toLowerCase().split("/");
    return u.origin === site && !u.username && !u.password && !uri.includes("?") && !uri.includes("#") && path.includes("roll") && path.includes("callback");
  } catch {
    return false;
  }
}

/** A site's authorization link, for one person's sign-in. */
export function authorizationUrl(roll: string, s: { site: string; callback: string; scope: string }, state: string, challenge: string): string {
  const q = new URLSearchParams({ client_id: s.site, redirect_uri: s.callback, response_type: "code", scope: s.scope, state, code_challenge: challenge, code_challenge_method: "S256" });
  return `${roll.replace(/\/+$/, "")}/oauth/authorize?${q}`;
}

/** The whole of a site's side: one file that sends people to roll and takes them back. */
export function siteCode(s: { site: string; scope: string; roll: string; api: string }): string {
  const secure = s.site.startsWith("https:") ? " Secure;" : "";
  return `// Next.js: save as app/api/roll/[step]/route.ts
// Anywhere else: call GET for /api/roll/connect and /api/roll/callback
import { createHash, randomBytes } from "node:crypto";

const SITE = "${s.site}";
const BACK = SITE + "/api/roll/callback";

export async function GET(request: Request) {
  const url = new URL(request.url);

  if (url.pathname.endsWith("/connect")) {
    const state = randomBytes(16).toString("base64url");
    const verifier = randomBytes(32).toString("base64url");
    const ask = new URLSearchParams({
      client_id: SITE,
      redirect_uri: BACK,
      response_type: "code",
      scope: "${s.scope}",
      state,
      code_challenge: createHash("sha256").update(verifier).digest("base64url"),
      code_challenge_method: "S256",
    });
    return new Response(null, {
      status: 302,
      headers: {
        location: "${s.roll.replace(/\/+$/, "")}/oauth/authorize?" + ask,
        "set-cookie": "roll=" + state + "." + verifier + "; Path=/api/roll; HttpOnly;${secure} SameSite=Lax; Max-Age=600",
      },
    });
  }

  const cookie = /(?:^|; )roll=([^;]+)/.exec(request.headers.get("cookie") ?? "");
  const [state, verifier] = (cookie?.[1] ?? "").split(".");
  const code = url.searchParams.get("code");
  if (!code || !state || url.searchParams.get("state") !== state) {
    return new Response("Not connected", { status: 400 });
  }
  const answer = await fetch("${s.api.replace(/\/+$/, "")}/v1/access/oauth/token", {
    method: "POST",
    body: new URLSearchParams({
      grant_type: "authorization_code",
      client_id: SITE,
      redirect_uri: BACK,
      code,
      code_verifier: verifier,
    }),
  });
  if (!answer.ok) return new Response("Not connected", { status: 400 });
  const { access_token, refresh_token } = await answer.json();
  // TODO: save both for the person signed in to your site.
  // access_token lasts an hour. For the next one, send refresh_token to the
  // same address with grant_type=refresh_token and client_id.
  return new Response(null, { status: 302, headers: { location: SITE } });
}
`;
}
