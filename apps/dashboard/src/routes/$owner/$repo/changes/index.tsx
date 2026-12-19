import { createFileRoute } from "@tanstack/react-router";
import { ChangeAuthor, ChangeStateIcon, ChecksSummary, changeOrigin, OriginBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { changeHref } from "@/components/repo/paths";
import { SortMenu } from "@/components/repo/sort-menu";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { sortChanges, type Change } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { reviewHeadline } from "@/lib/review";
import { CHANGES_PAGE } from "@/lib/repo-read";
import { ago } from "@/lib/time";
import { namesViewer, sortIn } from "@/lib/change-query";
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
    const page = Number(s.page);
    return {
      tab: (FILTERS.find((f) => f.key === s.state) ?? FILTERS[0]).key,
      before: Number.isInteger(before) && before > 0 ? before : undefined,
      // A sorted list's pages are numbered (`before` follows only the newest-first order).
      page: Number.isInteger(page) && page > 1 && page <= 1000 ? page : undefined,
      q: typeof s.q === "string" && s.q.trim() ? s.q.trim().slice(0, 200) : undefined,
    };
  },
  loader: async ({ context: { repo }, deps: { tab, before, page, q } }) => {
    const data = await import("@/lib/repo-data");
    return data.changes(repo, tab, { before: sortIn(q) ? undefined : before, page, q });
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
              className={`rounded-lg px-2.5 py-1 transition ${on ? "bg-panel-2 text-fg" : "text-muted hover:text-fg"}`}
            >
              {f.label} {n !== null && <span className="font-mono text-[11px] text-subtle tabular-nums">{n}</span>}
            </Link>
          );
        })}
        <p className="ml-auto text-[12px] text-subtle">
          Push any branch but <span className="font-mono">{main}</span> to open a pull request: <span className="font-mono">roll push</span> or <span className="font-mono">git push</span>.
        </p>
      </nav>
      <form method="get" className="flex flex-wrap items-center gap-2" role="search">
        {tab !== "open" && <input type="hidden" name="state" value={tab} />}
        <input
          name="q"
          defaultValue={q ?? ""}
          key={q ?? ""}
          placeholder="Search, or author: label: is:draft"
          aria-label="Search pull requests"
          title="Words search titles. Narrow with author:name, label:name (quote one with spaces), review-requested:name, is:draft or -is:draft; @me is you."
          className="h-8 w-[min(320px,100%)] rounded-lg border border-line-2 bg-panel px-2.5 text-[13px] text-fg placeholder:text-subtle outline-none focus:border-accent/60"
        />
        {(q || before || page) && (
          <Link href={q ? (tab === "open" ? "?" : `?state=${tab}`) : at({})} className="text-[12px] text-muted hover:text-fg">
            {q ? "Clear search" : "Newest"}
          </Link>
        )}
        {mine.map((m) => (
          <Link
            key={m.q}
            href={`?${new URLSearchParams({ ...(tab === "open" ? {} : { state: tab }), q: m.q })}`}
            aria-current={q === m.q ? "true" : undefined}
            className={`rounded-lg px-2 py-1 text-[12px] transition ${q === m.q ? "bg-panel-2 text-fg" : "text-muted hover:text-fg"}`}
          >
            {m.label}
          </Link>
        ))}
        <span className="ml-auto">
          <SortMenu q={q} href={(next) => at({ q: next || "" })} fallback="In flight first" />
        </span>
      </form>
      {shown.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-12 text-center text-[13px] text-subtle">
          {q
            ? `No ${filter.key === "all" ? "" : `${filter.label.toLowerCase()} `}pull requests match.`
            : filter.key === "open"
              ? "Nothing in flight — every pull request has landed or closed."
              : `No ${filter.label.toLowerCase()} pull requests.`}
        </p>
      ) : (
        <ul className="overflow-hidden rounded-xl border border-line bg-panel">
          {shown.map((c) => (
            <li key={c.id} className="border-b border-line last:border-0">
              <Link href={changeHref(repo, c.number)} className="flex items-start gap-3 px-4 py-3 transition hover:bg-panel-2/40">
                <span className="mt-0.5">
                  <ChangeStateIcon state={c.state} />
                </span>
                <div className="min-w-0 flex-1">
                  <p className="flex items-center gap-2 text-[14px] font-medium">
                    <span className="truncate">{c.title}</span>
                    {changeOrigin(c) && <OriginBadge origin={changeOrigin(c)!} />}
                  </p>
                  <p className="mt-0.5 truncate text-[12px] text-subtle">
                    <span className="font-mono">#{c.number}</span> · <ChangeAuthor change={c} /> · {c.state === "landed" ? "landed" : "updated"}{" "}
                    {ago(c.updated_at, now)}
                    {c.revision > 1 && ` · rev ${c.revision}`}
                    {c.conflict && <span className="text-danger"> · {c.conflict.paths.length} conflicting</span>}
                    {c.review && c.state !== "landed" && c.state !== "closed" && c.review.state !== "pending" && (
                      <span className={c.review.state === "changes_requested" ? "text-danger" : "text-ok"}>
                        {" "}
                        · {reviewHeadline(c.review).label.toLowerCase()}
                      </span>
                    )}
                  </p>
                </div>
                <span className="hidden shrink-0 pt-1 sm:block">
                  <ChecksSummary checks={c.checks} />
                </span>
                {c.preview?.state === "running" && (
                  <span className="mt-2 inline-block size-1.5 shrink-0 rounded-full bg-ok" title="Preview running" />
                )}
              </Link>
            </li>
          ))}
        </ul>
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
