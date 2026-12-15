import { createFileRoute } from "@tanstack/react-router";
import { SearchForm } from "@/components/code/search";
import { SearchResults } from "@/components/repo/search-results";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import type { Query } from "@/lib/repo-read";

const flag = (v: string | undefined) => ["1", "true", "on"].includes(v ?? "");

/** Code search over the default branch: literal and case-insensitive by default, regex on request. */
export const Route = createFileRoute("/$owner/$repo/search")({
  loaderDeps: ({ search: sp }): Query => ({
    q: (sp.q ?? "").trim(),
    regex: flag(sp.regex),
    case: flag(sp.case),
    path: (sp.path ?? "").trim(),
    rev: (sp.rev ?? "").trim(),
    more: flag(sp.more),
  }),
  loader: async ({ context: { repo }, deps: query }) => {
    if (!query.q) return null;
    const data = await import("@/lib/repo-data");
    return data.search(repo, query);
  },
  head: ({ match }) => repoHead(match, "Search"),
  component: SearchPage,
  pendingComponent: () => <TableSkeleton />,
});

function SearchPage() {
  const { repo: r } = Route.useRouteContext();
  const query = Route.useLoaderDeps();
  const found = Route.useLoaderData();
  const full = r.full_name;
  const branch = r.default_branch;
  return (
    <div className="space-y-4">
      <SearchForm initial={query} action={`/${full}/search`} autoFocus={!query.q} rev={query.rev || undefined} />
      {query.rev && (
        <p className="text-[12px] text-subtle">
          Searching at <span className="font-mono text-muted">{query.rev}</span> ·{" "}
          <a href={`/${full}/search?q=${encodeURIComponent(query.q)}`} className="hover:text-fg">
            search {branch} instead
          </a>
        </p>
      )}
      {!found ? (
        <p className="text-[12px] text-subtle">
          Search {query.rev ? "this revision" : "the default branch"}. Press <kbd className="rounded border border-line px-1 font-mono text-[10px]">/</kbd> anywhere in the repo to
          come back here, <kbd className="rounded border border-line px-1 font-mono text-[10px]">t</kbd> to find a file by name.
        </p>
      ) : "error" in found ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-4 text-[13px] text-danger">{found.error}</p>
      ) : (
        <SearchResults
          repo={full}
          result={found.result}
          query={query}
          defaultBranch={branch}
          what={query.rev ? "this revision" : undefined}
          // Past the first 100: up to the API's 500 (then narrowing the path is the way).
          more={found.result.truncated && !query.more ? `?${new URLSearchParams({ ...Object.fromEntries(Object.entries({ q: query.q, path: query.path, rev: query.rev, regex: query.regex ? "1" : "", case: query.case ? "1" : "" }).filter(([, v]) => v)), more: "1" })}` : undefined}
        />
      )}
    </div>
  );
}
