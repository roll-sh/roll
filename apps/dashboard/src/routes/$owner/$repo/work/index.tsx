import { createFileRoute } from "@tanstack/react-router";
import { Bot, Milestone } from "lucide-react";
import { SourceBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { changeHref, milestonesHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import type { WorkItem } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { WORK_PAGE, type WorkTab } from "@/lib/repo-read";
import { ago } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";
import { lazy, Suspense } from "react";
import { input } from "@/components/ui";
import { Markdown } from "@/components/code/markdown";
import { namesViewer, sortIn } from "@/lib/change-query";
import { SortMenu } from "@/components/repo/sort-menu";

// The server filters each tab (`readWork`); these are its names.
const FILTERS = [
  { key: "active", label: "Active" },
  { key: "done", label: "Done" },
  { key: "closed", label: "Closed" },
  { key: "all", label: "All" },
] as const;

const stateLabel: Record<WorkItem["state"], string> = {
  open: "open",
  claimed: "in progress",
  review: "in review",
  done: "done",
  closed: "closed",
};

/** Work items (≈ issues): what agents pull, who holds what, and what it became. */
export const Route = createFileRoute("/$owner/$repo/work/")({
  // Each tab asks the server for its own states, a page `before` the last one's number, and `q`
  // is GitHub's search box (title words and qualifiers, lib/change-query.ts).
  loaderDeps: ({ search }) => {
    const s = search as { state?: string; before?: string | number; page?: string | number; q?: string };
    const before = Number(s.before);
    const page = Number(s.page);
    // The tabs' keys as literals: `FILTERS` here would put its labels in the route tree every page loads.
    const tab: WorkTab = (["done", "closed", "all"] as const).find((k) => k === s.state) ?? "active";
    return {
      tab,
      before: Number.isInteger(before) && before > 0 ? before : undefined,
      page: Number.isInteger(page) && page > 1 && page <= 1000 ? page : undefined,
      q: typeof s.q === "string" && s.q.trim() ? s.q.trim().slice(0, 200) : undefined,
    };
  },
  loader: async ({ context: { repo }, deps: { tab, before, page, q } }) => {
    const data = await import("@/lib/repo-data");
    return data.work(repo, tab, { before: sortIn(q) ? undefined : before, page, q });
  },
  // `@me` is the viewer, whom the server (reading anonymously) doesn't know: the browser loads it.
  ssr: ({ search }) => !(search.status === "success" && namesViewer((search.value as { q?: unknown }).q as string | undefined)),
  head: ({ match }) => repoHead(match, "Issues"),
  component: Work,
  pendingComponent: () => <TableSkeleton rows={8} />,
});

const WorkManage = lazy(() => import("@/components/repo/manage").then((m) => ({ default: m.WorkManage })));

/** Writers get the work board they act on (new work, claims, closing); everyone else reads the list. */
function Work() {
  const { repo } = Route.useRouteContext();
  const viewer = useViewer();
  if (!canChange(viewer, repo)) return <WorkList />;
  return (
    <Suspense fallback={<WorkList />}>
      <WorkManage repo={repo} />
    </Suspense>
  );
}

function WorkList() {
  const { full_name: repo, stats } = Route.useRouteContext().repo;
  const { tab, before, page, q } = Route.useLoaderDeps();
  const { items, capped, now } = Route.useLoaderData();
  // A `sort:` the person chose is the server's order and pages by number.
  const sorted = sortIn(q) !== null;
  const filter = FILTERS.find((f) => f.key === tab) ?? FILTERS[0];
  // Finished ones come newest first from the server; what's in flight in the board's order.
  const order: Record<WorkItem["state"], number> = { claimed: 0, review: 1, open: 2, done: 3, closed: 4 };
  const shown = tab === "active" && !sorted ? [...items].sort((a, b) => order[a.state] - order[b.state] || a.priority - b.priority || b.updated_at - a.updated_at) : items;
  const at = (to: { before?: number; page?: number; q?: string }) => {
    const search = to.q ?? q;
    return `?${new URLSearchParams({ ...(tab === "active" ? {} : { state: tab }), ...(search ? { q: search } : {}), ...(to.before ? { before: String(to.before) } : {}), ...(to.page ? { page: String(to.page) } : {}) })}`;
  };

  return (
    <div className="space-y-4">
      <nav className="flex flex-wrap items-center gap-1 text-[13px]" aria-label="Filter issues">
        {FILTERS.map((f) => {
          const on = f.key === filter.key;
          return (
            <Link
              key={f.key}
              href={`?${new URLSearchParams({ ...(f.key === "active" ? {} : { state: f.key }), ...(q ? { q } : {}) })}`}
              className={`rounded-lg px-2.5 py-1 transition ${on ? "bg-panel-2 text-fg" : "text-muted hover:text-fg"}`}
            >
              {f.label}{" "}
              {(f.key === "active" && !q ? stats.open_work : on && !before ? `${items.length}${capped ? "+" : ""}` : null) != null && (
                <span className="font-mono text-[11px] text-subtle tabular-nums">{f.key === "active" && !q ? stats.open_work : `${items.length}${capped ? "+" : ""}`}</span>
              )}
            </Link>
          );
        })}
        <Link href={milestonesHref(repo)} className="ml-auto inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-muted transition hover:text-fg">
          <Milestone className="size-3.5" strokeWidth={1.5} /> Milestones
        </Link>
      </nav>
      <form method="get" role="search" className="flex items-center gap-2">
        {tab !== "active" && <input type="hidden" name="state" value={tab} />}
        <input
          name="q"
          defaultValue={q ?? ""}
          key={q ?? ""}
          placeholder="Search, or author: assignee: label:"
          aria-label="Search issues"
          title="Words search titles. Narrow with author:name, assignee:name, no:assignee, milestone:number, no:milestone or label:name (quote one with spaces); @me is you."
          spellCheck={false}
          className={`${input} w-full max-w-sm`}
        />
        {(q || before || page) && (
          <Link href={q ? (tab === "active" ? "?" : `?state=${tab}`) : at({})} className="text-[12px] text-muted hover:text-fg">
            {q ? "Clear search" : "Newest"}
          </Link>
        )}
        <span className="ml-auto">
          <SortMenu q={q} href={(next) => at({ q: next || "" })} fallback="Board order" />
        </span>
      </form>
      {shown.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-12 text-center text-[13px] text-subtle">{q ? "No issues match." : "Nothing here."}</p>
      ) : (
        <ul className="overflow-hidden rounded-xl border border-line bg-panel">
          {shown.map((w) => {
            const left = w.lease_until != null ? w.lease_until - now : null;
            return (
              <li key={w.id} id={`w${w.number}`} className="scroll-mt-28 border-b border-line last:border-0">
                <details className="group">
                  <summary className="flex cursor-pointer list-none items-start gap-3 px-4 py-3 transition hover:bg-panel-2/40">
                    <span
                      className={`mt-0.5 w-6 shrink-0 font-mono text-[11px] ${w.priority === 0 ? "text-danger" : w.priority === 1 ? "text-fg" : "text-subtle"}`}
                    >
                      P{w.priority}
                    </span>
                    <div className="min-w-0 flex-1">
                      <p className="flex flex-wrap items-center gap-2 text-[14px] font-medium">
                        <Link href={`/${repo}/work/${w.number}`} className="min-w-0 outline-none hover:underline focus-visible:underline">
                          {w.title}
                        </Link>
                        {w.labels.map((l) =>
                          // A label with a `"` can't be written as a filter: it stays a chip.
                          l.includes('"') ? (
                            <span key={l} className="rounded-full border border-line px-2 py-px text-[11px] font-normal text-muted">
                              {l}
                            </span>
                          ) : (
                          <Link
                            key={l}
                            href={`?${new URLSearchParams({ ...(tab === "active" ? {} : { state: tab }), q: `label:${/\s/.test(l) ? `"${l}"` : l}` })}`}
                            title={`Issues labelled ${l}`}
                            className="rounded-full border border-line px-2 py-px text-[11px] font-normal text-muted transition hover:border-line-2 hover:text-fg"
                          >
                            {l}
                          </Link>
                          ),
                        )}
                        {!!w.blocked && w.state !== "done" && w.state !== "closed" && (
                          <span
                            title={w.blocked === 1 ? "Waits on an issue that isn't done" : `Waits on ${w.blocked} issues that aren't done`}
                            className="rounded-full border border-danger/40 px-2 py-px text-[11px] font-normal text-danger"
                          >
                            blocked
                          </span>
                        )}
                      </p>
                      <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 text-[12px] text-subtle">
                        <span className="font-mono">#{w.number}</span>· {w.state === "closed" && w.duplicate_of ? `duplicate of #${w.duplicate_of}` : stateLabel[w.state]} · opened {ago(w.created_at, now)}
                        {w.author && <> by {w.author.name}</>}
                        {w.state === "claimed" && w.claimed_by && (
                          <span className="inline-flex items-center gap-1 text-muted">
                            · <Bot className="size-3.5 text-accent" /> {w.claimed_by}
                            {left != null && left > 0 && <span className="text-subtle">(lease {Math.ceil(left / 60)}m)</span>}
                          </span>
                        )}
                      </p>
                    </div>
                    {w.source !== "native" && <SourceBadge source={w.source} url={w.github_url} />}
                  </summary>
                  <div className="space-y-3 border-t border-line bg-panel-2/30 px-4 py-4 pl-13">
                    {w.body.trim() ? (
                      <Markdown source={w.body} className="text-[13px] text-muted" />
                    ) : (
                      <p className="text-[12px] text-subtle">No description.</p>
                    )}
                    {w.changes.length > 0 && (
                      <p className="flex flex-wrap gap-2 font-mono text-[12px]">
                        {w.changes.map((id) => (
                          <Link key={id} href={changeHref(repo, id)} className="text-accent hover:underline">
                            {id}
                          </Link>
                        ))}
                      </p>
                    )}
                  </div>
                </details>
              </li>
            );
          })}
        </ul>
      )}
      {capped && shown.length > 0 && (
        <div className="flex items-center justify-between text-[12px] text-subtle">
          <span>{WORK_PAGE} a page.</span>
          <Link
            href={sorted ? at({ page: (page ?? 1) + 1 }) : at({ before: shown.reduce((m, w) => Math.min(m, w.number), Infinity) })}
            className="rounded-lg border border-line-2 px-2.5 py-1 text-[12.5px] text-fg hover:bg-fg/[0.04]"
          >
            {sorted ? "Next" : "Older"}
          </Link>
        </div>
      )}
    </div>
  );
}
