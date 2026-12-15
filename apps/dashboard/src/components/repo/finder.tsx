import { File, Keyboard, Search } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { codeApi, isNotFound } from "@/lib/code-api";
import { linesHash, parseLines, splitLine } from "@/lib/line-spec";
import { useModal } from "../use-modal";
import { Connecting } from "../loading";

const MAX_RESULTS = 50;
/** Without a paths endpoint, walk at most this many directories. */
const MAX_DIRS = 300;

export interface AllPaths {
  paths: string[];
  truncated: boolean;
}

/** Read once per `repo@rev`, `rev` the changeset a page read (a landing reads anew): the finder
 *  and the tree's filter ask for the same list. */
const read = new Map<string, Promise<AllPaths>>();
export function loadPaths(repo: string, rev: string): Promise<AllPaths> {
  const key = `${repo}@${rev}`;
  let p = read.get(key);
  if (!p) {
    p = walkPaths(repo, rev).catch((e) => {
      read.delete(key);
      throw e;
    });
    read.set(key, p);
  }
  return p;
}

/** The best matches for what was typed, best first; with nothing typed, the first paths as they come. */
export function matchPaths(all: string[], typed: string, max = MAX_RESULTS): { path: string; hits: number[] }[] {
  const query = typed.trim().toLowerCase().replace(/\s+/g, "");
  if (!query) return all.slice(0, max).map((p) => ({ path: p, hits: [] }));
  const scored: { path: string; hits: number[]; score: number }[] = [];
  for (const p of all) {
    const s = score(p, query);
    if (s) scored.push({ path: p, ...s });
  }
  return scored.sort((a, b) => b.score - a.score).slice(0, max);
}

/** Every file path at `rev`: the paths endpoint, or a bounded walk of the tree API. */
async function walkPaths(repo: string, rev: string): Promise<AllPaths> {
  try {
    const p = await codeApi.paths(repo, rev);
    return { paths: p.paths, truncated: p.truncated };
  } catch (e) {
    if (!isNotFound(e)) throw e;
  }
  const paths: string[] = [];
  const queue = [""];
  let walked = 0;
  while (queue.length && walked < MAX_DIRS) {
    const batch = queue.splice(0, 6);
    walked += batch.length;
    const trees = await Promise.all(batch.map((d) => codeApi.tree(repo, rev, d).catch(() => null)));
    for (const t of trees) {
      for (const e of t?.entries ?? []) {
        if (e.kind === "dir") queue.push(e.path);
        else if (e.kind === "file" || e.kind === "symlink") paths.push(e.path);
      }
    }
  }
  return { paths, truncated: queue.length > 0 };
}

/** Subsequence match, scored for consecutive runs and hits in the file name. */
function score(path: string, q: string): { score: number; hits: number[] } | null {
  const lower = path.toLowerCase();
  const nameStart = lower.lastIndexOf("/") + 1;
  const hits: number[] = [];
  let s = 0;
  let from = 0;
  let prev = -2;
  for (const ch of q) {
    const i = lower.indexOf(ch, from);
    if (i === -1) return null;
    hits.push(i);
    s += i === prev + 1 ? 6 : 1;
    if (i >= nameStart) s += 3;
    if (i === nameStart || lower[i - 1] === "/" || lower[i - 1] === "-" || lower[i - 1] === "_" || lower[i - 1] === ".") s += 4;
    prev = i;
    from = i + 1;
  }
  return { score: s - path.length * 0.02, hits };
}

export function Highlighted({ text, hits }: { text: string; hits: number[] }) {
  const set = new Set(hits);
  return (
    <>
      {[...text].map((c, i) =>
        set.has(i) ? (
          <span key={i} className="text-fg">
            {c}
          </span>
        ) : (
          c
        ),
      )}
    </>
  );
}

interface Target {
  rev: string;
  permalink: string | null;
  /** The changeset the page read `rev` as: the paths are read at it, so a landing is never stale. */
  at?: string | null;
}

const TargetCtx = createContext<(t: Target | null) => void>(() => {});

/** The repo keys, for the `?` sheet. */
const KEYS: [string[], string][] = [
  [["t"], "Find a file"],
  [["⌘", "K"], "Find a file"],
  [["/"], "Search the code"],
  [["."], "Search the code"],
  [["y"], "Pin the URL to this changeset (a permalink)"],
  [["l"], "Go to a line, on a file (or path:12 in the finder)"],
  [["b"], "Blame, on a file"],
  [["⌘", "click"], "Where a name in a file is defined and used"],
  [["r"], "The same, for the name selected or a line number's names"],
  [["w"], "Wrap long lines, on a file"],
  [["↑", "↓"], "Move along a file's line numbers (shift selects)"],
  [["esc"], "Clear the selected lines"],
  [["?"], "These keys"],
];

/**
 * Repo-wide keys, as GitHub has them where they fit: `t` (or ⌘K) opens a fuzzy file finder over
 * every path at the current revision, `/` or `.` code search, `y` swaps the URL for its permalink
 * pinned to a changeset id, `?` lists them. Pages say what "current" is with <KeysTarget>.
 */
export function RepoKeys({ repo, defaultRev, children }: { repo: string; defaultRev: string; children: ReactNode }) {
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [help, setHelp] = useState(false);
  const [target, setTarget] = useState<Target | null>(null);
  const rev = target?.rev ?? defaultRev;
  const permalink = target?.permalink ?? null;
  const at = target?.at ?? null;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !e.altKey && !e.defaultPrevented) {
        e.preventDefault();
        setOpen((o) => !o);
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      if (e.key === "t") {
        e.preventDefault();
        setOpen(true);
      } else if (e.key === "/" || e.key === ".") {
        // A search box on the page takes `/` itself; elsewhere it opens code search.
        if (document.querySelector("[data-repo-search]")) return;
        e.preventDefault();
        // At the branch you're on (the default branch's search has no `rev`).
        navigate({ href: rev === defaultRev ? `/${repo}/search` : `/${repo}/search?rev=${encodeURIComponent(rev)}` });
      } else if (e.key === "y" && permalink) {
        e.preventDefault();
        navigate({ href: `${permalink}${window.location.search}${window.location.hash}`, replace: true, resetScroll: false, hashScrollIntoView: false });
      } else if (e.key === "?") {
        e.preventDefault();
        setHelp((h) => !h);
      } else if (e.key === "Escape") setHelp(false);
    };
    const onOpen = () => setOpen(true);
    window.addEventListener("keydown", onKey);
    window.addEventListener("roll:finder", onOpen);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("roll:finder", onOpen);
    };
  }, [permalink, navigate, repo, rev, defaultRev]);

  return (
    <TargetCtx.Provider value={setTarget}>
      {children}
      {open && <Finder repo={repo} rev={rev} at={at} onClose={() => setOpen(false)} />}
      {help && <KeysSheet onClose={() => setHelp(false)} />}
    </TargetCtx.Provider>
  );
}

/** `?`: the keys this page takes. */
function KeysSheet({ onClose }: { onClose: () => void }) {
  const panel = useRef<HTMLDivElement>(null);
  useModal(panel, onClose);
  return (
    <div
      ref={panel}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label="Keyboard shortcuts"
      className="fixed inset-0 z-50 flex items-start justify-center bg-(--scrim) px-4 pt-[14vh] outline-none backdrop-blur-sm"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div className="pop rise w-full max-w-sm overflow-hidden rounded-xl">
        <div className="flex items-center gap-2.5 border-b border-line px-4 py-3">
          <Keyboard className="size-4 text-subtle" />
          <h2 className="text-[14px] font-medium">Keyboard shortcuts</h2>
          <button type="button" onClick={onClose} autoFocus className="ml-auto rounded border border-line px-1.5 font-mono text-[10px] text-subtle hover:text-fg">
            esc
          </button>
        </div>
        <ul className="py-1.5">
          {KEYS.map(([keys, what]) => (
            <li key={keys.join("") + what} className="flex items-center justify-between gap-4 px-4 py-1.5 text-[13px]">
              <span className="text-muted">{what}</span>
              <span className="flex gap-1">
                {keys.map((k) => (
                  <kbd key={k} className="min-w-5 rounded border border-line-2 bg-fg/[0.06] px-1.5 text-center font-mono text-[11px] text-fg">
                    {k}
                  </kbd>
                ))}
              </span>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}

/** Renders nothing; tells <RepoKeys> which revision this page shows, its permalink, and the
 *  changeset it read the revision as (`at`). */
export function KeysTarget({ rev, permalink = null, at = null }: { rev: string; permalink?: string | null; at?: string | null }) {
  const set = useContext(TargetCtx);
  useEffect(() => {
    set({ rev, permalink, at });
    return () => set(null);
  }, [set, rev, permalink, at]);
  return null;
}

/** The header's "Go to file" box; opens the finder the keys own (`t`, ⌘K). An icon on a phone. */
export function FinderButton() {
  return (
    <button
      type="button"
      onClick={() => window.dispatchEvent(new Event("roll:finder"))}
      aria-label="Go to file"
      className="mr-1 flex h-8 items-center gap-2 rounded-lg border border-line pr-1.5 pl-2.5 text-[13px] text-subtle transition-colors duration-150 hover:border-line-2 hover:text-fg max-sm:w-8 max-sm:justify-center max-sm:px-0 sm:w-56 lg:w-72"
    >
      <Search className="size-3.5 shrink-0" />
      <span className="max-sm:hidden">Go to file</span>
      <kbd className="ml-auto rounded border border-line px-1.5 py-0.5 font-mono text-[10.5px] max-sm:hidden">⌘K</kbd>
    </button>
  );
}

function Finder({ repo, rev, at, onClose }: { repo: string; rev: string; at: string | null; onClose: () => void }) {
  const navigate = useNavigate();
  const [all, setAll] = useState<AllPaths | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const [sel, setSel] = useState(0);
  const listRef = useRef<HTMLUListElement>(null);

  useEffect(() => {
    let alive = true;
    loadPaths(repo, at ?? rev).then(
      (p) => alive && setAll(p),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo, rev, at]);

  // `path:12` opens the file at line 12, as editors take it (a markdown file in its code view, where lines are).
  const { query, lines } = splitLine(q);
  const at12 = lines ? parseLines(lines, Number.MAX_SAFE_INTEGER) : null;
  const hash = at12 ? linesHash(at12) : "";
  const results = useMemo(() => (all ? matchPaths(all.paths, query) : []), [all, query]);

  useEffect(() => setSel(0), [q]);
  useEffect(() => {
    listRef.current?.querySelector(`[data-i="${sel}"]`)?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const go = useCallback(
    (path: string) => {
      onClose();
      navigate({ href: `/${repo}/blob/${encodeURIComponent(rev)}/${path.split("/").map(encodeURIComponent).join("/")}${hash && /\.(md|markdown|mdx)$/i.test(path) ? "?plain=1" : ""}${hash}` });
    },
    [onClose, repo, rev, navigate, hash],
  );

  const panel = useRef<HTMLDivElement>(null);
  useModal(panel, onClose);

  return (
    <div
      ref={panel}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label="Go to file"
      className="fixed inset-0 z-50 flex items-start justify-center bg-(--scrim) px-4 pt-[14vh] outline-none backdrop-blur-sm"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div className="pop rise w-full max-w-xl overflow-hidden rounded-xl">
        <label className="flex items-center gap-2.5 border-b border-line px-4 py-3">
          <Search className="size-4 text-subtle" />
          <input
            autoFocus
            role="combobox"
            aria-label={`Find a file in ${repo}`}
            aria-expanded={!!all && results.length > 0}
            aria-controls="finder-results"
            aria-autocomplete="list"
            aria-activedescendant={results[sel] ? `finder-${sel}` : undefined}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") onClose();
              else if (e.key === "ArrowDown") {
                e.preventDefault();
                setSel((s) => Math.min(results.length - 1, s + 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setSel((s) => Math.max(0, s - 1));
              } else if (e.key === "Enter" && results[sel]) go(results[sel].path);
            }}
            placeholder={`Find a file in ${repo}…`}
            spellCheck={false}
            autoComplete="off"
            className="min-w-0 flex-1 bg-transparent text-[14px] outline-none placeholder:text-subtle"
          />
          <kbd className="rounded border border-line px-1.5 font-mono text-[10px] text-subtle">esc</kbd>
        </label>
        {error ? (
          <p className="px-4 py-3 text-[13px] text-danger">{error}</p>
        ) : !all ? (
          <div className="px-4 py-3 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Reading the tree…" /></div>
        ) : results.length === 0 ? (
          <p role="status" className="px-4 py-3 text-[13px] text-subtle">No files match.</p>
        ) : (
          <ul ref={listRef} id="finder-results" aria-label="Files" className="max-h-[50vh] overflow-y-auto py-1" role="listbox">
            {results.map((r, i) => {
              const slash = r.path.lastIndexOf("/");
              const dir = slash === -1 ? "" : r.path.slice(0, slash + 1);
              const name = r.path.slice(slash + 1);
              return (
                // The option takes the press itself (the field keeps the keyboard: ↑ ↓ and Enter), so
                // Tab leaves the list instead of walking every result.
                <li
                  key={r.path}
                  id={`finder-${i}`}
                  data-i={i}
                  role="option"
                  aria-selected={i === sel}
                  aria-label={r.path}
                  onMouseEnter={() => setSel(i)}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => go(r.path)}
                  className="cursor-pointer"
                >
                  <div
                    className={`flex w-full items-center gap-2.5 px-4 py-1.5 text-left font-mono text-[12px] ${
                      i === sel ? "bg-fg/[0.06]" : ""
                    }`}
                  >
                    <File className="size-3.5 shrink-0 text-subtle" />
                    <span className="min-w-0 truncate text-subtle">
                      <Highlighted text={dir} hits={r.hits} />
                      <span className="text-muted">
                        <Highlighted text={name} hits={r.hits.filter((h) => h > slash).map((h) => h - slash - 1)} />
                      </span>
                    </span>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
        {at12 && results.length > 0 && (
          <p className="border-t border-line px-4 py-2 text-[11px] text-subtle">
            Opens at {at12[0] === at12[1] ? `line ${at12[0]}` : `lines ${at12[0]}–${at12[1]}`}.
          </p>
        )}
        {all?.truncated && (
          <p className="border-t border-line px-4 py-2 text-[11px] text-subtle">Large tree: showing matches from the first part.</p>
        )}
      </div>
    </div>
  );
}
