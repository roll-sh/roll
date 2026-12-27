/**
 * The project somebody opened a repository from. Its own pages (`/acme/shop/changes`) are the same
 * addresses for everyone; opened from a project's canvas they stand in the dashboard, with the
 * repository's places in its sidebar and the way back to the canvas. It's a cookie of this browser
 * session, so the server draws a reload in the right frame at once. What's opened from its public
 * front page is public too, and Back from there is the dashboard again.
 * What writes it is repo-in-project-keep.ts, apart, as this is in every page's first load.
 * It opens nothing: what it names is only a place to go back to.
 */
import { getGlobalStartContext } from "@tanstack/react-start";
import { signedInHint } from "./public-pages";

/** `card`: the repository as the canvas has it, which can still be under an older name. `id` is "" for what's on no canvas. */
export type InProject = { repo: string; card: string; id: string; name: string };

export const COOKIE = "roll_repo_in";
/** So many repositories are remembered, the last one first. */
export const MOST = 5;

export function openedIn(cookies: string | null | undefined): InProject[] {
  const raw = cookies?.split(";").find((c) => c.trim().startsWith(COOKIE + "="));
  if (!raw) return [];
  try {
    const all: unknown = JSON.parse(decodeURIComponent(raw.trim().slice(COOKIE.length + 1)));
    const is = (o: Partial<InProject> | null): o is InProject => [o?.repo, o?.card, o?.id, o?.name].every((v) => typeof v === "string");
    return Array.isArray(all) ? all.filter(is).slice(0, MOST) : [];
  } catch {
    return [];
  }
}

export const now = () => {
  if (typeof document !== "undefined") return openedIn(document.cookie);
  try {
    return (getGlobalStartContext() as { repos?: InProject[] } | undefined)?.repos ?? [];
  } catch {
    // Outside a request (a test, a router made early).
    return [];
  }
};
export const same = (repo: string) => (o: InProject) => o.repo.toLowerCase() === repo.toLowerCase();

/** Where in this tab's history somebody is (`__TSR_index`): the router counts it. The server has none, nor a page that's read ahead of a click. */
export const stepOf = (location: { state: object }) => (location.state as { __TSR_index?: number }).__TSR_index;
/** Where in this tab's history its public front page is, by repository. What comes after it was opened from there. */
const publicAt = new Map<string, number>();
/** Somebody looks at its public front page, at this step. */
export const wentPublic = (repo: string, step = 0) => void publicAt.set(repo.toLowerCase(), step);
/** They're in the dashboard again: what they open next is too. */
export const cameBack = (repo: string) => void publicAt.delete(repo.toLowerCase());

/** The project it was opened from, if any: where its public pages lead back to. */
export const homeOf = (repo: string): InProject | null => (signedInHint() && now().find(same(repo))) || null;
/** The project a repository's page stands in, if any. Its front page (`/acme/shop`) is always the public one. */
export function projectOf(repo: string, pathname: string, step = Infinity): InProject | null {
  if (pathname.split("/").filter(Boolean).length < 3 || step > (publicAt.get(repo.toLowerCase()) ?? Infinity)) return null;
  return homeOf(repo);
}
