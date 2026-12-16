import { Check, ChevronRight, MessageSquare } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import type { FileDiff } from "@/lib/code-api";
import { diffTree, filterTree, type DiffTreeNode } from "@/lib/diff-tree";
import type { Viewed } from "@/lib/diff-viewed";

const letter = (c: FileDiff["change"]) => (c === "added" ? "A" : c === "deleted" ? "D" : c === "renamed" ? "R" : "M");
const tone = (c: FileDiff["change"]) => (c === "added" ? "text-ok" : c === "deleted" ? "text-danger" : "text-muted");

/**
 * The diff's files as a tree beside it (GitHub's file tree): folders fold, a filter narrows it,
 * each file says how it changed, whether it's been viewed and its open threads, and the file in
 * view is marked. A click goes to the file.
 */
export function DiffTree({
  files,
  viewed,
  threads,
  onJump,
}: {
  files: FileDiff[];
  viewed?: (f: FileDiff) => Viewed;
  /** Open threads per path. */
  threads: Record<string, number>;
  onJump: (path: string) => void;
}) {
  const byPath = useMemo(() => new Map(files.map((f) => [f.path, f])), [files]);
  const tree = useMemo(() => diffTree(files.map((f) => f.path)), [files]);
  const [filter, setFilter] = useState("");
  const shown = useMemo(() => filterTree(tree, filter), [tree, filter]);
  const [closed, setClosed] = useState<Set<string>>(() => new Set());
  const current = useInView(files);

  const row = (n: DiffTreeNode, depth: number) => {
    const pad = { paddingLeft: `${0.5 + depth * 0.75}rem` };
    if (n.kind === "dir") {
      const open = !closed.has(n.path) || !!filter.trim();
      return (
        <li key={`d:${n.path}`}>
          <button
            type="button"
            aria-expanded={open}
            onClick={() =>
              setClosed((s) => {
                const next = new Set(s);
                if (open) next.add(n.path);
                else next.delete(n.path);
                return next;
              })
            }
            style={pad}
            className="flex min-h-6 w-full min-w-0 items-center gap-1 py-0.5 pr-2 text-left font-mono text-[12px] text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
          >
            <ChevronRight className={`size-3.5 shrink-0 transition-transform duration-150 ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
            <span className="min-w-0 truncate" title={n.path}>
              {n.name}
            </span>
          </button>
          {open && <ul>{n.children.map((c) => row(c, depth + 1))}</ul>}
        </li>
      );
    }
    const f = byPath.get(n.path)!;
    const v = viewed?.(f) ?? null;
    const t = threads[f.path] ?? 0;
    const here = current === f.path;
    return (
      <li key={`f:${n.path}`}>
        <button
          type="button"
          onClick={() => onJump(f.path)}
          aria-current={here || undefined}
          style={pad}
          title={f.old_path && f.old_path !== f.path ? `${f.old_path} → ${f.path}` : f.path}
          className={`flex min-h-6 w-full min-w-0 items-center gap-1.5 py-0.5 pr-2 text-left font-mono text-[12px] transition-colors hover:bg-fg/[0.06] ${here ? "bg-fg/[0.06] text-fg" : "text-muted"}`}
        >
          <span className={`w-3.5 shrink-0 text-center text-[10.5px] ${tone(f.change)}`}>{letter(f.change)}</span>
          <span className={`min-w-0 flex-1 truncate ${v === "viewed" ? "text-subtle" : ""}`}>{n.name}</span>
          {t > 0 && (
            <span className="flex shrink-0 items-center gap-0.5 text-[10.5px] text-subtle" aria-label={`${t} open thread${t === 1 ? "" : "s"}`}>
              <MessageSquare className="size-3.5" strokeWidth={1.5} />
              {t}
            </span>
          )}
          {v === "viewed" && <Check className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} aria-label="Viewed" />}
          {v === "changed" && <span className="size-1.5 shrink-0 rounded-full bg-accent" aria-label="Changed since you viewed it" />}
        </button>
      </li>
    );
  };

  return (
    <nav aria-label="Files changed" className="flex min-h-0 flex-col rounded-lg border border-line bg-panel">
      <div className="border-b border-line p-1.5">
        <input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Filter files"
          aria-label="Filter files"
          className="h-7 w-full rounded-md border border-line bg-bg px-2 text-[12px] outline-none placeholder:text-subtle focus:border-line-2"
        />
      </div>
      <ul className="min-h-0 flex-1 overflow-y-auto overscroll-contain py-1">{shown.length ? shown.map((n) => row(n, 0)) : <li className="px-3 py-2 text-[12px] text-subtle">No file matches.</li>}</ul>
    </nav>
  );
}

/** The file whose diff is at the top of the window (its `diff-<path>` block). */
function useInView(files: FileDiff[]): string | null {
  const [current, setCurrent] = useState<string | null>(null);
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined") return;
    const seen = new Map<string, number>();
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          const path = e.target.id.slice("diff-".length);
          if (e.isIntersecting) seen.set(path, e.boundingClientRect.top);
          else seen.delete(path);
        }
        let best: [string, number] | null = null;
        for (const [p, top] of seen) if (!best || top < best[1]) best = [p, top];
        if (best) setCurrent(best[0]);
      },
      { rootMargin: "0px 0px -60% 0px" },
    );
    for (const f of files) {
      const el = document.getElementById(`diff-${f.path}`);
      if (el) io.observe(el);
    }
    return () => io.disconnect();
  }, [files]);
  return current;
}
