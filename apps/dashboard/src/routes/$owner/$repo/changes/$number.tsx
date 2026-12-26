import { createFileRoute, notFound, redirect } from "@tanstack/react-router";
import { Database, ExternalLink, GitMergeConflict, MemoryStick } from "lucide-react";
import { ChangeChecks } from "@/components/code/ci-runs";
import { Markdown } from "@/components/code/markdown";
import { DiffViewer } from "@/components/code/diff";
import { LinkedIssue } from "@/components/code/linked-issue";
import { DiffParts, showRevision, Truncated, useChangeHistory, usePart, usePick, useRevisions } from "@/components/code/revisions";
import { timelineItems } from "@/components/code/timeline";
import { changeEvents } from "@/lib/change-timeline";
import { Connecting } from "@/components/loading";
import { ReviewStatusView, ReviewTimeline } from "@/components/code/review";
import { SearchForm } from "@/components/code/search";
import { BlockerList, ChangeAuthor, ChangeStateBadge, changeOrigin, CheckIcon, ChecksSummary, OriginLink, QueuePill } from "@/components/code/shared";
import { RepoConversation } from "@/components/bots/comments";
import { Link } from "@/components/link";
import { KeysTarget } from "@/components/repo/finder";
import { changeHref, changesetHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import type { Change, ReviewStatus } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { checkRows, type CheckRow } from "@/lib/ci";
import { revisionSpan } from "@/lib/revisions";
import { excerpt, repoHead } from "@/lib/code-meta";
import { ago } from "@/lib/time";
import { useViewer } from "@/lib/viewer";
import { lazy, Suspense, useMemo } from "react";

/**
 * One change: description, the diff with its review threads, reviews, checks and preview, read by
 * anyone. Someone signed in gets the same page to work in (review, land, queue), once the browser
 * knows them; the read-only page stays on screen until it's ready.
 */
export const Route = createFileRoute("/$owner/$repo/changes/$number")({
  loader: async ({ context: { repo }, params }) => {
    const data = await import("@/lib/repo-data");
    const c = await data.change(repo, params.number);
    if (c) return c;
    // A repo's issues and pull requests share its numbers: #N that's an issue opens the issue
    // (GitHub sends /pull/N to /issues/N and back), so a `#N` link needs no kind.
    const n = Number(params.number);
    if (Number.isSafeInteger(n) && n > 0 && (await data.workItem(repo, n)).item) throw redirect({ to: "/$owner/$repo/work/$number", params, statusCode: 308 });
    throw notFound();
  },
  head: ({ match, loaderData, params: { number } }) => {
    const c = loaderData?.c;
    return repoHead(match, c ? `${c.title} · #${c.number}` : `Pull request ${number}`, { description: c && excerpt(c.body), card: `changes/${number}` });
  },
  component: ChangePage,
  pendingComponent: () => <TableSkeleton />,
});

const ChangeManage = lazy(() => import("@/components/repo/change-manage"));
// A preview's panel (its flows, checks and endpoints) loads with a pull request that has one.
const PreviewEnvironmentView = lazy(() => import("@/components/code/preview-environment").then((m) => ({ default: m.PreviewEnvironmentView })));
const TeardownFailed = lazy(() => import("@/components/code/preview-environment").then((m) => ({ default: m.TeardownFailed })));

function ChangePage() {
  const repo = Route.useRouteContext().repo.full_name;
  const { number } = Route.useParams();
  const viewer = useViewer();
  if (viewer.status !== "signed_in") return <ChangeView />;
  return (
    <Suspense fallback={<ChangeView />}>
      <ChangeManage repo={repo} number={number} loading={<ChangeView />} />
    </Suspense>
  );
}

function ChangeView() {
  const repoRecord = Route.useRouteContext().repo;
  const repo = repoRecord.full_name;
  const { c, diff, reviews, threads, status, statuses, now } = Route.useLoaderData();
  const checks = checkRows(c.checks, statuses?.statuses);
  // A revision picked, or a range of them: what those pushes changed (the threads only on a part
  // that ends at the head, their lines being the head's).
  const { revisions, more } = useRevisions(c.id, c.revision);
  // Kept in the address; another pull request starts where its address says.
  const [pick, setPick, pickWaiting] = usePick(c.id, c.revision);
  const span = pick ? revisionSpan(revisions, pick) : null;
  const part = usePart(repo, span?.from, span?.to);
  const partThreads = useMemo(() => {
    const paths = new Set((part.diff?.files ?? []).map((f) => f.path));
    return threads?.filter((t) => t.side === "new" && paths.has(t.path));
  }, [threads, part.diff]);
  const history = useChangeHistory(c.id, c.updated_at);
  const events = useMemo(() => timelineItems(changeEvents(c, revisions, reviews, history), repo, (n) => showRevision(setPick, n)), [c, revisions, reviews, repo, history]);
  return (
    <div className="space-y-8">
      <KeysTarget rev={c.head} permalink={changeHref(repo, c.number)} />
      <header>
        <h1 className="text-[24px] leading-tight font-semibold tracking-[-0.04em]">
          {c.title} <span className="font-normal text-subtle">#{c.number}</span>
        </h1>
        <div className="mt-3 flex flex-wrap items-center gap-x-2 gap-y-1 text-[13px] text-muted">
          <ChangeStateBadge state={c.state} />
          {c.queue && (c.state === "queued" || c.queue.state === "ejected") && <QueuePill queue={c.queue} />}
          {c.draft && <span className="rounded-full border border-line px-2 py-0.5 text-[12px] text-subtle">draft</span>}
          <ChangeAuthor change={c} className="text-fg" />
          <span>
            opened {ago(c.created_at, now)}
            {c.revision > 1 && ` · revision ${c.revision}`}
          </span>
          {/* The branch it came from and where it lands (GitHub's: its merge request's base branch when
              that isn't the default one), its changesets on hover; a change made through the API has no
              branch, so its changesets. */}
          <span className="font-mono text-[11px] text-subtle" title={`${shortId(c.base)} → ${shortId(c.head)}`}>
            {c.branch || c.base_branch ? `${c.branch ?? shortId(c.head)} → ${c.base_branch ?? repoRecord.default_branch}` : `${shortId(c.base)} → ${shortId(c.head)}`}
          </span>
          {changeOrigin(c) && <OriginLink origin={changeOrigin(c)!} className="text-[12px]" iconClassName="size-3" />}
        </div>
      </header>

      {c.state === "landed" && c.landed_as && (
        <p className="rounded-lg border border-line bg-panel px-4 py-3 text-[13px] text-muted">
          Landed as{" "}
          <Link href={changesetHref(repo, c.landed_as)} className="font-mono text-fg hover:text-accent">
            {shortId(c.landed_as)}
          </Link>
          .
        </p>
      )}
      {c.conflict && c.state !== "landed" && (
        <div className="rounded-lg border border-danger/40 bg-danger/5 px-4 py-3 text-[13px]">
          <p className="flex items-center gap-2 text-danger">
            <GitMergeConflict className="size-4" /> {c.conflict.paths.length} file{c.conflict.paths.length === 1 ? "" : "s"} changed
            on the default branch since this pull request&apos;s base and couldn&apos;t merge cleanly.
          </p>
          <ul className="mt-2 space-y-0.5 font-mono text-[12px] text-muted">
            {c.conflict.paths.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        </div>
      )}

      <div className="grid gap-10 lg:grid-cols-[minmax(0,1fr)_17rem]">
        <div className="min-w-0 space-y-8">
          {c.body.trim() && (
            <section className="rounded-xl border border-line bg-panel px-6 py-5">
              <Markdown source={c.body} className="text-[14px]" repo={c.repo} />
            </section>
          )}
          <RepoConversation repo={repoRecord} kind="change" id={c.id} events={events} />
          {diff ? (
            <div>
              <DiffParts revisions={revisions} more={more} pick={pick} onPick={setPick} baseMoved={!!span?.baseMoved} defaultBranch={repoRecord.default_branch} />
              {span ? (
                part.error ? (
                  <p className="text-[13px] text-danger">{part.error}</p>
                ) : part.diff ? (
                  <DiffViewer lineLinks files={part.diff.files} review={span.to === c.head && partThreads ? { threads: partThreads } : undefined} viewedScope={`${c.id}:${span.from}..${span.to}`} at={{ repo, rev: part.diff.head, base: part.diff.base }} />
                ) : (
                  <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading the revisions…" /></div>
                )
              ) : (
                <DiffViewer lineLinks followLinks={!pickWaiting && !pick} files={diff.files} rest={() => import("@/lib/repo-data").then((d) => d.compareFiles(repo, diff.base, diff.head))} review={threads ? { threads } : undefined} viewedScope={c.id} at={{ repo, rev: diff.head, base: diff.merge_base ?? diff.base }} />
              )}
              <Truncated diff={span ? part.diff : diff} />
            </div>
          ) : (
            <p className="text-[13px] text-subtle">The diff isn&apos;t available.</p>
          )}
          {reviews && reviews.length > 0 && (
            <section>
              <h2 className="mb-4 text-[15px] font-semibold tracking-[-0.02em]">Reviews</h2>
              <ReviewTimeline reviews={reviews} status={status} threads={threads ?? []} previewId={c.preview?.environment?.id} />
            </section>
          )}
        </div>
        <Aside repo={repo} change={c} status={status} checks={checks} />
      </div>
    </div>
  );
}

function Aside({ repo, change: c, status, checks }: { repo: string; change: Change; status: ReviewStatus | null; checks: CheckRow[] }) {
  const p = c.preview;
  const blockers = c.state === "landed" || c.state === "closed" ? [] : (c.blockers ?? []);
  const ejected =
    c.state === "open" && c.queue?.state === "ejected" ? { reason: c.queue.error?.trim() ?? "", output: c.queue.output?.trim() ?? "" } : null;
  return (
    // In view all the way down a long diff, scrolling on its own when taller than the window.
    <aside className="min-w-0 space-y-8 text-[13px] lg:sticky lg:top-6 lg:max-h-[calc(100svh-3rem)] lg:self-start lg:overflow-y-auto lg:overscroll-contain">
      {(c.review || status) && (
        <section>
          <h2 className="text-[13px] font-semibold">Review</h2>
          <div className="mt-2">
            <ReviewStatusView repo={c.repo} summary={c.review} status={status} ended={c.state === "landed" || c.state === "closed" ? c.state : undefined} />
          </div>
        </section>
      )}
      {blockers.length > 0 && (
        <section>
          <h2 className="text-[13px] font-semibold">Before it can land</h2>
          <div className="mt-2">
            <BlockerList blockers={blockers} />
          </div>
        </section>
      )}
      {ejected?.reason && (
        <section>
          <h2 className="text-[13px] font-semibold">Merge queue</h2>
          <p className="mt-2 text-[12px] text-danger">Ejected: {ejected.reason}</p>
          {ejected.output && (
            <pre className="mt-2 max-h-48 overflow-auto rounded-lg border border-line bg-panel px-3 py-2 font-mono text-[11px] leading-5 whitespace-pre-wrap text-muted">
              {ejected.output}
            </pre>
          )}
        </section>
      )}
      <section>
        <h2 className="flex items-center justify-between text-[13px] font-semibold">
          Checks <ChecksSummary checks={c.checks} />
        </h2>
        {checks.length === 0 && <p className="mt-2 text-[12px] text-subtle">No checks reported.</p>}
        <div className="mt-2">
          <ChangeChecks change={c} rows={checks} writer={false} />
        </div>
      </section>
      {c.state !== "landed" && c.state !== "closed" && (
        <section>
          <h2 className="text-[13px] font-semibold">Search this pull request</h2>
          <div className="mt-2">
            <SearchForm initial={{}} action={`/${repo}/search`} rev={c.head} placeholder="Search this pull request…" slashKey={false} />
          </div>
        </section>
      )}
      <section>
        <h2 className="text-[13px] font-semibold">Preview</h2>
        {!p && c.preview_teardown ? (
          <div className="mt-2">
            <Suspense fallback={<p className="text-[12px] text-subtle">Loading what its teardown said…</p>}>
              <TeardownFailed said={c.preview_teardown} />
            </Suspense>
          </div>
        ) : !p ? (
          <p className="mt-2 text-[12px] text-subtle">No preview for this pull request.</p>
        ) : p.environment ? (
          <div className="mt-2">
            <Suspense fallback={<p className="text-[12px] text-subtle">Loading the preview…</p>}>
              <PreviewEnvironmentView env={p.environment} compact />
            </Suspense>
          </div>
        ) : (
          <div className="mt-2 space-y-2">
            <p className="flex items-center gap-2 text-[12px] text-muted">
              <span
                className={`inline-block size-1.5 rounded-full ${
                  p.state === "running" ? "bg-ok" : p.state === "failed" ? "bg-danger" : p.state === "creating" ? "bg-accent" : "border border-line-2"
                }`}
              />
              {p.state === "sleeping" ? "scaled to zero" : p.state}
            </p>
            {p.url && (
              <a href={p.url} target="_blank" rel="noreferrer" className="flex items-center gap-1.5 truncate font-mono text-[12px] text-accent hover:underline">
                {p.url.replace(/^https?:\/\//, "")} <ExternalLink className="size-3.5 shrink-0" />
              </a>
            )}
            {p.postgres && (
              <p className="flex items-center gap-2 text-[12px] text-subtle">
                <Database className="size-3.5" /> Postgres branch <span className="font-mono">{p.postgres.branch_id}</span>
              </p>
            )}
            {p.redis && (
              <p className="flex items-center gap-2 text-[12px] text-subtle">
                <MemoryStick className="size-3.5" /> Redis branch <span className="font-mono">{p.redis.db_id}</span>
              </p>
            )}
            {p.error && <p className="text-[12px] text-danger">{p.error}</p>}
          </div>
        )}
      </section>
      {c.work_item && (
        <section>
          <h2 className="text-[13px] font-semibold">Issue</h2>
          <p className="mt-2 min-w-0">
            <LinkedIssue id={c.work_item} repo={c.repo} />
          </p>
        </section>
      )}
    </aside>
  );
}
