import { createFileRoute } from "@tanstack/react-router";
import { Search } from "lucide-react";
import { ChangeAuthor, ChangeStateIcon, ChecksSummary, changeOrigin, OriginBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { listFind, listRow } from "@/components/repo/list-look";
import { changeHref } from "@/components/repo/paths";
import { SortMenu } from "@/components/repo/sort-menu";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { sortChanges, type Change } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { reviewHeadline } from "@/lib/review";
import { CHANGES_PAGE } from "@/lib/repo-read";
import { ago } from "@/lib/time";
import { namesViewer } from "@/lib/names-viewer";
import { sortIn } from "@/lib/list-sort";
import { useViewer } from "@/lib/viewer";

const FILTERS = [
  { key: "open", label: "Open", match: (c: Change) => c.state === "open" || c.state === "queued" || c.state === "conflict" },
  { key: "landed", label: "Landed", match: (c: Change) => c.state === "landed" },
  { key: "closed", label: "Closed", match: (c: Change) => c.state === "closed" },
  { key: "all", label: "All", match: () => true },
] as const;

const QUICK = [
  { label: "Review requested", q: "review-requested:@me" },
  { label: "Yours", q: "author:@me" },
] as const;

/** Changes (≈ pull requests): what agents and people have proposed, and what landed. */
export const Route = createFileRoute("/$owner/$repo/changes/")({
  // Each tab asks the server for its own states (an older open one was missing past the newest 200).
  // A page is `before` the last one's number; `q` is GitHub's search box (title words and
  // qualifiers, lib/change-query.ts).
  loaderDeps: ({ search }) => {
    const s = search as { state?: string; before?: string | number; page?: string | number; q?: string };
    const before = Number(s.before);
    const page = Math.min(Number(s.page) | 0, 1000);
    return {
      tab: (FILTERS.find((f) => f.key === s.state) ?? FILTERS[0]).key,
      before: Number.isInteger(before) && before > 0 ? before : undefined,
      // A sorted list's pages are numbered (`before` follows only the newest-first order).
      page: page > 1 ? page : undefined,
      q: typeof s.q === "string" && s.q.trim() ? s.q.trim().slice(0, 200) : undefined,
    };
  },
  loader: async ({ context: { repo }, deps: { tab, before, page, q } }) => {
    const data = await import("@/lib/repo-data");
    return data.changes(repo, tab, { before, page, q });
  },
  // `@me` is the viewer, whom the server (reading anonymously) doesn't know: the browser loads it.
  ssr: ({ search }) => !(search.status === "success" && namesViewer((search.value as { q?: unknown }).q as string | undefined)),
  head: ({ match }) => repoHead(match, "Pull requests"),
  component: Changes,
  pendingComponent: () => <TableSkeleton rows={8} />,
});

function Changes() {
  const { full_name: repo, default_branch: main, stats } = Route.useRouteContext().repo;
  const { tab, before, page, q } = Route.useLoaderDeps();
  // The same tab and search, another page.
  const at = (to: { before?: number; page?: number; q?: string }) => {
    const p = new URLSearchParams();
    if (tab !== "open") p.set("state", tab);
    const search = to.q ?? q;
    if (search) p.set("q", search);
    if (to.before) p.set("before", String(to.before));
    if (to.page) p.set("page", String(to.page));
    return `?${p}`;
  };
  const { changes, capped, now } = Route.useLoaderData();
  const filter = FILTERS.find((f) => f.key === tab) ?? FILTERS[0];
  // A `sort:` the person chose is the server's order; otherwise what's in flight comes first.
  const sorted = sortIn(q) !== null;
  const shown = sorted ? changes.filter(filter.match) : sortChanges(changes.filter(filter.match));
  const viewer = useViewer();
  // GitHub's shortcuts beside the box, for someone signed in.
  const mine = viewer.status === "signed_in" ? QUICK : [];
  return (
    <div className="space-y-4">
      <nav className="flex flex-wrap items-center gap-1 text-[13px]" aria-label="Filter pull requests">
        {FILTERS.map((f) => {
          const on = f.key === filter.key;
          // Open's count is the repo's own; another tab's is what it shows, once it's open.
          const n = f.key === "open" && !q ? stats.open_changes : on && !before ? `${shown.length}${capped ? "+" : ""}` : null;
          return (
            <Link
              key={f.key}
              href={`?${new URLSearchParams({ ...(f.key === "open" ? {} : { state: f.key }), ...(q ? { q } : {}) })}`}
              className={`rounded-lg px-2.5 py-1.5 transition ${on ? "bg-fg/[0.07] text-fg" : "text-muted hover:text-fg"}`}
            >
              {f.label} {n !== null && <span className="text-[12px] text-subtle tabular-nums">{n}</span>}
            </Link>
          );
        })}
        {mine.map((m, i) => (
          <Link
            key={m.q}
            href={`?${new URLSearchParams({ ...(tab === "open" ? {} : { state: tab }), q: m.q })}`}
            aria-current={q === m.q ? "true" : undefined}
            className={`${i ? "" : "sm:ml-3 "}rounded-lg px-2.5 py-1.5 transition ${q === m.q ? "bg-fg/[0.07] text-fg" : "text-muted hover:text-fg"}`}
          >
            {m.label}
          </Link>
        ))}
        <form method="get" className="ml-auto flex items-center gap-2 max-sm:w-full" role="search">
          {tab !== "open" && <input type="hidden" name="state" value={tab} />}
          {(q || before || page) && (
            <Link href={q ? (tab === "open" ? "?" : `?state=${tab}`) : at({})} className="text-[12.5px] text-muted hover:text-fg">
              {q ? "Clear search" : "Newest"}
            </Link>
          )}
          <SortMenu q={q} href={(next) => at({ q: next || "" })} fallback="In flight first" />
          <label className="relative flex min-w-0 items-center max-sm:flex-1">
            <Search aria-hidden className="pointer-events-none absolute left-2.5 size-3.5 text-subtle" strokeWidth={1.5} />
            <input
              name="q"
              type="search"
              defaultValue={q ?? ""}
              key={q ?? ""}
              placeholder="Find a pull request"
              aria-label="Search pull requests"
              title="Words search titles. Narrow with author:name, label:name (quote one with spaces), review-requested:name, is:draft or -is:draft; @me is you."
              className={`${listFind} w-56 max-w-full pl-8 max-sm:w-full`}
            />
          </label>
        </form>
      </nav>
      {shown.length === 0 ? (
        <p className="px-5 py-[10vh] text-center text-[13.5px] text-muted">
          {q
            ? `No ${filter.key === "all" ? "" : `${filter.label.toLowerCase()} `}pull requests match.`
            : filter.key === "open"
              ? "Nothing is open. Every pull request has landed or was closed."
              : `No ${filter.label.toLowerCase()} pull requests.`}
        </p>
      ) : (
        <ul>
          {shown.map((c) => (
            <li key={c.id}>
              <Link href={changeHref(repo, c.number)} className={`${listRow} text-[12.5px] text-muted max-sm:py-2`}>
                <ChangeStateIcon state={c.state} />
                <span className="w-10 shrink-0 text-subtle tabular-nums max-sm:hidden">#{c.number}</span>
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-2 text-[13.5px] font-medium text-fg">
                    <span className="truncate" title={c.title}>
                      {c.title}
                    </span>
                    {changeOrigin(c) && <OriginBadge origin={changeOrigin(c)!} />}
                    {c.preview?.state === "running" && <span className="size-1.5 shrink-0 rounded-full bg-ok" title="Preview running" />}
                  </span>
                  <span className="mt-0.5 block truncate sm:hidden">
                    #{c.number} <ChangeAuthor change={c} />, {ago(c.updated_at, now)}
                  </span>
                </span>
                {c.conflict ? (
                  <span className="shrink-0 text-danger">{c.conflict.paths.length === 1 ? "1 file conflicts" : `${c.conflict.paths.length} files conflict`}</span>
                ) : (
                  c.review &&
                  c.state !== "landed" &&
                  c.state !== "closed" &&
                  c.review.state !== "pending" && <span className={`shrink-0 ${c.review.state === "changes_requested" ? "text-danger" : ""}`}>{reviewHeadline(c.review).label}</span>
                )}
                <span className="flex w-12 shrink-0 justify-end max-sm:hidden">
                  <ChecksSummary checks={c.checks} />
                </span>
                <span className="w-32 shrink-0 truncate max-md:hidden">
                  <ChangeAuthor change={c} />
                </span>
                <span title={`${c.state === "landed" ? "Landed" : "Updated"} ${ago(c.updated_at, now)}${c.revision > 1 ? `, revision ${c.revision}` : ""}`} className="w-14 shrink-0 text-right text-subtle max-sm:hidden">
                  {ago(c.updated_at, now)}
                </span>
              </Link>
            </li>
          ))}
        </ul>
      )}
      {tab === "open" && !q && (
        <p className="px-3 text-[12.5px] text-subtle">
          A branch you push opens its own: <span className="font-mono text-[12px]">roll push</span> or <span className="font-mono text-[12px]">git push</span>, from any branch but {main}.
        </p>
      )}
      {capped && shown.length > 0 && (
        <div className="flex items-center justify-between text-[12px] text-subtle">
          <span>{sorted ? `${CHANGES_PAGE} a page.` : `Newest first, ${CHANGES_PAGE} a page.`}</span>
          <Link
            href={sorted ? at({ page: (page ?? 1) + 1 }) : at({ before: shown.reduce((m, c) => Math.min(m, c.number), Infinity) })}
            className="rounded-lg border border-line-2 px-2.5 py-1 text-[12.5px] text-fg hover:bg-fg/[0.04]"
          >
            {sorted ? "Next" : "Older"}
          </Link>
        </div>
      )}
    </div>
  );
}
