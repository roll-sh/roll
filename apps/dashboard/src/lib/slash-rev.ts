import type { Repo } from "@/lib/code-api";

/**
 * A branch's slashes in a GitHub-shaped address (`/tree/feature/login/src`): roll's own links encode
 * them (`feature%2Flogin`), a pasted one doesn't, so its first segment reads as the revision. Of the
 * refs the whole path starts with (`names`, a tag's as `refs/tags/…`), the branch it names, else the
 * tag, split off the rest; none longer than the first segment, null.
 */
export function slashPick(rev: string, path: string, names: string[]): { rev: string; path: string } | null {
  const segs = [rev, ...path.split("/").filter(Boolean)];
  const fits = (name: string) => {
    const n = name.split("/").length;
    return n > 1 && n <= segs.length && segs.slice(0, n).join("/") === name ? n : 0;
  };
  for (const tags of [false, true])
    for (const full of names) {
      if (full.startsWith("refs/tags/") !== tags) continue;
      const name = tags ? full.slice("refs/tags/".length) : full;
      const n = fits(name);
      if (n) return { rev: name, path: segs.slice(n).join("/") };
    }
  return null;
}

/**
 * Where an address that found nothing goes when its revision is a branch with a slash: none when
 * the revision is there (only the path is missing: a real 404), else the branch (or tag) the address
 * names, at any depth. One cheap probe, and one read of the refs it starts with, only on a page that
 * found nothing.
 */
export async function slashTarget(repo: Repo, rev: string, path: string): Promise<{ rev: string; path: string } | null> {
  const { revisionExists, refsWithin } = await import("@/lib/repo-data");
  if (!path || (await revisionExists(repo, rev))) return null;
  return slashPick(rev, path, await refsWithin(repo, `${rev}/${path}`));
}

/**
 * GitHub's `/commits/<rev>/<path>` (and GitLab's `/-/commits/…`) when its first segment isn't the
 * branch: roll's address for the first longer branch that's there (`/commits/feature%2Flogin?path=…`),
 * or null (the plain reading stands).
 */
export async function slashCommits(repo: Repo, splat: string): Promise<string | null> {
  const p = splat.replace(/^-\//, "").replace(/\/+$/, "").split("/");
  const to = await slashTarget(repo, p[1], p.slice(2).join("/"));
  const e = encodeURIComponent;
  return to && `/${repo.full_name}/commits/${e(to.rev)}${to.path ? `?path=${e(to.path)}` : ""}`;
}
