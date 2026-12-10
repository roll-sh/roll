import { createFileRoute } from "@tanstack/react-router";
import { ChangeAuthor, ChangeStateIcon, ChecksSummary, changeOrigin, OriginBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { changeHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { sortChanges, type Change } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { reviewHeadline } from "@/lib/review";
import { CHANGES_PAGE } from "@/lib/repo-read";
import { ago } from "@/lib/time";

const FILTERS = [
  { key: "open", label: "Open", match: (c: Change) => c.state === "open" || c.state === "queued" || c.state === "conflict" },
  { key: "landed", label: "Landed", match: (c: Change) => c.state === "landed" },
  { key: "closed", label: "Closed", match: (c: Change) => c.state === "closed" },
  { key: "all", label: "All", match: () => true },
] as const;

/** Changes (≈ pull requests): what agents and people have proposed, and what landed. */
export const Route = createFileRoute("/$owner/$repo/changes/")({
  // Each tab asks the server for its own states (an older open one was missing past the newest 200).
  loaderDeps: ({ search }) => ({ tab: (FILTERS.find((f) => f.key === (search as { state?: string }).state) ?? FILTERS[0]).key }),
  loader: async ({ context: { repo }, deps: { tab } }) => {
    const data = await import("@/lib/repo-data");
    return data.changes(repo, tab);
  },
  head: ({ match }) => repoHead(match, "Pull requests"),
  component: Changes,
  pendingComponent: () => <TableSkeleton rows={8} />,
});

function Changes() {
  const { full_name: repo, default_branch: main, stats } = Route.useRouteContext().repo;
  const { tab } = Route.useLoaderDeps();
  const { changes, capped, now } = Route.useLoaderData();
  const filter = FILTERS.find((f) => f.key === tab) ?? FILTERS[0];
  const shown = sortChanges(changes.filter(filter.match));
  return (
    <div className="space-y-4">
      <nav className="flex flex-wrap items-center gap-1 text-[13px]" aria-label="Filter pull requests">
        {FILTERS.map((f) => {
          const on = f.key === filter.key;
          // Open's count is the repo's own; another tab's is what it shows, once it's open.
          const n = f.key === "open" ? stats.open_changes : on ? `${shown.length}${capped ? "+" : ""}` : null;
          return (
            <Link
              key={f.key}
              href={f.key === "open" ? "?" : `?state=${f.key}`}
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
      {capped && (
        <p className="text-[12px] text-subtle">
          The newest {CHANGES_PAGE} {filter.key === "all" ? "" : `${filter.label.toLowerCase()} `}pull requests. Open one by its number: <span className="font-mono">/changes/&lt;number&gt;</span>.
        </p>
      )}
      {shown.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-12 text-center text-[13px] text-subtle">
          {filter.key === "open" ? "Nothing in flight — every pull request has landed or closed." : `No ${filter.label.toLowerCase()} pull requests.`}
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
    </div>
  );
}
