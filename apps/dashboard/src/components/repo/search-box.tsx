import { ArrowRight, CircleDot, File, GitCommitHorizontal, GitPullRequest, Search, type LucideIcon } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { Fragment, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { highlightRanges, searchLinkRev, splitHighlights } from "@/lib/ai-review";
import { codeApi, INDEXING, isBusy, isIndexing, type SearchResult } from "@/lib/code-api";
import { linesHash, parseLines, splitLine } from "@/lib/line-spec";
import { Connecting } from "../loading";
import { useModal } from "../use-modal";
import { Highlighted, loadPaths, matchPaths, type AllPaths } from "./find-paths";
import { blobHref, commitsHref } from "./paths";

/** So many files stand over the code that was found. Alone they're all there. */
const FILES = 6;
const LINES = 20;
/** One letter is in every file. */
const LEAST = 2;

type Found = { q: string; result?: SearchResult; wrong?: string };
/** Lines of code with what was typed, asked for once the typing rests. What was found before stays until the next is here. */
function useCode(repo: string, q: string, rev: string | undefined) {
  const [found, set] = useState<Found>({ q: "" });
  const asks = q.length >= LEAST;
  useEffect(() => {
    if (!asks) return set({ q: "" });
    let alive = true;
    const id = setTimeout(() => {
      codeApi.search(repo, { q, rev, limit: LINES }).then(
        (result) => alive && set({ q, result }),
        (e) => alive && set({ q, wrong: isIndexing(e) ? INDEXING : isBusy(e) ? e.message : "The code couldn't be searched. Type on to try again." }),
      );
    }, 180);
    return () => {
      alive = false;
      clearTimeout(id);
    };
  }, [repo, q, rev, asks]);
  return { ...(asks ? found : { q: "" }), busy: asks && found.q !== q };
}

type Row = { key: string; says: string; href: string; draw: ReactNode };
type Group = { name: string; rows: Row[] };

/**
 * The one search of a repository, over whatever page is open: its files by name, its code as it's
 * typed, and where else the same words can be looked for. `path:12` opens a file at that line.
 */
export function SearchBox({ repo, rev, branch, at, onClose }: { repo: string; rev: string; /** The default branch. */ branch: string; at: string | null; onClose: () => void }) {
  const navigate = useNavigate();
  const [all, setAll] = useState<AllPaths | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [typed, setTyped] = useState("");
  const [sel, setSel] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  // `autoFocus` is lost where its code comes after the click that opens it.
  useEffect(() => field.current?.focus({ preventScroll: true }), []);
  useModal(panel, onClose);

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
  const { query, lines } = splitLine(typed);
  const line = lines ? parseLines(lines, Number.MAX_SAFE_INTEGER) : null;
  const hash = line ? linesHash(line) : "";
  const q = typed.trim();
  const elsewhere = rev === branch ? undefined : rev;
  const code = useCode(repo, line ? "" : q, elsewhere);
  const files = useMemo(() => (all ? matchPaths(all.paths, query) : []), [all, query]);

  const groups = useMemo((): Group[] => {
    const hits = code.result?.matches ?? [];
    const of = code.result && searchLinkRev(code.result);
    const e = encodeURIComponent(q);
    const every = new URLSearchParams({ q, ...(elsewhere && { rev: elsewhere }) });
    const look = (key: string, Icon: LucideIcon, says: string, href: string): Row => ({
      key,
      says,
      href,
      draw: (
        <>
          <Icon className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
          <span className="text-[13px] text-muted">{says}</span>
        </>
      ),
    });
    return [
      {
        name: "Files",
        rows: files.slice(0, hits.length ? FILES : undefined).map((f) => {
          const slash = f.path.lastIndexOf("/");
          return {
            key: "file " + f.path,
            says: f.path,
            href: `${blobHref(repo, rev, f.path)}${hash && /\.(md|markdown|mdx)$/i.test(f.path) ? "?plain=1" : ""}${hash}`,
            draw: (
              <>
                <File className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
                <span className="shrink-0 text-[13px] text-muted">
                  <Highlighted text={f.path.slice(slash + 1)} hits={f.hits.filter((h) => h > slash).map((h) => h - slash - 1)} />
                </span>
                <span className="min-w-0 truncate text-[12px] text-subtle">
                  <Highlighted text={f.path.slice(0, Math.max(0, slash))} hits={f.hits.filter((h) => h < slash)} />
                </span>
              </>
            ),
          };
        }),
      },
      {
        name: "Code",
        rows: hits.map((m) => ({
          key: `line ${m.path} ${m.line}`,
          says: `${m.text.trim()}, ${m.path} line ${m.line}`,
          href: `${blobHref(repo, of!, m.path)}#L${m.line}`,
          draw: (
            <>
              <span className="min-w-0 flex-1 truncate font-mono text-[12px] text-muted">
                {splitHighlights(m.text.trim(), highlightRanges(m.text.trim(), code.q)).map((s, i) =>
                  s.hit ? (
                    <mark key={i} className="rounded-sm bg-accent/20 text-fg">
                      {s.text}
                    </mark>
                  ) : (
                    <Fragment key={i}>{s.text}</Fragment>
                  ),
                )}
              </span>
              <span title={m.path} className="max-w-[40%] shrink-0 truncate text-[12px] text-subtle tabular-nums">
                {m.path.slice(m.path.lastIndexOf("/") + 1)}:{m.line}
              </span>
            </>
          ),
        })),
      },
      {
        name: "More",
        rows:
          q && !hash
            ? [
                ...(hits.length ? [look("every", ArrowRight, "Every match in the code", `/${repo}/search?${every}`)] : []),
                look("commits", GitCommitHorizontal, "Look in commits", `${commitsHref(repo, branch)}?q=${e}`),
                look("changes", GitPullRequest, "Look in pull requests", `/${repo}/changes?state=all&q=${e}`),
                look("issues", CircleDot, "Look in issues", `/${repo}/work?state=all&q=${e}`),
              ]
            : [],
      },
    ].filter((g) => g.rows.length);
  }, [files, code.result, code.q, q, hash, repo, rev, branch, elsewhere]);
  const rows = groups.flatMap((g) => g.rows);
  const picked = Math.min(sel, rows.length - 1);

  useEffect(() => setSel(0), [typed]);
  useEffect(() => {
    listRef.current?.querySelector(`[data-i="${picked}"]`)?.scrollIntoView({ block: "nearest" });
  }, [picked]);
  const go = (row: Row | undefined) => {
    if (!row) return;
    onClose();
    void navigate({ href: row.href });
  };

  let i = 0;
  return (
    <div
      ref={panel}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label="Search files and code"
      className="fixed inset-0 z-50 flex items-start justify-center bg-(--scrim) px-4 pt-[12vh] outline-none backdrop-blur-sm"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div className="pop rise flex max-h-[70vh] w-full max-w-2xl flex-col overflow-hidden rounded-xl">
        <label className="flex shrink-0 items-center gap-2.5 border-b border-line px-4 py-3">
          <Search className="size-4 text-subtle" strokeWidth={1.5} />
          <input
            ref={field}
            role="combobox"
            aria-label={`Search files and code in ${repo}`}
            aria-expanded={rows.length > 0}
            aria-controls="repo-found"
            aria-autocomplete="list"
            aria-activedescendant={rows[picked] ? `repo-found-${picked}` : undefined}
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            onKeyDown={(e) => {
              const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
              if (by) {
                e.preventDefault();
                setSel(Math.max(0, Math.min(rows.length - 1, picked + by)));
              } else if (e.key === "Enter") go(rows[picked]);
            }}
            placeholder="Search files and code"
            spellCheck={false}
            autoComplete="off"
            className="min-w-0 flex-1 bg-transparent text-[14px] outline-none placeholder:text-subtle"
          />
          {code.busy && <span className="shimmer text-[12px]">Searching</span>}
        </label>
        {error ? (
          <p className="shrink-0 px-4 py-3 text-[13px] text-danger">{error}</p>
        ) : !all ? (
          <div className="shrink-0 px-4 py-3 text-[13px] text-subtle">
            <Connecting shape="lines" rows={2} label="Reading the files…" />
          </div>
        ) : (
          q && !code.busy && !files.length && !code.result?.matches.length && !code.wrong && (
            <p role="status" className="shrink-0 px-4 pt-3 pb-1 text-[13px] text-muted">
              Nothing here has that in its name or its code.
            </p>
          )
        )}
        <div ref={listRef} id="repo-found" role="listbox" aria-label="Found" className="min-h-0 overflow-y-auto p-1.5 empty:hidden">
          {groups.map((g) => (
            <div key={g.name} role="group" aria-label={g.name} className="[&+&]:mt-1.5">
              <p aria-hidden className="px-2.5 pt-1.5 pb-1 text-[12px] text-subtle">
                {g.name}
              </p>
              {g.rows.map((row) => {
                const n = i++;
                return (
                  // The option takes the press itself (the field keeps the keyboard: ↑ ↓ and Enter), so
                  // Tab leaves the list instead of walking every result.
                  <div
                    key={row.key}
                    id={`repo-found-${n}`}
                    data-i={n}
                    role="option"
                    aria-selected={n === picked}
                    aria-label={row.says}
                    onMouseMove={() => setSel(n)}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => go(row)}
                    className={`flex min-h-8 cursor-pointer items-center gap-2.5 rounded-lg px-2.5 ${n === picked ? "bg-fg/[0.06]" : ""}`}
                  >
                    {row.draw}
                  </div>
                );
              })}
            </div>
          ))}
        </div>
        {code.wrong && <p className="shrink-0 border-t border-line px-4 py-2.5 text-[12.5px] text-muted">{code.wrong}</p>}
        {line && files.length > 0 && <p className="shrink-0 border-t border-line px-4 py-2 text-[12px] text-subtle">Opens at {line[0] === line[1] ? `line ${line[0]}` : `lines ${line[0]} to ${line[1]}`}.</p>}
        {all?.truncated && <p className="shrink-0 border-t border-line px-4 py-2 text-[12px] text-subtle">It has very many files: only the first part is searched by name.</p>}
      </div>
    </div>
  );
}
