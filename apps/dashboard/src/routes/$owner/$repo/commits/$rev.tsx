import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { CalendarDays, FileCode, GitBranch, Tag, X } from "lucide-react";
import { useRef, useState } from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Link } from "@/components/link";
import { Author } from "@/components/repo/author";
import { Portrait } from "@/components/repo/avatar";
import { KeysTarget } from "@/components/repo/finder";
import { listFind, listHead, listRow } from "@/components/repo/list-look";
import { blobHref, changesetHref, commitsHref } from "@/components/repo/paths";
import { MessageTitle } from "@/components/repo/message-text";
import { RefPicker } from "@/components/repo/ref-picker";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import type { HistoryPage } from "@/lib/code-api";
import { authorName, firstLine, shortGit, shortId } from "@/lib/code-names";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { ago, formatDate } from "@/lib/time";
import { commitsUrl, filtering, readFilter, type CommitFilter } from "@/lib/commit-filter";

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
    const { page, now, limit, marks, busy } = await data.commits(repo, rev, from, cursor, filters.readFilter(asked));
    return { page: or404(page), now, limit, marks, busy };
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
  const { page, now, limit, marks, busy } = Route.useLoaderData();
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
        ) : null}
      <Filters key={JSON.stringify(filter)} filter={filter} onFilter={(f) => navigate({ href: commitsUrl(repo, rev, { path, ...f }) })} clear={filtered ? commitsUrl(repo, rev, { path }) : null} />
      </div>

      {days.length === 0 ? (
        <p className="px-5 py-[10vh] text-center text-[13.5px] text-muted">
          {busy ? busy : page.cursor ? "None of the 20,000 changesets read for this page match. Older goes on looking." : filtered || path ? "No changesets match." : "No changesets."}
        </p>
      ) : (
        days.map(([day, items]) => (
          <section key={day}>
            <h2 className={listHead}>{day}</h2>
            <ul className="py-1">
              {items.map((c) => (
                <li key={c.id} className={`${listRow} text-[12.5px] text-muted max-sm:py-2`}>
                  <span title={c.author.name} className="flex">
                    <Portrait name={authorName(c.author)} size={20} />
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex min-w-0 items-center gap-2 max-sm:flex-wrap max-sm:gap-y-1">
                      <MessageTitle text={firstLine(c.message) || "(no message)"} repo={repo} href={changesetHref(repo, c.id)} className="min-w-0 max-w-full text-[13.5px] font-medium text-fg [&_a]:text-inherit [&_a]:hover:underline" />
                      <Marks repo={repo} marks={marks[c.id]} />
                    </div>
                    {path && (c.path ?? from) !== path && (
                      <p className="truncate">
                        as <span className="font-mono text-[12px]">{c.path ?? from}</span>
                      </p>
                    )}
                    <p className="mt-0.5 truncate sm:hidden">
                      {authorName(c.author)}, {ago(c.author.time, now)}
                    </p>
                  </div>
                  <Author by={c.author} className="w-24 shrink-0 truncate max-md:hidden" />
                  <span className="w-28 shrink-0 text-right tabular-nums max-md:hidden">
                    {c.parents.length > 1 && "merge, "}
                    {c.files_changed} file{c.files_changed === 1 ? "" : "s"}
                  </span>
                  {/* A file's (or folder's) history: it as it was then (GitHub's "View file at this point"). */}
                  {path && (
                    <Link href={blobHref(repo, c.id, c.path ?? from ?? path)} aria-label={`${c.path ?? from} at ${shortId(c.id)}`} title="View it as it was here" className="grid size-6 shrink-0 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                      <FileCode className="size-3.5" strokeWidth={1.5} />
                    </Link>
                  )}
                  <Link href={changesetHref(repo, c.id)} title={shortId(c.id)} className="w-16 shrink-0 text-right font-mono text-[12px] text-subtle hover:text-fg max-sm:hidden">
                    {c.git_commit ? shortGit(c.git_commit) : shortId(c.id)}
                  </Link>
                  <span className="w-14 shrink-0 text-right text-subtle max-sm:hidden">{ago(c.author.time, now)}</span>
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

const day = (d: string) => new Date(`${d}T12:00:00`).toLocaleDateString("en-US", { day: "numeric", month: "short" });

/** Search messages, an author, and a range of days; Enter applies them, Clear drops them. */
function Filters({ filter, onFilter, clear }: { filter: CommitFilter; onFilter: (f: CommitFilter) => void; clear: string | null }) {
  const [since, setSince] = useState(filter.since ?? "");
  const [until, setUntil] = useState(filter.until ?? "");
  const form = useRef<HTMLFormElement>(null);
  const days = since && until ? `${day(since)} to ${day(until)}` : since ? `Since ${day(since)}` : until ? `Until ${day(until)}` : "Any day";
  return (
    <form
      ref={form}
      role="search"
      aria-label="Filter commits"
      className="ml-auto flex flex-wrap items-center gap-2 max-sm:w-full"
      onSubmit={(e) => {
        e.preventDefault();
        onFilter(readFilter(Object.fromEntries(new FormData(e.currentTarget))));
      }}
    >
      {clear && (
        <Link href={clear} className="text-[12.5px] text-muted hover:text-fg">
          Clear
        </Link>
      )}
      <input type="hidden" name="since" value={since} />
      <input type="hidden" name="until" value={until} />
      <Popover onOpenChange={(open) => !open && (since !== (filter.since ?? "") || until !== (filter.until ?? "")) && form.current?.requestSubmit()}>
        <PopoverTrigger className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[13px] text-muted outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg data-popup-open:bg-fg/[0.06]">
          <CalendarDays className="size-3.5" strokeWidth={1.5} /> {days}
        </PopoverTrigger>
        <PopoverPopup align="end" className="p-3">
          <div className="grid gap-3 text-[12.5px] text-muted">
            <label className="flex items-center justify-between gap-4">
              From
              <input type="date" value={since} onChange={(e) => setSince(e.target.value)} aria-label="From this day" className={listFind} />
            </label>
            <label className="flex items-center justify-between gap-4">
              To
              <input type="date" value={until} onChange={(e) => setUntil(e.target.value)} aria-label="To this day" className={listFind} />
            </label>
          </div>
        </PopoverPopup>
      </Popover>
      <input name="author" defaultValue={filter.author} placeholder="Author" aria-label="Author's name or email holds" className={`${listFind} w-32 max-sm:min-w-0 max-sm:flex-1`} />
      <input name="q" type="search" defaultValue={filter.q} placeholder="Find a commit" aria-label="Message holds" className={`${listFind} w-56 max-w-full max-sm:w-full`} />
      {/* Enter in either applies them. */}
      <button type="submit" className="sr-only">
        Filter
      </button>
    </form>
  );
}

/** The branches and tags at a changeset (GitHub's labels on its commit list): three, then how many more. */
function Marks({ repo, marks }: { repo: string; marks?: { name: string; tag: boolean }[] }) {
  if (!marks?.length) return null;
  const shown = marks.slice(0, 3);
  return (
    <span className="flex min-w-0 shrink-0 items-center gap-1 max-sm:max-w-full max-sm:shrink">
      {shown.map((m) => (
        <Link
          key={`${m.tag}:${m.name}`}
          href={commitsUrl(repo, m.tag ? `refs/tags/${m.name}` : m.name, {})}
          title={`${m.tag ? "Tag" : "Branch"} ${m.name}`}
          className="inline-flex min-w-0 max-w-40 items-center gap-1 rounded-md border border-line px-1.5 py-px font-mono text-[11px] text-muted transition-colors hover:border-line-2 hover:text-fg"
        >
          {m.tag ? <Tag className="size-3.5 shrink-0" strokeWidth={1.5} /> : <GitBranch className="size-3.5 shrink-0" strokeWidth={1.5} />}
          <span className="truncate">{m.name}</span>
        </Link>
      ))}
      {marks.length > 3 && <span className="text-[11px] text-subtle">+{marks.length - 3}</span>}
    </span>
  );
}
