import { ArrowDown, ArrowUp, ChevronLeft, ChevronRight, Download, KeyRound, ListFilter, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { appsApi, type BrowseFilter, type BrowseOp, type TemplateField, type TemplateQuery } from "@/lib/apps-api";
import { browseOf, hasKeyHint, kindOf, MAX_FILTERS, OPS, opsFor, PAGE, referencedView, sortedBy, type TableView, takesValue } from "@/lib/apps-browse";
import { btn, input, panel } from "../ui";
import { message } from "./shared";

/** A value as the table shows it: MySQL's and Postgres' strings as they are, MongoDB's others as JSON; null is null. */
export function cell(v: unknown): string | null {
  if (v === null || v === undefined) return null;
  return typeof v === "string" ? v : JSON.stringify(v);
}

const opLabel = (op: BrowseOp) => OPS.find((o) => o.op === op)?.label ?? op;

/**
 * One table a page at a time (Supabase's table editor, Railway's data view; README "Data tab"):
 * each header shows its column's type and sorts by it on a click (Shift: beside the others), the
 * bar above adds filters that suit each type, a foreign key's cell opens the row it references,
 * and the pager moves 100 rows (of `estimate`, the table's, while nothing filters it). It sends
 * `browse` and roll builds the read; read-only, as the tab is. The view is `view`, kept in the URL
 * by whoever holds it (`onView`). A foreign key's cell is plain text when `opens` says its table
 * isn't one the reader can open (none: every one).
 */
export function TableBrowser({ service, env, source, view, onView, estimate, opens }: { service: string; env: string; source?: `pg:${string}`; view: TableView; onView: (v: TableView) => void; estimate?: number | null; opens?: (v: TableView) => boolean }) {
  const [answer, setAnswer] = useState<TemplateQuery | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [columns, setColumns] = useState<string[]>([]);
  const [fields, setFields] = useState<Map<string, TemplateField>>(new Map());
  // A collection's fields are those its first 100 documents have (README "Data tab").
  const [template, setTemplate] = useState<string>();
  const last = useRef(0);
  const ask = JSON.stringify(browseOf(view));
  useEffect(() => {
    const n = ++last.current;
    setLoading(true);
    appsApi.templateQuery(service, env, { browse: browseOf(view), ...(source ? { source } : {}) }, PAGE).then(
      (a) => {
        if (n !== last.current) return;
        setAnswer(a);
        setError(null);
        setLoading(false);
      },
      (e: unknown) => {
        if (n !== last.current) return;
        setError(message(e));
        setLoading(false);
      },
    );
  }, [service, env, source, ask]);
  // The table's columns for the filter's picker (a page with no rows names none), and what each is.
  useEffect(() => {
    setColumns([]);
    setFields(new Map());
    appsApi.templateColumns(service, env, view.table, source ? { source, schema: view.db } : { database: view.db }).then(
      (c) => {
        setColumns(c.columns);
        setFields(new Map((c.fields ?? []).map((f) => [f.name, f])));
        setTemplate(c.template);
      },
      () => setColumns([]),
    );
  }, [service, env, source, view.db, view.table]);
  const shown = answer?.columns.length ? answer.columns : columns;
  const picks = columns.length ? columns : shown;
  const download = async (format: "csv" | "json") => {
    setError(null);
    try {
      const blob = await appsApi.downloadQuery(service, env, { browse: browseOf(view, true), ...(source ? { source } : {}) }, format);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${view.table.replace(/[^\w-]+/g, "-") || "table"}.${format}`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch (e) {
      setError(message(e));
    }
  };
  const filtered = (filters: BrowseFilter[]) => onView({ ...view, filters, page: 1 });
  const first = (view.page - 1) * PAGE;
  const n = answer?.rows.length ?? 0;
  return (
    <section className={`${panel} overflow-hidden`} aria-label={`${view.table}'s rows`} aria-busy={loading}>
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2">
        <span className="mr-1 font-mono text-[13px]">
          <span className="text-subtle">{view.db}.</span>
          {view.table}
        </span>
        {view.filters.map((f, i) => (
          <span key={i} className="inline-flex max-w-[20rem] items-center gap-1 rounded-md border border-line py-0.5 pl-2 pr-1 font-mono text-[12px]">
            <span className="min-w-0 truncate" title={`${f.column} ${opLabel(f.op)}${takesValue(f.op) ? ` ${f.value ?? ""}` : ""}`}>
              {f.column} <span className="text-subtle">{opLabel(f.op)}</span>
              {takesValue(f.op) && ` ${f.value ?? ""}`}
            </span>
            <button type="button" aria-label={`Remove the filter on ${f.column}`} className="text-subtle transition hover:text-fg" onClick={() => filtered(view.filters.filter((_, j) => j !== i))}>
              <X className="size-3.5" strokeWidth={1.5} />
            </button>
          </span>
        ))}
        {view.filters.length < MAX_FILTERS && <AddFilter columns={picks} fields={fields} template={template} onAdd={(f) => filtered([...view.filters, f])} />}
        <span className="ml-auto flex items-center gap-2">
          {(["csv", "json"] as const).map((f) => (
            <button key={f} type="button" className={btn} onClick={() => void download(f)} aria-label={`Download this view as ${f.toUpperCase()}`} title="This view from its first row, up to 50,000 rows">
              <Download className="size-3.5" strokeWidth={1.5} /> {f.toUpperCase()}
            </button>
          ))}
        </span>
      </div>
      {error && <p className="whitespace-pre-wrap break-words px-3 py-2 font-mono text-[12.5px] text-danger">{error}</p>}
      {shown.length > 0 && (n > 0 || !loading) ? (
        <div className={`max-h-[36rem] overflow-auto transition-opacity duration-150 ${loading ? "opacity-60" : ""}`}>
          <table className="w-full border-collapse font-mono text-[12.5px]">
            <thead className="sticky top-0 bg-panel">
              <tr className="border-b border-line">
                {shown.map((c) => {
                  const at = view.sort.findIndex((s) => s.column === c);
                  const s = at >= 0 ? view.sort[at] : null;
                  const f = fields.get(c);
                  return (
                    <th key={c} scope="col" aria-sort={s ? (s.desc ? "descending" : "ascending") : "none"} className="whitespace-nowrap p-0 text-left align-top font-normal">
                      <button
                        type="button"
                        title="Sort by it (Shift: beside the others)"
                        onClick={(e) => onView(sortedBy(view, c, e.shiftKey))}
                        className={`flex w-full flex-col items-start px-3 py-2 transition-colors ${s ? "text-fg" : "text-muted hover:text-fg"}`}
                      >
                        <span className="inline-flex items-center gap-1">
                          {f?.primary_key && <KeyRound className="size-3.5 text-subtle" strokeWidth={1.5} aria-label="primary key" />}
                          {c}
                          {s && (s.desc ? <ArrowDown className="size-3.5" strokeWidth={1.5} /> : <ArrowUp className="size-3.5" strokeWidth={1.5} />)}
                          {s && view.sort.length > 1 && <span className="text-[10.5px] tabular-nums text-subtle">{at + 1}</span>}
                        </span>
                        {f?.type && (
                          <span aria-hidden className="max-w-[16rem] truncate text-[10.5px] text-subtle">
                            {f.type}
                          </span>
                        )}
                      </button>
                    </th>
                  );
                })}
              </tr>
            </thead>
            <tbody>
              {answer?.rows.map((r, i) => (
                <tr key={i} className="border-b border-line last:border-0">
                  {r.map((v, j) => {
                    const t = cell(v);
                    const ref = fields.get(shown[j])?.references;
                    const to = ref && t !== null ? referencedView(view, ref, t) : null;
                    return (
                      <td key={j} title={t ?? undefined} className="max-w-[28rem] truncate px-3 py-1.5 align-top">
                        {t === null ? (
                          <span className="text-subtle">NULL</span>
                        ) : ref && to && opens && !opens(to) ? (
                          <span title={`in ${to.db}.${to.table}, which this view can't open`}>{t}</span>
                        ) : ref && to ? (
                          <button type="button" className="max-w-full truncate text-left text-accent hover:underline" title={`Open ${ref.table} where ${ref.column} = ${t}`} onClick={() => onView(to)}>
                            {t}
                          </button>
                        ) : (
                          t
                        )}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
          {n === 0 && <p className="px-3 py-4 text-[13px] text-muted">{view.filters.length ? "No rows match." : view.page > 1 ? "No rows on this page." : "No rows."}</p>}
        </div>
      ) : (
        <p className="px-3 py-4 text-[13px] text-muted">{loading ? "Reading its rows, waking it if it's asleep…" : "No rows."}</p>
      )}
      <div className="flex items-center gap-3 border-t border-line px-3 py-2 text-[12px] text-subtle">
        <span className="tabular-nums">
          {n > 0 ? `rows ${(first + 1).toLocaleString()}–${(first + n).toLocaleString()}` : `page ${view.page}`}
          {n > 0 && estimate != null && view.filters.length === 0 && ` of ~${Math.max(estimate, first + n).toLocaleString()}`}
          {answer?.cut === "bytes" && ", cut at 1 MiB of output"}
          {answer && ` · ${answer.took_ms} ms`}
        </span>
        <span className="ml-auto flex gap-1">
          <button type="button" className={btn} aria-label="Previous page" disabled={loading || view.page <= 1} onClick={() => onView({ ...view, page: view.page - 1 })}>
            <ChevronLeft className="size-3.5" strokeWidth={1.5} />
          </button>
          <button type="button" className={btn} aria-label="Next page" disabled={loading || answer?.cut !== "rows"} onClick={() => onView({ ...view, page: view.page + 1 })}>
            <ChevronRight className="size-3.5" strokeWidth={1.5} />
          </button>
        </span>
      </div>
    </section>
  );
}

/** "Filter" and its picker (a `pop`): a column, how it compares (as its type allows), and a value where one's needed (a date's in a date input). */
function AddFilter({ columns, fields, template, onAdd }: { columns: string[]; fields: Map<string, TemplateField>; template?: string; onAdd: (f: BrowseFilter) => void }) {
  const [open, setOpen] = useState(false);
  const [column, setColumn] = useState("");
  const [picked, setOp] = useState<BrowseOp>("eq");
  const [value, setValue] = useState("");
  const field = fields.get(column);
  const ops = opsFor(field, template);
  // A column of another type keeps no operator it doesn't take.
  const op = ops.includes(picked) ? picked : ops[0];
  const kind = field && kindOf(field, template);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    setColumn((c) => (columns.includes(c) ? c : (columns[0] ?? "")));
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open, columns]);
  const add = () => {
    if (!column) return;
    onAdd(takesValue(op) ? { column, op, value } : { column, op });
    setValue("");
    setOpen(false);
  };
  const select = "h-7 rounded-md border border-line bg-panel px-1.5 text-[12px] outline-none focus:border-line-2";
  return (
    <div ref={box} className="relative">
      <button type="button" className="inline-flex min-h-6 items-center gap-1 rounded-md px-1.5 text-[12px] text-muted transition hover:text-fg" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        <ListFilter className="size-3.5" strokeWidth={1.5} /> Filter
      </button>
      {open && (
        <form
          className="pop pop-in absolute left-0 top-full z-20 mt-1 flex w-80 max-w-[calc(100vw-2rem)] flex-col gap-2 rounded-lg p-2.5"
          style={{ transformOrigin: "top left" }}
          aria-label="Add a filter"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <div className="flex gap-1.5">
            <select
              aria-label="Column"
              className={`${select} min-w-0 flex-1 font-mono`}
              value={column}
              onChange={(e) => {
                setColumn(e.target.value);
                // Its type's first way to compare (a date's `before`), and no value of the old kind.
                setOp(opsFor(fields.get(e.target.value), template)[0]);
                setValue("");
              }}
            >
              {columns.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
            <select aria-label="Compare" className={select} value={op} onChange={(e) => setOp(e.target.value as BrowseOp)}>
              {ops.map((o) => (
                <option key={o} value={o}>
                  {opLabel(o)}
                </option>
              ))}
            </select>
          </div>
          {takesValue(op) && (
            <input
              key={kind === "date" || kind === "timestamp" ? kind : "text"}
              autoFocus
              aria-label={op === "has_key" ? "Key" : "Value"}
              title={op === "has_key" ? hasKeyHint(template) : undefined}
              type={kind === "date" ? "date" : kind === "timestamp" ? "datetime-local" : "text"}
              step={kind === "timestamp" ? 1 : undefined}
              className={`${input} py-1 font-mono text-[12px]`}
              value={value}
              onChange={(e) => setValue(e.target.value)}
              placeholder={op === "has_key" ? "Key" : "Value"}
              maxLength={4096}
            />
          )}
          <div className="flex items-center gap-2">
            <span className="mr-auto text-[11px] text-subtle">Every filter must match.{template === "mongodb" && " Fields of its first 100 documents."}</span>
            <button type="submit" className={btn} disabled={!column}>
              Add filter
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
