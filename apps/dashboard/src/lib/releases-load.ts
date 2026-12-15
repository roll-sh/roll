import { notFound, redirect } from "@tanstack/react-router";
import type { Release, Repo } from "./code-api";
import { or404 } from "./public-pages";

/** What `/{owner}/{repo}/releases/…` shows: the list (a page of it), one release by its tag, or a new one's form. */
export type ReleasesPage = { kind: "list"; releases: Release[]; now: number } | { kind: "one"; release: Release; now: number } | { kind: "new" };

/**
 * The releases pages' one loader, loaded with them: its route in the entry is a stub, as every
 * page loads the entry. `rest` is the path after `releases/`: "", "new", "tag/<tag>" or "latest"
 * (GitHub's: the newest published release that isn't a prerelease, by its tag's address).
 */
export async function loadReleases(repo: Repo, rest: string, before?: string): Promise<ReleasesPage> {
  const data = await import("./repo-data");
  if (!rest) {
    const { releases, now } = await data.releases(repo, before);
    return { kind: "list", releases: or404(releases), now };
  }
  if (rest === "new") return { kind: "new" };
  if (rest === "latest") {
    // The API's own answer: a first page of prereleases can't hide it.
    const latest = await data.latestRelease(repo);
    if (!latest) throw notFound();
    const { releaseHref } = await import("@/components/repo/paths");
    throw redirect({ href: releaseHref(repo.full_name, latest.tag), statusCode: 302 });
  }
  if (!rest.startsWith("tag/") || rest.length === 4) throw notFound();
  const { release, now } = await data.release(repo, rest.slice(4));
  return { kind: "one", release: or404(release), now };
}
