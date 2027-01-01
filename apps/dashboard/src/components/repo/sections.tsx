import { BookOpen, GitCommitHorizontal, History } from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent } from "react";
import { Link } from "@/components/link";
import { copyPlain } from "@/lib/copy-plain";
import type { ChangesetSummary, Repo } from "@/lib/code-api";
import { authorName, firstLine, shortId } from "@/lib/code-names";
import type { DirectoryData, Doc } from "@/lib/repo-read";
import { formatCount } from "@/lib/format-count";
import { ROLL_API } from "@/lib/roll-api";
import { ago } from "@/lib/time";
import { Author } from "./author";
import { Portrait } from "./avatar";
import { FileTable } from "./file-table";
import { KeysTarget } from "./finder";
import { MessageTitle } from "./message-text";
import { changesetHref, commitsHref, treeHref } from "./paths";

const HISTORY =
  "flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg";

/**
 * The latest change under a path: who (with their portrait), what they said, which changeset and
 * when, and the way to the history. A bar on top of a card, or `flat`: a strip across the files
 * workspace.
 */
export function LastChangeBar({
  repo,
  rev,
  path,
  last,
  count,
  now,
  flat = false,
}: {
  repo: string;
  rev: string;
  path: string;
  last: ChangesetSummary | null;
  count?: number;
  now: number;
  flat?: boolean;
}) {
  return (
    <div className={`flex shrink-0 items-center gap-2.5 border-b border-line text-[13px] ${flat ? "h-11 px-4 sm:px-5" : "bg-panel-2/40 px-4 py-2"}`}>
      {last ? (
        <>
          <Portrait name={authorName(last.author)} size={20} />
          <Author by={last.author} className="shrink-0 font-medium" />
          <MessageTitle text={firstLine(last.message) || "(no message)"} repo={repo} href={changesetHref(repo, last.id)} className="min-w-0 leading-6 text-muted outline-none hover:text-fg focus-visible:text-fg" />
          <Link href={changesetHref(repo, last.id)} className="ml-auto inline-flex min-h-6 shrink-0 items-center font-mono text-[11.5px] text-subtle outline-none hover:text-fg focus-visible:text-fg max-sm:hidden">
            {shortId(last.id)}
          </Link>
          <span className="shrink-0 text-[12px] text-subtle max-sm:hidden">{ago(last.author.time, now)}</span>
        </>
      ) : (
        <span className="text-subtle">No history</span>
      )}
      <Link href={commitsHref(repo, rev, path || undefined)} className={`${HISTORY} ${last ? "max-sm:ml-auto" : "ml-auto"}`} title={path ? "Every change under this path" : "Every change"}>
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

/**
 * A directory at a revision, with its last change on top and its README below: two cards on the
 * repo's home, or `flat` in the files workspace, where the listing runs edge to edge under the
 * change's strip and the README reads in a column beneath it.
 */
export function Directory({ repo, rev, path, data: { tree, last, readme, now }, flat = false }: { repo: Repo; rev: string; path: string; data: DirectoryData; flat?: boolean }) {
  const full = repo.full_name;
  return (
    <div className={flat ? "flex min-w-0 flex-1 flex-col" : "space-y-6"}>
      <KeysTarget rev={rev} permalink={treeHref(full, tree.changeset, path)} at={tree.changeset} />
      <FileTable
        repo={full}
        rev={rev}
        tree={tree}
        now={now}
        flat={flat}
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
            flat={flat}
          />
        }
      />
      {readme && <Readme doc={readme} name={readme.name} flat={flat} />}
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

/** A picture of the repo's own that didn't load is asked for once more: the server may have been sending as many files as it can. */
const AGAIN_MS = 2000;

/** A README (or any markdown file), rendered by the API and styled by `.markdown`. */
export function Readme({ doc, name, bare = false, flat = false }: { doc: Doc; name?: string; bare?: boolean; flat?: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  // What a screen reader hears when a code block is copied (the button's own label changes too).
  const [said, say] = useState("");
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
  useEffect(() => {
    const root = ref.current;
    if (!root) return;
    const tried = new WeakSet<HTMLImageElement>();
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const again = (img: HTMLImageElement) => {
      if (tried.has(img) || !img.src.startsWith(`${new URL(ROLL_API).origin}/v1/code/repos/`)) return;
      tried.add(img);
      const t = setTimeout(() => {
        timers.delete(t);
        // (Its own address once more: a browser asks again for one that failed.)
        img.setAttribute("src", img.src);
      }, AGAIN_MS);
      timers.add(t);
    };
    const onError = (e: Event) => e.target instanceof HTMLImageElement && again(e.target);
    root.addEventListener("error", onError, true);
    // One the server's page already failed to load says so before this is listening.
    for (const img of root.querySelectorAll("img")) if (img.complete && !img.naturalWidth && img.src) again(img);
    return () => {
      root.removeEventListener("error", onError, true);
      for (const t of timers) clearTimeout(t);
    };
  }, [doc.html]);
  // A click on the README's own `#install`: its heading, with `#install` in the address.
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    // A code block's copy button (lib/readme-code.ts): its text, and a moment of "Copied".
    const copy = (e.target as Element).closest<HTMLButtonElement>("button.md-copy");
    if (copy) {
      const text = copy.parentElement?.querySelector("code")?.textContent ?? "";
      void copyPlain(text, copy.parentElement).then(() => {
        copy.dataset.copied = "";
        copy.setAttribute("aria-label", "Copied");
        say("Copied");
        setTimeout(() => {
          delete copy.dataset.copied;
          copy.setAttribute("aria-label", "Copy the code");
          say("");
        }, 1500);
      }, () => {});
      return;
    }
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
  const body = (
    <>
      <div ref={ref} onClick={onClick} className="markdown px-6 py-6 sm:px-10 sm:py-8" dangerouslySetInnerHTML={{ __html: doc.html }} />
      <span className="sr-only" aria-live="polite">
        {said}
      </span>
    </>
  );
  if (bare) return body;
  const title = (
    <>
      <BookOpen className="size-3.5 text-subtle" />
      <span className="font-medium">{name ?? doc.path.split("/").pop()}</span>
    </>
  );
  if (flat) {
    return (
      <section id="readme" className="border-t border-line">
        <div className="flex h-11 items-center gap-2 border-b border-line px-4 text-[13px] sm:px-5">{title}</div>
        <div className="mx-auto w-full max-w-[900px]">{body}</div>
      </section>
    );
  }
  return (
    <section id="readme" className="overflow-hidden rounded-xl border border-line bg-panel">
      <div className="flex items-center gap-2 border-b border-line px-4 py-2.5 text-[13px]">{title}</div>
      {body}
    </section>
  );
}

