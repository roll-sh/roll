import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { ArrowLeftRight, FileDown, GitCommitHorizontal, GitPullRequest } from "lucide-react";
import { useEffect, useState } from "react";
import { DiffViewer } from "@/components/code/diff";
import { Link } from "@/components/link";
import { changeHref, changesetHref, compareHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { btn, input } from "@/components/ui";
import { codeApi, type Change } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { authorName, firstLine, shortId } from "@/lib/code-names";
import { ago } from "@/lib/time";

/**
 * Two revisions compared (GitHub's `/compare/base...head`): the changesets on head since base, and
 * the files they change. Either side is a branch, a tag or a changeset; picked at the top.
 */
export const Route = createFileRoute("/$owner/$repo/compare/$")({
  loader: async ({ context: { repo }, params: { _splat = "" } }) => {
    const { compareSpec } = await import("@/components/repo/paths");
    // `/compare/feature` alone: feature against the default branch, as GitHub takes it.
    const lone = _splat.replace(/\.+$/, "");
    const spec = compareSpec(_splat) ?? (lone && lone !== repo.default_branch ? { base: repo.default_branch, head: lone } : null);
    if (!spec) return { base: repo.default_branch, head: lone, cmp: null, now: 0, problem: null, asked: false };
    const data = await import("@/lib/repo-data");
    return { ...spec, ...(await data.compare(repo, spec.base, spec.head)), asked: true };
  },
  head: ({ match, loaderData }) => repoHead(match, loaderData?.asked ? `${loaderData.base}...${loaderData.head}` : "Compare"),
  component: ComparePage,
  pendingComponent: () => <TableSkeleton />,
});

function ComparePage() {
  const repo = Route.useRouteContext().repo.full_name;
  const { base, head, cmp, now, problem, asked } = Route.useLoaderData();
  const navigate = useNavigate();
  const [from, setFrom] = useState(base);
  const [to, setTo] = useState(head);
  const [refs, setRefs] = useState<string[]>([]);
  useEffect(() => {
    setFrom(base);
    setTo(head);
  }, [base, head]);
  useEffect(() => {
    let live = true;
    codeApi.refs(repo).then(
      (rs) => live && setRefs([...new Set(rs.map((r) => r.name.replace(/^refs\/tags\//, "")).filter((n) => !n.startsWith("refs/")))]),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [repo]);
  // The head branch's open change, where it has one (pushing a branch opens one).
  const [change, setChange] = useState<Change | null>(null);
  useEffect(() => {
    setChange(null);
    if (!asked || !cmp) return;
    let live = true;
    codeApi.changes(repo, "open,queued,conflict").then(
      (cs) => live && setChange(cs.find((c) => c.branch === head) ?? null),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [repo, head, asked, cmp]);
  const go = (b: string, h: string) => b.trim() && h.trim() && void navigate({ href: compareHref(repo, b.trim(), h.trim()) });
  return (
    <div className="space-y-6">
      <h1 className="text-[20px] font-semibold tracking-[-0.04em]">Compare</h1>
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          go(from, to);
        }}
      >
        <label className="flex min-w-40 flex-1 flex-col gap-1 text-[12px] text-muted">
          Base
          <input className={`${input} font-mono`} value={from} onChange={(e) => setFrom(e.target.value)} list="compare-refs" spellCheck={false} />
        </label>
        <button type="button" aria-label="Swap base and head" title="Swap" onClick={() => go(to, from)} className="mb-1 grid size-7 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
          <ArrowLeftRight className="size-3.5" strokeWidth={1.5} />
        </button>
        <label className="flex min-w-40 flex-1 flex-col gap-1 text-[12px] text-muted">
          Head
          <input className={`${input} font-mono`} value={to} onChange={(e) => setTo(e.target.value)} list="compare-refs" spellCheck={false} autoFocus={!asked} />
        </label>
        <button type="submit" className={btn}>
          Compare
        </button>
        <datalist id="compare-refs">
          {refs.map((r) => (
            <option key={r} value={r} />
          ))}
        </datalist>
      </form>
      {!asked ? (
        <p className="text-[13px] text-muted">Pick a branch, tag or changeset on each side: what landed on the head since the base, and what it changes.</p>
      ) : !cmp ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-8 text-center text-[13px] text-muted">
          {problem && !/not found/i.test(problem) ? (
            problem
          ) : (
            <>
              <span className="font-mono">{base}</span> or <span className="font-mono">{head}</span> isn&apos;t a branch, tag or changeset of this repository.
            </>
          )}
        </p>
      ) : cmp.changesets.length === 0 && cmp.files.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-5 py-8 text-center text-[13px] text-muted">
          <span className="font-mono">{head}</span> has nothing <span className="font-mono">{base}</span> doesn&apos;t.{" "}
          <button type="button" onClick={() => go(head, base)} className="text-accent hover:underline">
            Compare the other way
          </button>
        </p>
      ) : (
        <>
          <p className="text-[13px] text-muted">
            {`${cmp.changesets.length.toLocaleString("en-US")}${cmp.changesets_truncated ? "+" : ""} changeset${cmp.changesets.length === 1 && !cmp.changesets_truncated ? "" : "s"} on `}
            <span className="font-mono text-fg">{head}</span>
            {cmp.merge_base ? (
              <>
                {" "}since it left <span className="font-mono text-fg">{base}</span>
                {cmp.merge_base !== cmp.base && (
                  <>
                    {" "}at{" "}
                    <Link href={changesetHref(repo, cmp.merge_base)} className="font-mono hover:text-fg">
                      {shortId(cmp.merge_base)}
                    </Link>
                  </>
                )}
                .
              </>
            ) : cmp.merge_base_missing === "too_far" ? (
              <>
                : too far from <span className="font-mono text-fg">{base}</span> to find where they split, so the files are compared with {base}&apos;s as they are now.
              </>
            ) : (
              <>
                {" "}and <span className="font-mono text-fg">{base}</span> share no history: the files are compared with {base}&apos;s.
              </>
            )}
            {!!cmp.behind && (
              <>
                {" "}
                <span className="font-mono text-fg">{base}</span> has {cmp.behind.toLocaleString("en-US")} changeset{cmp.behind === 1 ? "" : "s"} it doesn&apos;t.
              </>
            )}
          </p>
          <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
            {change && (
              <Link href={changeHref(repo, change.number)} className="inline-flex items-center gap-1.5 rounded-md border border-line px-2.5 py-1 text-muted hover:text-fg">
                <GitPullRequest className="size-3.5" strokeWidth={1.5} />
                Change #{change.number}: {change.title}
              </Link>
            )}
            <a href={codeApi.compareDiffUrl(repo, base, head)} rel="nofollow" className="inline-flex items-center gap-1.5 rounded-md border border-line px-2.5 py-1 text-muted hover:text-fg">
              <FileDown className="size-3.5" strokeWidth={1.5} />
              Diff
            </a>
          </div>
          {cmp.changesets.length > 0 && (
            <ul className="overflow-hidden rounded-xl border border-line bg-panel">
              {cmp.changesets.map((c) => (
                <li key={c.id} className="flex items-center gap-3 border-b border-line px-4 py-2.5 text-[13px] last:border-0">
                  <GitCommitHorizontal className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
                  <Link href={changesetHref(repo, c.id)} className="min-w-0 flex-1 truncate hover:text-accent">
                    {firstLine(c.message) || "(no message)"}
                  </Link>
                  <span className="hidden shrink-0 text-[12px] text-subtle sm:inline">
                    {authorName(c.author)} · {ago(c.author.time, now)}
                  </span>
                  <Link href={changesetHref(repo, c.id)} className="shrink-0 font-mono text-[11px] text-muted hover:text-fg">
                    {shortId(c.id)}
                  </Link>
                </li>
              ))}
            </ul>
          )}
          <DiffViewer lineLinks files={cmp.files} rest={() => import("@/lib/repo-data").then((d) => d.compareFiles(repo, cmp.base, cmp.head))} at={{ repo, rev: cmp.head, base: cmp.merge_base ?? cmp.base }} />
          {cmp.files_truncated && (
            <p className="text-[12px] text-subtle">
              {(cmp.files_total - cmp.files.length).toLocaleString("en-US")} more changed file{cmp.files_total - cmp.files.length === 1 ? "" : "s"} not shown: compare nearer revisions to see them.
            </p>
          )}
        </>
      )}
    </div>
  );
}
