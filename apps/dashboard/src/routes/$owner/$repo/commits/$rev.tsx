import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { FileCode, GitBranch, GitCommitHorizontal, Tag, X } from "lucide-react";
import { Link } from "@/components/link";
import { KeysTarget } from "@/components/repo/finder";
import { blobHref, changesetHref, commitsHref } from "@/components/repo/paths";
import { MessageTitle } from "@/components/repo/message-text";
import { RefPicker } from "@/components/repo/ref-picker";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import type { HistoryPage } from "@/lib/code-api";
import { firstLine, shortGit, shortId } from "@/lib/code-names";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { ago, formatDate } from "@/lib/time";
import { commitsUrl, filtering, readFilter, type CommitFilter } from "@/lib/commit-filter";
import { input } from "@/components/ui";

/**
 * First-parent history of a ref, optionally of one path, newest first and grouped by day; filtered
 * by message, author and days (`lib/commit-filter.ts`).
 */
export const Route = createFileRoute("/$owner/$repo/commits/$rev")({
  // The filters as written (read with the page: `readFilter`); nothing here ships in every page.
  loaderDeps: ({ search }) => ({ path: search.path || undefined, cursor: search.cursor, at: search.at, author: search.author, q: search.q, since: search.since, until: search.until }),
  loader: async ({ context: { repo }, params: { rev }, deps: { path, cursor, at, ...asked } }) => {
    const [data, filters] = await Promise.all([import("@/lib/repo-data"), import("@/lib/commit-filter")]);
    // Past a followed rename, the page goes on under the file's older name (`at`), with the cursor.
    const from = cursor && typeof at === "string" && at ? at : path;
    const { page, now, limit, marks } = await data.commits(repo, rev, from, cursor, filters.readFilter(asked));
    return { page: or404(page), now, limit, marks };
  },
  head: ({ match, params: { rev } }) => {
    const path = match.search.path;
    return repoHead(match, path ? `History of ${path}` : `Commits on ${rev}`);
  },
  component: Commits,
  pendingComponent: () => <TableSkeleton rows={10} />,
});

function Commits() {
  const repo = Route.useRouteContext().repo.full_name;
  const { rev } = Route.useParams();
  const { path, cursor, at, ...asked } = Route.useLoaderDeps();
  // The name this page started under (past a followed rename, the older one), and each row's own.
  const from = cursor && typeof at === "string" && at ? at : path;
  const filter = readFilter(asked);
  const { page, now, limit, marks } = Route.useLoaderData();
  const navigate = useNavigate();
  const filtered = filtering(filter);

  const days: [string, HistoryPage["items"]][] = [];
  for (const c of page.items) {
    const day = formatDate(c.author.time);
    if (days.at(-1)?.[0] === day) days.at(-1)![1].push(c);
    else days.push([day, [c]]);
  }
  // The name the next page goes on with: a rename's older one, or (none new) this page's own.
  const more = (c: string) => commitsUrl(repo, rev, { path, ...filter, cursor: c, at: page.cursor_path ?? (from !== path ? from : undefined) });

  return (
    <div className="space-y-6">
      <KeysTarget rev={rev} permalink={page.items[0] ? commitsHref(repo, page.items[0].id, path) : null} />
      <div className="flex flex-wrap items-center gap-3">
        <RefPicker repo={repo} rev={rev} kind="commits" path={path} defaultBranch={Route.useRouteContext().repo.default_branch} />
        {path ? (
          <p className="flex min-w-0 items-center gap-2 text-[13px] text-muted">
            History of{" "}
            <Link href={blobHref(repo, rev, path)} className="truncate font-mono text-[12px] text-accent hover:underline">
              {path}
            </Link>
            <Link href={commitsUrl(repo, rev, filter)} className="text-subtle hover:text-fg" aria-label="Show all history">
              <X className="size-3.5" strokeWidth={1.5} />
            </Link>
          </p>
        ) : (
          <p className="text-[13px] text-muted">First-parent history — what landed, in order.</p>
        )}
      </div>
      <Filters key={JSON.stringify(filter)} filter={filter} onFilter={(f) => navigate({ href: commitsUrl(repo, rev, { path, ...f }) })} clear={filtered ? commitsUrl(repo, rev, { path }) : null} />

      {days.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-8 text-center text-[13px] text-subtle">
          {page.cursor ? "None of the 20,000 changesets read for this page match. Older goes on looking." : filtered || path ? "No changesets match." : "No changesets."}
        </p>
      ) : (
        days.map(([day, items]) => (
          <section key={day}>
            <h2 className="mb-2 flex items-center gap-2 text-[12px] text-subtle">
              <GitCommitHorizontal className="size-3.5" strokeWidth={1.5} /> {day}
            </h2>
            <ul className="overflow-hidden rounded-xl border border-line bg-panel">
              {items.map((c) => (
                <li key={c.id} className="flex items-center gap-4 border-b border-line px-4 py-3 last:border-0 hover:bg-panel-2/40">
                  <div className="min-w-0 flex-1">
                    <div className="flex min-w-0 items-center gap-2">
                      <MessageTitle text={firstLine(c.message) || "(no message)"} repo={repo} href={changesetHref(repo, c.id)} className="min-w-0 text-[13px] font-medium hover:text-accent" />
                      <Marks repo={repo} marks={marks[c.id]} />
                    </div>
                    <p className="mt-0.5 truncate text-[12px] text-subtle">
                      <span className="text-muted">{c.author.name}</span> committed {ago(c.author.time, now)}
                      {c.parents.length > 1 && " · merge"} · {c.files_changed} file{c.files_changed === 1 ? "" : "s"}
                      {path && (c.path ?? from) !== path && (
                        <>
                          {" · as "}
                          <span className="font-mono text-[11.5px] text-muted">{c.path ?? from}</span>
                        </>
                      )}
                    </p>
                  </div>
                  {/* A file's (or folder's) history: it as it was then (GitHub's "View file at this point"). */}
                  {path && (
                    <Link href={blobHref(repo, c.id, c.path ?? from ?? path)} aria-label={`${c.path ?? from} at ${shortId(c.id)}`} title="View it as it was here" className="grid size-6 shrink-0 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                      <FileCode className="size-3.5" strokeWidth={1.5} />
                    </Link>
                  )}
                  <div className="hidden shrink-0 text-right font-mono text-[11px] sm:block">
                    <Link href={changesetHref(repo, c.id)} className="block text-muted hover:text-fg">
                      {shortId(c.id)}
                    </Link>
                    {c.git_commit && <span className="text-subtle">git {shortGit(c.git_commit)}</span>}
                  </div>
                </li>
              ))}
            </ul>
          </section>
        ))
      )}

      {/* A short page that goes on: the API reads 20,000 changesets a page, and stopped there. */}
      {page.items.length > 0 && page.items.length < limit && page.cursor && (
        <p className="text-center text-[12px] text-subtle">Read 20,000 changesets for this page. Older goes on looking.</p>
      )}
      <div className="flex justify-center gap-2">
        {cursor && (
          <Link href={commitsUrl(repo, rev, { path, ...filter })} className="rounded-lg border border-line px-3 py-1.5 text-[12px] text-muted hover:border-line-2 hover:text-fg">
            Newest
          </Link>
        )}
        {page.cursor && (
          <Link href={more(page.cursor)} className="rounded-lg border border-line px-3 py-1.5 text-[12px] text-muted hover:border-line-2 hover:text-fg">
            Older →
          </Link>
        )}
      </div>
    </div>
  );
}

/** Search messages, an author, and a range of days; Enter or Filter applies them, Clear drops them. */
function Filters({ filter, onFilter, clear }: { filter: CommitFilter; onFilter: (f: CommitFilter) => void; clear: string | null }) {
  const field = `${input} h-8 min-w-0`;
  return (
    <form
      role="search"
      aria-label="Filter changesets"
      className="flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        onFilter(readFilter(Object.fromEntries(new FormData(e.currentTarget))));
      }}
    >
      <input name="q" defaultValue={filter.q} placeholder="Search messages" aria-label="Message holds" className={`${field} w-56 flex-1 sm:flex-none`} />
      <input name="author" defaultValue={filter.author} placeholder="Author" aria-label="Author's name or email holds" className={`${field} w-40`} />
      <label className="flex items-center gap-1.5 text-[12px] text-subtle">
        From
        <input type="date" name="since" defaultValue={filter.since} aria-label="From this day" className={`${field} w-36`} />
      </label>
      <label className="flex items-center gap-1.5 text-[12px] text-subtle">
        to
        <input type="date" name="until" defaultValue={filter.until} aria-label="To this day" className={`${field} w-36`} />
      </label>
      <button type="submit" className="h-8 rounded-lg border border-line px-3 text-[12px] text-muted transition hover:border-line-2 hover:text-fg">
        Filter
      </button>
      {clear && (
        <Link href={clear} className="text-[12px] text-subtle hover:text-fg">
          Clear
        </Link>
      )}
    </form>
  );
}

/** The branches and tags at a changeset (GitHub's labels on its commit list): three, then how many more. */
function Marks({ repo, marks }: { repo: string; marks?: { name: string; tag: boolean }[] }) {
  if (!marks?.length) return null;
  const shown = marks.slice(0, 3);
  return (
    <span className="flex shrink-0 items-center gap-1">
      {shown.map((m) => (
        <Link
          key={`${m.tag}:${m.name}`}
          href={commitsUrl(repo, m.tag ? `refs/tags/${m.name}` : m.name, {})}
          title={`${m.tag ? "Tag" : "Branch"} ${m.name}`}
          className="inline-flex max-w-40 items-center gap-1 rounded-md border border-line px-1.5 py-px font-mono text-[11px] text-muted transition-colors hover:border-line-2 hover:text-fg"
        >
          {m.tag ? <Tag className="size-3.5 shrink-0" strokeWidth={1.5} /> : <GitBranch className="size-3.5 shrink-0" strokeWidth={1.5} />}
          <span className="truncate">{m.name}</span>
        </Link>
      ))}
      {marks.length > 3 && <span className="text-[11px] text-subtle">+{marks.length - 3}</span>}
    </span>
  );
}
