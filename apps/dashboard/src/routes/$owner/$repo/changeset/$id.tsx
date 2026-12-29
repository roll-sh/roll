import { createFileRoute } from "@tanstack/react-router";
import { DiffViewer } from "@/components/code/diff";
import { Link } from "@/components/link";
import { Author } from "@/components/repo/author";
import { CopyLine } from "@/components/repo/clone-box";
import { KeysTarget } from "@/components/repo/finder";
import { MessageText } from "@/components/repo/message-text";
import { changeHref, changesetHref, treeHref } from "@/components/repo/paths";
import { useCopy } from "@/components/ui";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { firstLine, shortGit, shortId } from "@/lib/code-names";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { ago, formatDateTime } from "@/lib/time";

/** One changeset: message, who and when, ids, parents and the diff against its first parent. */
export const Route = createFileRoute("/$owner/$repo/changeset/$id")({
  loader: async ({ context: { repo }, params: { id } }) => {
    const data = await import("@/lib/repo-data");
    const { cs, now } = await data.changeset(repo, id);
    return { cs: or404(cs), now };
  },
  head: ({ match, loaderData, params: { id } }) => {
    const cs = loaderData?.cs;
    return repoHead(match, cs ? `${firstLine(cs.message) || shortId(cs.id)} · ${shortId(cs.id)}` : shortId(id));
  },
  component: ChangesetView,
  pendingComponent: () => <TableSkeleton />,
});

function ChangesetView() {
  const repo = Route.useRouteContext().repo.full_name;
  const { cs, now } = Route.useLoaderData();
  const title = firstLine(cs.message) || "(no message)";
  const body = cs.message.slice(cs.message.indexOf("\n") + 1).trim();
  const hasBody = cs.message.includes("\n") && body.length > 0;
  const sameCommitter = cs.committer.name === cs.author.name && cs.committer.email === cs.author.email;
  const { copied, copy } = useCopy();
  return (
    <div className="space-y-8">
      <KeysTarget rev={cs.id} permalink={changesetHref(repo, cs.id)} />
      <header className="overflow-hidden rounded-xl border border-line bg-panel">
        <div className="px-6 py-5">
          <h1 className="text-[20px] leading-snug font-semibold tracking-[-0.035em]">
            <MessageText text={title} repo={repo} />
          </h1>
          {cs.change && (
            <p className="mt-1.5 text-[13px] text-muted">
              Landed from{" "}
              <Link href={changeHref(repo, cs.change.number)} className="text-accent hover:underline">
                #{cs.change.number} {cs.change.title}
              </Link>
            </p>
          )}
          {hasBody && (
            <pre className="mt-3 font-sans text-[13px] leading-relaxed whitespace-pre-wrap text-muted">
              <MessageText text={body} repo={repo} />
            </pre>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-6 gap-y-3 border-t border-line bg-panel-2/40 px-6 py-3 text-[12px]">
          <p className="text-muted">
            <Author by={cs.author} className="font-medium text-fg" /> authored{" "}
            <span title={formatDateTime(cs.author.time)}>{ago(cs.author.time, now)}</span>
            {!sameCommitter && (
              <>
                {" · "}
                <Author by={cs.committer} className="text-fg" /> landed {ago(cs.committer.time, now)}
              </>
            )}
          </p>
          <p className="font-mono text-[11px] text-subtle">
            {cs.parents.length === 0 ? (
              "root"
            ) : (
              <>
                {cs.parents.length > 1 ? "parents " : "parent "}
                {cs.parents.map((p, i) => (
                  <span key={p}>
                    {i > 0 && " + "}
                    <Link href={changesetHref(repo, p)} className="text-muted hover:text-fg">
                      {shortId(p)}
                    </Link>
                  </span>
                ))}
              </>
            )}
            {" · "}gen {cs.generation.toLocaleString("en-US")}
            {cs.git_commit && (
              <>
                {" · "}
                {/* The whole git id, for `git cherry-pick` or `revert` (the Copy beside is roll's). */}
                <button type="button" onClick={() => copy("git", cs.git_commit!)} title={`Copy ${cs.git_commit}`} className="text-muted hover:text-fg">
                  {copied === "git" ? "git id copied" : `git ${shortGit(cs.git_commit)}`}
                </button>
              </>
            )}
          </p>
          <div className="ml-auto flex items-center gap-2">
            <CopyLine text={cs.id} className="w-56" />
            <Link
              href={treeHref(repo, cs.id)}
              className="rounded-lg border border-line px-2.5 py-1.5 text-[12px] text-muted transition hover:border-line-2 hover:text-fg"
            >
              Browse files
            </Link>
          </div>
        </div>
      </header>
      <DiffViewer lineLinks files={cs.files} rest={() => import("@/lib/repo-data").then((d) => d.changesetFiles(repo, cs.id))} at={{ repo, rev: cs.id, base: cs.parents?.[0] }} />
    </div>
  );
}
