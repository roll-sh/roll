import { HorizonMark } from "@roll/brand";
import { Play } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useDraft } from "@/lib/drafts";
import type { QueryOutput } from "@/lib/roll-api";
import { destructive, redactSql, toCsv } from "@/lib/sql-console";
import { useMarkActions } from "./mark-state";
import { primary } from "./ui";

/** Rows a result shows: past this, it says how many there are. */
const SHOWN_ROWS = 200;

const HISTORY_MAX = 20;
const historyKey = (scope: string) => `roll.sql.history.${scope}`;

/** A statement to start from, and the button that puts it in. */
export type SqlExample = { label: string; sql: string };

/**
 * A SQL console: what's typed (kept as a draft), what ran before (never a password), a question
 * before what can't be undone, and the last statement's rows with the others' counts. `run` is
 * where it goes: an endpoint's `/query` on the Databases page, a preview's branch on its sheet.
 * `scope` keys the draft and the history; `target` is named in the question and the CSV's name.
 */
export function SqlConsole({
  scope,
  target,
  run,
  first,
  examples = [],
  ready = true,
  waking = false,
  className = "flex min-w-0 flex-col rounded-2xl border border-line bg-panel lg:col-span-3",
}: {
  scope: string;
  target: string;
  run: (sql: string) => Promise<QueryOutput>;
  first: string;
  examples?: SqlExample[];
  ready?: boolean;
  /** Its compute is asleep: a run wakes it first. */
  waking?: boolean;
  className?: string;
}) {
  const { setState, play } = useMarkActions();
  // What's typed outlives a visit elsewhere and a branch switch (lib/drafts.ts).
  const [sql, setSql] = useDraft(`sql:${scope}`, () => first);
  // What ran here before, newest first, in this browser: never a password (redactSql).
  const [history, setHistory] = useState<string[]>([]);
  useEffect(() => {
    try {
      const h = JSON.parse(localStorage.getItem(historyKey(scope)) ?? "[]");
      if (Array.isArray(h)) setHistory(h.filter((x): x is string => typeof x === "string").slice(0, HISTORY_MAX));
    } catch {}
  }, [scope]);
  const remember = (text: string) =>
    setHistory((h) => {
      const t = redactSql(text.trim());
      const next = [t, ...h.filter((x) => x !== t)].slice(0, HISTORY_MAX);
      try {
        localStorage.setItem(historyKey(scope), JSON.stringify(next));
      } catch {}
      return next;
    });
  const [running, setRunning] = useState(false);
  const [out, setOut] = useState<QueryOutput | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const ref = useRef<HTMLTextAreaElement>(null);

  const exec = async () => {
    if (!ready || running || !sql.trim()) return;
    // What can't be taken back asks first (Supabase's SQL editor): a drop, a truncate, a delete or
    // update of every row.
    const harm = destructive(sql);
    if (harm.length && !(await confirmAction(`Run it? This query ${harm.join(", ")} on ${target}, and it can't be undone (a restore point can bring the branch back).`, { action: "Run", danger: true }))) return;
    remember(sql);
    setRunning(true);
    setErr(null);
    setState("thinking");
    try {
      setOut(await run(sql));
      play([["success", 1200]]);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setOut(null);
      play([["error", 1400]]);
    } finally {
      setRunning(false);
    }
  };

  const last = out?.results.findLast((r) => r.columns.length > 0) ?? null;

  return (
    <section className={className}>
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">SQL</h2>
        <div className="flex items-center gap-1">
          {history.length > 0 && (
            <select
              aria-label="Run before"
              value=""
              onChange={(e) => {
                if (e.target.value) setSql(e.target.value);
                ref.current?.focus();
              }}
              className="h-6 max-w-40 rounded border border-line bg-panel px-1 font-mono text-[11px] text-subtle outline-none hover:text-fg"
            >
              <option value="">History</option>
              {history.map((h) => (
                <option key={h} value={h}>
                  {h.replace(/\s+/g, " ").slice(0, 80)}
                </option>
              ))}
            </select>
          )}
          {examples.map((e) => (
            <button key={e.sql} onClick={() => setSql(e.sql)} className="inline-flex min-h-6 items-center rounded px-1.5 font-mono text-[11px] text-subtle hover:text-fg">
              {e.label}
            </button>
          ))}
        </div>
      </div>
      <div className="relative">
        <textarea
          ref={ref}
          value={sql}
          aria-label="SQL"
          spellCheck={false}
          onChange={(e) => setSql(e.target.value)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
              e.preventDefault();
              exec();
            }
          }}
          rows={4}
          className="block w-full resize-y bg-transparent px-5 py-4 font-mono text-[12px] leading-relaxed outline-none"
        />
        <button onClick={exec} disabled={running || !ready} className={`${primary} absolute right-4 bottom-3`}>
          {running ? (
            <>
              <HorizonMark state="thinking" size={14} interactive={false} /> Running
            </>
          ) : (
            <>
              <Play className="size-3.5" /> Run <kbd className="font-mono text-[10px] opacity-60">⌘↵</kbd>
            </>
          )}
        </button>
      </div>
      <div className="min-h-24 border-t border-line">
        {running && waking && (
          <p className="px-5 py-3 text-[12px] text-subtle">
            <span className="shimmer">Waking compute from zero…</span>
          </p>
        )}
        {err && <p className="rise px-5 py-3 font-mono text-[12px] text-danger">{err}</p>}
        {out && (
          <div className="rise">
            {out.notices?.map((n, i) => (
              <p key={i} className="border-b border-line px-5 py-2 text-[12px] leading-relaxed text-muted">
                {n}
              </p>
            ))}
            {last ? (
              <div className="max-h-72 overflow-auto">
                <table className="w-full text-left font-mono text-[11px]">
                  <thead className="sticky top-0 bg-panel">
                    <tr>
                      {last.columns.map((c, i) => (
                        <th key={i} className="border-b border-line px-5 py-2 font-medium text-muted">
                          {c}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {last.rows.slice(0, SHOWN_ROWS).map((r, i) => (
                      <tr key={i} className="border-b border-line last:border-0">
                        {r.map((v, j) => (
                          <td key={j} title={v ?? undefined} className="max-w-xs truncate px-5 py-1.5">
                            {v ?? <span className="text-subtle">null</span>}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : null}
            {last && last.rows.length > 0 && (
              <div className="flex items-center justify-end border-t border-line px-5 py-1.5">
                <button
                  type="button"
                  onClick={() => {
                    // Every row the query answered, not only those shown.
                    const url = URL.createObjectURL(new Blob([toCsv(last.columns, last.rows)], { type: "text/csv" }));
                    const a = document.createElement("a");
                    a.href = url;
                    a.download = `${target}-query.csv`;
                    a.click();
                    setTimeout(() => URL.revokeObjectURL(url), 1000);
                  }}
                  className="text-[11.5px] text-subtle hover:text-fg"
                >
                  Download {last.rows.length.toLocaleString()} {last.rows.length === 1 ? "row" : "rows"} as CSV
                </button>
              </div>
            )}
            {last && last.rows.length > SHOWN_ROWS && (
              <p className="border-t border-line px-5 py-2 text-[11px] text-muted">
                Showing the first {SHOWN_ROWS} of {last.rows.length.toLocaleString()} rows: add a <span className="font-mono">limit</span> or a <span className="font-mono">where</span> to see others.
              </p>
            )}
            {out.cut && (
              <p className="border-t border-line px-5 py-2 text-[11px] text-muted">
                Cut short: only the first rows came back. Add a <span className="font-mono">limit</span> or a <span className="font-mono">where</span> to see others.
              </p>
            )}
            {out.results.filter((r) => r.columns.length > 0).length > 1 && <p className="border-t border-line px-5 py-2 text-[11px] text-subtle">The last statement's rows; the others' counts below.</p>}
            <p className="px-5 py-2 text-[11px] text-subtle">
              {out.results.map((r) => `${r.affected} row${r.affected === 1 ? "" : "s"}`).join(" · ") || "ok"} ·{" "}
              {out.took_ms} ms
              {out.ran_as ? (
                <>
                  {" "}
                  · as <span className="font-mono">{out.ran_as}</span>, the branch's own role
                </>
              ) : null}
            </p>
          </div>
        )}
      </div>
    </section>
  );
}
