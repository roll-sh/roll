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
 * GitHub's `/commits/<rev>/<path>` when its first segment isn't the branch: the first longer
 * branch that has a history, as roll's address (`/commits/feature%2Flogin?path=…`), or null (the
 * plain reading stands).
 */
export async function slashCommits(repo: Repo, splat: string): Promise<string | null> {
  const p = splat.replace(/\/+$/, "").split("/");
  const data = await import("@/lib/repo-data");
  const [rev, path] = [p[1], p.slice(2).join("/")];
  if ((await data.commits(repo, rev, path)).page) return null;
  const e = encodeURIComponent;
  for (const s of slashSplits(rev, path)) if ((await data.commits(repo, s.rev, s.path || undefined)).page) return `/${repo.full_name}/commits/${e(s.rev)}${s.path ? `?path=${e(s.path)}` : ""}`;
  return null;
}
