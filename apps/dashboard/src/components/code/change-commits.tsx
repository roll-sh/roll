import { ChevronDown, GitCommitHorizontal } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { changesetHref } from "@/components/repo/paths";
import type { Compare } from "@/lib/code-api";
import { authorName, shortId } from "@/lib/code-names";
import { ago } from "../ui";

/** A pull request's commits one by one (GitHub's Commits tab): oldest first, each one's subject,
 *  author and id, a link to the commit with its own diff. Folded under its count; open at once for
 *  a pull request of a few. */
export function ChangeCommits({ repo, diff }: { repo: string; diff: Compare }) {
  const commits = [...diff.changesets].reverse();
  const [open, setOpen] = useState(commits.length > 1 && commits.length <= 3);
  if (commits.length === 0) return null;
  return (
    <section aria-label="Commits" className="rounded-xl border border-line bg-panel">
      <h2>
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
          className="flex w-full items-center gap-2 px-4 py-2.5 text-left text-[13px] font-medium transition-colors hover:bg-fg/[0.03]"
        >
          <ChevronDown className={`size-3.5 text-subtle transition-transform duration-150 motion-reduce:transition-none ${open ? "" : "-rotate-90"}`} strokeWidth={1.5} />
          <GitCommitHorizontal className="size-3.5 text-subtle" strokeWidth={1.5} />
          <span className="font-mono">{commits.length}</span>
          {diff.changesets_truncated ? "+" : ""} {commits.length === 1 ? "commit" : "commits"}
        </button>
      </h2>
      {open && (
        <ol className="border-t border-line">
          {commits.map((cs) => {
            const subject = cs.message.split("\n")[0].trim() || "(no message)";
            return (
              <li key={cs.id} className="border-b border-line last:border-0">
                <Link href={changesetHref(repo, cs.id)} className="group flex min-w-0 items-center gap-3 px-4 py-2 text-[13px]">
                  <span className="min-w-0 flex-1 truncate group-hover:underline">{subject}</span>
                  <span className="hidden shrink-0 text-[12px] text-subtle sm:inline">
                    {authorName(cs.author)} · {ago(cs.author.time)}
                  </span>
                  <span className="shrink-0 font-mono text-[12px] text-subtle">{cs.git_commit ? cs.git_commit.slice(0, 7) : shortId(cs.id)}</span>
                </Link>
              </li>
            );
          })}
          {diff.changesets_truncated && <li className="px-4 py-2 text-[12px] text-subtle">The newest 250 only.</li>}
        </ol>
      )}
    </section>
  );
}
