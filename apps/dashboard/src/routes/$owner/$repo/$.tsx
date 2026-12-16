import { createFileRoute, notFound, redirect } from "@tanstack/react-router";

const e = encodeURIComponent;

/**
 * GitHub's and GitLab's addresses under a repo that roll names otherwise, so one pasted from a host
 * (or a mirrored repo's own links) lands on roll's page: `/commit/<sha>` (a git commit id resolves
 * to its changeset; `.patch` and `.diff` too), `/pull/<n>` (`/pull/<n>/commits/<sha>` its
 * changeset), `/pulls`, `/issues/<n>`, `/issues`, `/blame/<rev>/<path>`, `/commits/<rev>/<path>`,
 * `/tags`, and GitLab's under `/-/` (`merge_requests/<n>`, `blob`, `tree`). Anything else under a
 * repo is a real 404. One route, not one each: the route tree is in every page.
 */
export function githubAlias(repo: string, rest: string): string | null {
  const p = rest.replace(/\/+$/, "").split("/");
  const base = `/${repo}`;
  // GitLab's: the same shapes after `/-/`, a merge request for a pull request; its blob and tree
  // addresses are roll's own.
  if (p[0] === "-") {
    p.shift();
    const kind = p[0] as string | undefined;
    if (kind === "merge_requests") {
      if (p.length === 1) return `${base}/changes`;
      p[0] = "pull";
    } else if ((kind === "blob" || kind === "tree") && p.length >= 2) return `${base}/${p.map(e).join("/")}`;
    // Its lists and a branch's history (roll's own pages under the same names).
    else if ((kind === "branches" || kind === "releases") && p.length === 1) return `${base}/${kind}`;
    else if (kind === "commits" && p.length === 2) return `${base}/commits/${e(p[1])}`;
  }
  switch (p[0]) {
    case "commit":
      return p[1] ? `${base}/changeset/${e(p[1].replace(/\.(patch|diff)$/, ""))}` : null;
    case "pull":
      if (!p[1] || !/^\d+$/.test(p[1])) return null;
      return p[2] === "commits" && p[3] ? `${base}/changeset/${e(p[3])}` : `${base}/changes/${p[1]}`;
    case "commits":
      // One segment is roll's own page; a path after the revision is its history.
      return p.length >= 3 ? `${base}/commits/${e(p[1])}?path=${e(p.slice(2).join("/"))}` : null;
    case "pulls":
      return p.length === 1 ? `${base}/changes` : null;
    case "issues":
      return p.length === 1 ? `${base}/work` : /^\d+$/.test(p[1] ?? "") ? `${base}/work/${p[1]}` : null;
    case "blame":
      return p.length >= 3 ? `${base}/blob/${e(p[1])}/${p.slice(2).map(e).join("/")}?blame=1` : null;
    case "tags":
      return p.length === 1 ? `${base}/branches?tab=tags` : null;
    default:
      return null;
  }
}

export const Route = createFileRoute("/$owner/$repo/$")({
  beforeLoad: async ({ context, params: { owner, repo, _splat = "" } }) => {
    // GitHub's `/commits/<rev>/<path>` with a slash in its branch (`/commits/feature/login`).
    if (/^(-\/)?commits\/[^/]+\/./.test(_splat)) {
      const to = await (await import("@/lib/slash-rev")).slashCommits(context.repo, _splat);
      if (to) throw redirect({ href: to, statusCode: 302 });
    }
    const to = githubAlias(`${e(owner)}/${e(repo)}`, _splat);
    if (!to) throw notFound();
    throw redirect({ href: to, statusCode: 302 });
  },
});
