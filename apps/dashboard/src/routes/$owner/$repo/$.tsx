import { createFileRoute, notFound, redirect } from "@tanstack/react-router";

const e = encodeURIComponent;

/**
 * GitHub's addresses under a repo that roll names otherwise, so one pasted from GitHub (or a
 * mirrored repo's own links) lands on roll's page: `/commit/<sha>` (a git commit id resolves to its
 * changeset), `/pull/<n>`, `/pulls`, `/issues/<n>`, `/issues`, `/blame/<rev>/<path>`, `/tags`.
 * Anything else under a repo is a real 404. One route, not one each: the route tree is in every page.
 */
export function githubAlias(repo: string, rest: string): string | null {
  const p = rest.replace(/\/+$/, "").split("/");
  const base = `/${repo}`;
  switch (p[0]) {
    case "commit":
      return p[1] ? `${base}/changeset/${e(p[1])}` : null;
    case "pull":
      return p[1] && /^\d+$/.test(p[1]) ? `${base}/changes/${p[1]}` : null;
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
  beforeLoad: ({ params: { owner, repo, _splat = "" } }) => {
    const to = githubAlias(`${e(owner)}/${e(repo)}`, _splat);
    if (!to) throw notFound();
    throw redirect({ href: to, statusCode: 302 });
  },
});
