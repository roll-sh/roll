/**
 * Real status codes for public roll.sh pages. A route's loader decides before anything renders,
 * and Start sends the status with the page: an unknown owner, repo or share (`/agents/s/<id>`) is a
 * 404 with the not-found page, and a renamed repo is a permanent redirect to its new name, keeping
 * the rest of the path and the query. Names the app keeps for itself never reach the API. Git
 * traffic (`.git`, `info/refs`, `git-*-pack`) is answered by server routes and never gets here.
 */

import { notFound, redirect } from "@tanstack/react-router";
import { getGlobalStartContext } from "@tanstack/react-start";
import { appHref } from "./app-path";
import type { Repo } from "./code-api";
import type { RepoLookup } from "./code-server";
import { RESERVED_NAMES, ROLL_OWN_NAMES, TAKEN_LATE_NAMES } from "./reserved-names";
import { hintIn } from "./signed-in-hint";

// roll's own names are reserved for everyone else, but they're owners' pages: roll's org and its redirects.
// So are those that were reserved late.
const own = new Set<string>([...ROLL_OWN_NAMES, ...TAKEN_LATE_NAMES]);
const reserved = new Set<string>(RESERVED_NAMES.filter((n) => !own.has(n)));

/** Whether a top-level path segment can be an owner's page: not one of the app's names, `_x` or `x.y`. */
export function canBeOwner(name: string) {
  return !reserved.has(name.toLowerCase()) && !name.startsWith("_") && !name.includes(".");
}

/** A 404 for a segment that can't be an owner, before asking the API about it. */
export function ownerOr404(name: string) {
  if (!canBeOwner(name)) throw notFound();
}

const reencode = (segment: string) => {
  try {
    return encodeURIComponent(decodeURIComponent(segment));
  } catch {
    return segment;
  }
};

/**
 * The repo a lookup found, or the answer instead: a 404, or a 308 to where a renamed repo lives
 * now. `pathname` and `search` are the request's (`/owner/repo/rest…`, `?query`).
 */
export function repoOr404(found: RepoLookup, pathname: string, search: string): Repo {
  if (!found) throw notFound();
  if ("redirect" in found) {
    const rest = pathname.split("/").filter(Boolean).slice(2).map(reencode);
    const to = `/${found.redirect.split("/").map(encodeURIComponent).join("/")}${rest.length ? `/${rest.join("/")}` : ""}`;
    throw redirect({ href: `${to}${search}`, statusCode: 308 });
  }
  return found.repo;
}

/**
 * Whether this browser says it's signed in (lib/signed-in-hint.ts): its cookie in a browser, what
 * start.ts read from the request on the server. A hint for what to render first, never access.
 */
export function signedInHint(): boolean {
  if (typeof document !== "undefined") return hintIn(document.cookie);
  try {
    return (getGlobalStartContext() as { signedIn?: boolean } | undefined)?.signedIn === true;
  } catch {
    // Outside a request (a test, a router made early): signed out.
    return false;
  }
}

/**
 * What the server drew this page by, for React's first drawing in the browser, which has to be the
 * same: `<html data-signed-in>` (__root.tsx). By then the cookie can say something else: the session
 * ended, or another tab signed in or out.
 */
export const drawnSignedIn = () => (typeof document === "undefined" ? signedInHint() : document.documentElement.hasAttribute("data-signed-in"));

/**
 * Whether a request came from no page at all: its address was typed, or it's a bookmark
 * (`Sec-Fetch-Site: none`). A link says whose page it was on. A browser that doesn't send the header
 * counts as typed.
 */
export const isTyped = (headers: Headers) => (headers.get("sec-fetch-site") ?? "none") === "none";

/** Whether this page's address was typed (`isTyped`, from start.ts). In a browser somebody follows a link on the site, so never. */
export function typedAddress(): boolean {
  if (typeof document !== "undefined") return false;
  try {
    return (getGlobalStartContext() as { typed?: boolean } | undefined)?.typed === true;
  } catch {
    return false;
  }
}

/**
 * roll.sh itself: someone signed in who typed it goes straight to the app (a 307, decided before
 * anything renders). Whoever follows a link to it, from the site or from anywhere else, wants the
 * marketing page, as does everyone signed out. Every other public page stays readable signed in.
 */
export function homeOrApp(signedIn: boolean, typed: boolean) {
  if (signedIn && typed) throw redirect({ href: appHref(), statusCode: 307 });
}

/**
 * A renamed owner (an org, docs/orgs.md): the API answers its old name with the owner under its
 * new one, so the page moves there with a 308, keeping the query (`search`, with its `?`).
 */
export function ownerMoved(found: string, asked: string, search = "") {
  if (found.toLowerCase() === asked.toLowerCase()) return;
  throw redirect({ href: `/${encodeURIComponent(found)}${search}`, statusCode: 308 });
}

/** The value, or a 404 when there's none. */
export function or404<T>(value: T | null | undefined): T {
  if (value == null) throw notFound();
  return value;
}
