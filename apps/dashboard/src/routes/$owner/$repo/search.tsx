import { createFileRoute } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { commitsHref } from "@/components/repo/paths";
import { SearchForm } from "@/components/code/search";
import { SearchResults } from "@/components/repo/search-results";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { INDEXING } from "@/lib/code-call";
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
    after: sp.after ?? "",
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
      {query.q && <Scopes full={full} branch={branch} q={query.q} />}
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
      ) : "indexing" in found ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-4 text-[13px] text-muted">{INDEXING}</p>
      ) : "error" in found ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-4 text-[13px] text-danger">{found.error}</p>
      ) : (
        <SearchResults
          repo={full}
          result={found.result}
          query={query}
          defaultBranch={branch}
          what={query.rev ? "this revision" : undefined}
          // Past the first 100: up to the API's 500. Then, or when it ran out of time: from where it stopped.
          more={!query.more && !query.after && found.result.matches.length >= 100 && found.result.truncated ? again(query, { more: "1" }) : undefined}
          rest={found.result.next ? again(query, { after: found.result.next }) : undefined}
        />
      )}
    </div>
  );
}

/** The same search again, with something else. */
function again(query: Query, and: Record<string, string>) {
  const { q, path, rev } = query;
  const said = Object.entries({ q, path, rev, regex: query.regex ? "1" : "", case: query.case ? "1" : "" }).filter(([, v]) => v);
  return `?${new URLSearchParams({ ...Object.fromEntries(said), ...and })}`;
}

/**
 * Where else the words can be looked for (GitHub's search sidebar): this page is the code; the
 * history's messages, and the pull requests' and issues' titles, in any state, are their lists'
 * own searches.
 */
function Scopes({ full, branch, q }: { full: string; branch: string; q: string }) {
  const e = encodeURIComponent(q);
  const scopes = [
    { label: "Code", href: null },
    { label: "Commits", href: `${commitsHref(full, branch)}?q=${e}` },
    { label: "Pull requests", href: `/${full}/changes?state=all&q=${e}` },
    { label: "Issues", href: `/${full}/work?state=all&q=${e}` },
  ];
  return (
    <nav aria-label="Search in" className="flex flex-wrap items-center gap-1 text-[12.5px]">
      {scopes.map((s) =>
        s.href ? (
          <Link key={s.label} href={s.href} className="inline-flex min-h-6 items-center rounded-md px-2.5 py-1 text-subtle transition hover:bg-fg/[0.06] hover:text-fg">
            {s.label}
          </Link>
        ) : (
          <span key={s.label} aria-current="page" className="inline-flex min-h-6 items-center rounded-md bg-panel-2 px-2.5 py-1 text-fg">
            {s.label}
          </span>
        ),
      )}
    </nav>
  );
}
