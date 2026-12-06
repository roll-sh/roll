import { BookOpen, GitCommitHorizontal, History } from "lucide-react";
import { useEffect, useRef, type MouseEvent } from "react";
import { Link } from "@/components/link";
import type { ChangesetSummary, Repo } from "@/lib/code-api";
import { firstLine, shortId } from "@/lib/code-names";
import type { DirectoryData, Doc } from "@/lib/repo-read";
import { formatCount } from "@/lib/redis-api";
import { ago } from "@/lib/time";
import { FileTable } from "./file-table";
import { KeysTarget } from "./finder";
import { changesetHref, commitsHref, treeHref } from "./paths";

/** The latest change under a path: author, message, id and age, plus a link to the history. */
export function LastChangeBar({
  repo,
  rev,
  path,
  last,
  count,
  now,
}: {
  repo: string;
  rev: string;
  path: string;
  last: ChangesetSummary | null;
  count?: number;
  now: number;
}) {
  return (
    <div className="flex items-center gap-3 border-b border-line bg-panel-2/40 px-4 py-2.5 text-[13px]">
      {last ? (
        <>
          <span className="shrink-0 font-medium">{last.author.name}</span>
          <Link href={changesetHref(repo, last.id)} className="min-w-0 truncate text-muted hover:text-fg">
            {firstLine(last.message) || "(no message)"}
          </Link>
          <Link href={changesetHref(repo, last.id)} className="ml-auto hidden shrink-0 font-mono text-[11px] text-subtle hover:text-fg sm:inline">
            {shortId(last.id)}
          </Link>
          <span className="hidden shrink-0 text-[12px] text-subtle sm:inline">{ago(last.author.time, now)}</span>
        </>
      ) : (
        <span className="text-subtle">No history</span>
      )}
      <Link
        href={commitsHref(repo, rev, path || undefined)}
        className={`flex shrink-0 items-center gap-1.5 text-[12px] text-muted hover:text-fg ${last ? "" : "ml-auto"}`}
      >
        {count != null ? <GitCommitHorizontal className="size-3.5" /> : <History className="size-3.5" />}
        {count != null ? (
          <span>
            <span className="font-mono tabular-nums">{formatCount(count)}</span> changesets
          </span>
        ) : (
          "History"
        )}
      </Link>
    </div>
  );
}

/** A directory at a revision, with its last change on top and its README below. */
export function Directory({ repo, rev, path, data: { tree, last, readme, now } }: { repo: Repo; rev: string; path: string; data: DirectoryData }) {
  const full = repo.full_name;
  return (
    <div className="space-y-6">
      <KeysTarget rev={rev} permalink={treeHref(full, tree.changeset, path)} />
      <FileTable
        repo={full}
        rev={rev}
        tree={tree}
        now={now}
        header={
          <LastChangeBar
            repo={full}
            rev={rev}
            path={path}
            last={last}
            // The history behind this revision (generation counts from 0 at the root), not every
            // changeset in the repo, so it matches the commits page it links to.
            count={path || !last ? undefined : last.generation + 1}
            now={now}
          />
        }
      />
      {readme && <Readme doc={readme} name={readme.name} />}
    </div>
  );
}

/**
 * Where a README's own `#x` points: the API prefixes every id it renders (`user-content-x`, as
 * GitHub does, so a README can't take the page's ids), so `[Install](#install)` would go nowhere.
 * `null` when the page has `#x` itself or the README has no such heading.
 */
export function readmeTarget(root: HTMLElement, hash: string): HTMLElement | null {
  const id = (() => {
    try {
      return decodeURIComponent(hash.replace(/^#/, ""));
    } catch {
      return "";
    }
  })();
  if (!id || document.getElementById(id)) return null;
  return root.querySelector<HTMLElement>(`[id="user-content-${CSS.escape(id)}"]`);
}

/** A README (or any markdown file), rendered by the API and styled by `.markdown`. */
export function Readme({ doc, name, bare = false }: { doc: Doc; name?: string; bare?: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  // Opened with `#install` in the address, or back and forward to one: its heading.
  useEffect(() => {
    const go = () => {
      const el = ref.current && readmeTarget(ref.current, window.location.hash);
      el?.scrollIntoView({ block: "start" });
    };
    go();
    window.addEventListener("hashchange", go);
    return () => window.removeEventListener("hashchange", go);
  }, [doc.html]);
  // A click on the README's own `#install`: its heading, with `#install` in the address.
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const a = (e.target as Element).closest("a");
    const href = a?.getAttribute("href");
    if (!href?.startsWith("#") || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const el = readmeTarget(e.currentTarget, href);
    if (!el) return;
    e.preventDefault();
    window.history.pushState(null, "", href);
    el.scrollIntoView({ block: "start" });
  };
  // The API sanitizes this HTML (see docs/code/http-api.md).
  const body = <div ref={ref} onClick={onClick} className="markdown px-6 py-6 sm:px-10 sm:py-8" dangerouslySetInnerHTML={{ __html: doc.html }} />;
  if (bare) return body;
  return (
    <section id="readme" className="overflow-hidden rounded-xl border border-line bg-panel">
      <div className="flex items-center gap-2 border-b border-line px-4 py-2.5 text-[13px]">
        <BookOpen className="size-3.5 text-subtle" />
        <span className="font-medium">{name ?? doc.path.split("/").pop()}</span>
      </div>
      {body}
    </section>
  );
}

