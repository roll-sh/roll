import { Regex, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { codeApi, type SearchResult } from "@/lib/code-api";
import { validRegex } from "@/lib/ai-review";
import { SearchResults } from "../repo/search-results";
import { listFind } from "../repo/list-look";

/** The search form: query, regex and case toggles, and a path glob. `/` focuses it. */
export function SearchForm({
  initial,
  onSearch,
  action,
  autoFocus,
  rev,
  placeholder = "Search code…",
  slashKey = true,
}: {
  initial: { q?: string; regex?: boolean; case?: boolean; path?: string };
  /** Client-side search (dashboard); without it the form submits as a GET to `action`. */
  onSearch?: (q: { q: string; regex: boolean; case: boolean; path: string }) => void;
  action?: string;
  autoFocus?: boolean;
  /** Search this revision (a change head, say); a GET submit carries it as `rev`. */
  rev?: string;
  placeholder?: string;
  /** Whether `/` focuses this form (only one form on a page should take it). */
  slashKey?: boolean;
}) {
  const [q, setQ] = useState(initial.q ?? "");
  const [regex, setRegex] = useState(!!initial.regex);
  const [caseSensitive, setCase] = useState(!!initial.case);
  const [path, setPath] = useState(initial.path ?? "");
  const ref = useRef<HTMLInputElement>(null);
  const bad = regex && q && !validRegex(q);

  useEffect(() => {
    if (!slashKey) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      e.preventDefault();
      ref.current?.focus();
      ref.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [slashKey]);

  return (
    <form
      action={action}
      method="get"
      role="search"
      onSubmit={(e) => {
        if (bad || !q.trim()) return e.preventDefault();
        if (onSearch) {
          e.preventDefault();
          onSearch({ q: q.trim(), regex, case: caseSensitive, path: path.trim() });
        }
      }}
      className="flex flex-wrap items-center gap-2"
    >
      <div className={`flex min-w-48 flex-1 items-center gap-2 rounded-lg border px-2.5 transition-colors focus-within:border-line-3 ${bad ? "border-danger/60" : "border-line-2 hover:border-line-3"}`}>
        <Search className="size-3.5 shrink-0 text-subtle" />
        <input
          ref={ref}
          data-repo-search={slashKey || undefined}
          name="q"
          value={q}
          onChange={(e) => setQ(e.target.value)}
          autoFocus={autoFocus}
          placeholder={placeholder}
          spellCheck={false}
          className="min-w-0 flex-1 bg-transparent py-1.5 font-mono text-[13px] outline-none placeholder:font-sans placeholder:text-subtle"
        />
        {slashKey && <kbd className="hidden rounded bg-fg/[0.07] px-1.5 py-0.5 font-mono text-[10.5px] text-subtle sm:inline">/</kbd>}
        <button
          type="button"
          onClick={() => setCase((c) => !c)}
          aria-pressed={caseSensitive}
          title="Match case"
          className={`min-h-6 min-w-6 rounded px-1 font-mono text-[11px] transition ${caseSensitive ? "bg-fg/[0.07] text-fg" : "text-subtle hover:text-fg"}`}
        >
          Aa
        </button>
        <button
          type="button"
          onClick={() => setRegex((r) => !r)}
          aria-pressed={regex}
          title="Regular expression"
          className={`min-h-6 min-w-6 rounded p-0.5 transition ${regex ? "bg-fg/[0.07] text-fg" : "text-subtle hover:text-fg"}`}
        >
          <Regex className="size-3.5" />
        </button>
      </div>
      <input
        name="path"
        value={path}
        onChange={(e) => setPath(e.target.value)}
        placeholder="Only in, like src/**"
        spellCheck={false}
        aria-label="Only in these files"
        className={`${listFind} w-56 max-sm:w-full`}
      />
      {/* GET submits carry the toggles as fields. */}
      {regex && <input type="hidden" name="regex" value="1" />}
      {caseSensitive && <input type="hidden" name="case" value="1" />}
      {rev && <input type="hidden" name="rev" value={rev} />}
    </form>
  );
}

/**
 * Code search on the dashboard (the Code tab, or one change with `rev`): results open on the public
 * file pages.
 */
export function CodeSearch({
  repo,
  rev,
  defaultBranch,
  placeholder,
}: {
  repo: string;
  rev?: string;
  defaultBranch?: string;
  placeholder?: string;
}) {
  const [query, setQuery] = useState<{ q: string; regex: boolean; case: boolean; path: string; after?: string } | null>(null);
  const [result, setResult] = useState<SearchResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!query) return;
    let alive = true;
    setLoading(true);
    codeApi.search(repo, { q: query.q, regex: query.regex, case: query.case, path: query.path || undefined, rev, after: query.after }).then(
      (r) => alive && (setResult(r), setError(null), setLoading(false)),
      (e) => alive && (setError(e instanceof Error ? e.message : String(e)), setResult(null), setLoading(false)),
    );
    return () => {
      alive = false;
    };
  }, [repo, query, rev]);

  return (
    <div className="space-y-3">
      <SearchForm initial={{}} onSearch={setQuery} placeholder={placeholder} slashKey={!rev} />
      {loading && (
        <p className="text-[12px] text-subtle">
          <span className="shimmer">Searching…</span>
        </p>
      )}
      {error && <p className="text-[12px] text-danger">{error}</p>}
      {query && result && !loading && (
        <div className="space-y-3">
          <SearchResults repo={repo} result={result} query={query} defaultBranch={defaultBranch} what={rev ? "this pull request" : undefined} rest={result.next ? () => setQuery({ ...query, after: result.next ?? undefined }) : undefined} />
          <button type="button" onClick={() => (setQuery(null), setResult(null))} className="min-h-6 text-[12px] text-subtle hover:text-fg">
            Clear search
          </button>
        </div>
      )}
    </div>
  );
}
