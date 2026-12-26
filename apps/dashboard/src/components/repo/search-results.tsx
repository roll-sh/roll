import { Link } from "@/components/link";
import type { SearchResult } from "@/lib/code-api";
import { groupMatches, highlightRanges, overlayNote, searchLinkRev, splitHighlights } from "@/lib/ai-review";
import { contextRows } from "@/lib/search-context";
import { blobHref } from "./paths";

/**
 * Code search results grouped by file, each line linked to the file at the indexed head, with the
 * query's matches highlighted. Works in server and client components.
 */
export function SearchResults({
  repo,
  result,
  query,
  defaultBranch,
  what,
  more,
  rest,
}: {
  repo: string;
  result: SearchResult;
  query: { q: string; regex?: boolean; case?: boolean };
  /** For the note when a revision was searched. */
  defaultBranch?: string;
  /** What the revision is, in that note: "this change". */
  what?: string;
  /** Where the rest of a cut-off list is (more matches), if there's more to ask for. */
  more?: string;
  /** Goes on where a search stopped before it had looked at every file: a link, or what a button does. */
  rest?: string | (() => void);
}) {
  const files = groupMatches(result.matches);
  const rev = searchLinkRev(result);
  const note = overlayNote(result, defaultBranch, what);
  const go = "text-accent hover:underline";
  const further =
    typeof rest === "string" ? (
      <Link href={rest} className={go}>
        look further
      </Link>
    ) : rest ? (
      <button type="button" onClick={rest} className={go}>
        look further
      </button>
    ) : null;
  if (!files.length) {
    return (
      <div className="space-y-2">
        <p className="rounded-xl border border-line bg-panel px-5 py-6 text-[13px] text-subtle">
          {result.truncated ? "Nothing yet" : "No matches"} for <span className="font-mono text-muted">{query.q}</span> in {result.files_scanned.toLocaleString()} file
          {result.files_scanned === 1 ? "" : "s"}
          {result.truncated ? <>, and there are more to look through{further && <> · {further}</>}</> : "."}
        </p>
        {note && <p className="text-[11px] text-subtle">{note}</p>}
      </div>
    );
  }
  return (
    <div className="space-y-3">
      <p className="text-[12px] text-subtle">
        {result.matches.length.toLocaleString()} match{result.matches.length === 1 ? "" : "es"} in {files.length} file{files.length === 1 ? "" : "s"}
        {result.truncated &&
          (more ? (
            <>
              {" "}
              (the first ones ·{" "}
              <Link href={more} className="text-accent hover:underline">
                show up to 500
              </Link>
              )
            </>
          ) : further ? (
            <> (there may be more · {further})</>
          ) : (
            " (showing the first ones; narrow the path to see more)"
          ))}
      </p>
      {note && <p className="text-[11px] text-subtle">{note}</p>}
      {files.map((f) => (
        <section key={f.path} className="overflow-hidden rounded-xl border border-line bg-panel">
          <h3 className="border-b border-line px-4 py-2 font-mono text-[12px]">
            <Link href={blobHref(repo, rev, f.path)} className="inline-flex min-h-6 items-center text-fg hover:text-accent">
              {f.path}
            </Link>
            <span className="ml-2 text-subtle">{f.matches.length}</span>
          </h3>
          <ol className="py-1 font-mono text-[12px] leading-6">
            {contextRows(f.matches).map((m, k) =>
              m.gap ? (
                <li key={`gap${k}`} aria-hidden className="px-4 text-subtle select-none">
                  <span className="inline-block w-10 text-right">⋯</span>
                </li>
              ) : (
              <li key={m.line}>
                {/* A match is a link to its line; the lines around it aren't (one stop a match). */}
                {m.hit ? (
                  <Link href={`${blobHref(repo, rev, f.path)}#L${m.line}`} className="flex gap-3 px-4 transition hover:bg-panel-2/60">
                  <span className={`w-10 shrink-0 text-right tabular-nums select-none ${m.hit ? "text-muted" : "text-subtle"}`}>{m.line}</span>
                  <span className={`min-w-0 truncate whitespace-pre ${m.hit ? "text-muted" : "text-subtle"}`}>
                    {(m.hit ? splitHighlights(m.text, highlightRanges(m.text, query.q, query)) : [{ text: m.text, hit: false }]).map((s, i) =>
                      s.hit ? (
                        <mark key={i} className="rounded-sm bg-accent/20 text-fg">
                          {s.text}
                        </mark>
                      ) : (
                        <span key={i}>{s.text}</span>
                      ),
                    )}
                  </span>
                </Link>
                ) : (
                  <div className="flex gap-3 px-4">
                  <span className={`w-10 shrink-0 text-right tabular-nums select-none ${m.hit ? "text-muted" : "text-subtle"}`}>{m.line}</span>
                  <span className={`min-w-0 truncate whitespace-pre ${m.hit ? "text-muted" : "text-subtle"}`}>
                    {(m.hit ? splitHighlights(m.text, highlightRanges(m.text, query.q, query)) : [{ text: m.text, hit: false }]).map((s, i) =>
                      s.hit ? (
                        <mark key={i} className="rounded-sm bg-accent/20 text-fg">
                          {s.text}
                        </mark>
                      ) : (
                        <span key={i}>{s.text}</span>
                      ),
                    )}
                  </span>
                </div>
                )}
              </li>
              ),
            )}
          </ol>
        </section>
      ))}
    </div>
  );
}
