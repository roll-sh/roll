import type { Repo } from "@/lib/code-api";

/**
 * A branch's slashes in a GitHub-shaped address (`/tree/feature/login/src`): roll's own links encode
 * them (`feature%2Flogin`), a pasted one doesn't, so its first segment reads as the revision. These
 * are the other ways to split it, the branch a segment longer each time (GitHub's longest match,
 * from the short end: a page tries them only after the plain reading found nothing), at most four.
 */
export function slashSplits(rev: string, path: string): { rev: string; path: string }[] {
  const segs = path.split("/").filter(Boolean);
  const out: { rev: string; path: string }[] = [];
  for (let k = 1; k <= Math.min(4, segs.length); k++) out.push({ rev: [rev, ...segs.slice(0, k)].join("/"), path: segs.slice(k).join("/") });
  return out;
}

/**
 * Where an address that found nothing goes when its revision is a branch with a slash: none when
 * the revision is there (only the path is missing: a real 404), else the first longer branch that's
 * there. One cheap probe, and four more at most, only on a page that found nothing.
 */
export async function slashTarget(repo: Repo, rev: string, path: string): Promise<{ rev: string; path: string } | null> {
  const { revisionExists } = await import("@/lib/repo-data");
  if (await revisionExists(repo, rev)) return null;
  for (const s of slashSplits(rev, path)) if (await revisionExists(repo, s.rev)) return s;
  return null;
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
