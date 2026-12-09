import { ArrowDown, ArrowUp, ChevronLeft, ChevronRight, Columns3, Pencil, Plus, RefreshCw, Search, SquareTerminal, Trash2, X } from "lucide-react";
import { Fragment, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatBytes } from "@/lib/roll-api";
import { esJson, esRaw, formatCount, indexPath, type SearchCluster, type SearchIndex } from "@/lib/search-api";
import { mappingFields } from "@/lib/search-console";
import {
  idProblem,
  cellText,
  columnsOf,
  deleteRequest,
  formatJson,
  hitSources,
  mappingNotes,
  mappingRows,
  nextSort,
  parseDocument,
  sortClause,
  sortField,
  TIME_PRESETS,
  timeBuckets,
  timeFieldOf,
  timeFilter,
  sourceCells,
  toggleColumn,
  visibleColumns,
  writeRequest,
  type MappedField,
  type TableSort,
  type TimeBucket,
  type TimeRange,
} from "@/lib/search-docs";
import { Segmented } from "../redis/shared";
import { btn, Confirm, Connecting, CopyButton, input, Panel, pressable, primary, useCopy } from "../ui";
import { JsonText } from "./json-view";

/** Documents per page of the browser. */
const PAGE = 20;

type View = "documents" | "mapping" | "settings";

interface Hit {
  _index: string;
  _id: string;
  _score: number | null;
  _routing?: string;
  /** The hit's `_source` exactly as the response holds it (never re-encoded). */
  source?: string;
}

interface SearchResponse {
  took: number;
  hits: { total?: { value: number; relation: "eq" | "gte" }; hits: Omit<Hit, "source">[] };
}

interface SearchResult {
  took: number;
  total?: { value: number; relation: "eq" | "gte" };
  hits: Hit[];
}

/**
 * The request the documents view sends, also offered as a console request. On a time-based index
 * (`time`) it keeps to the time range, sorts newest first unless a column sorts, and the first
 * page counts documents over time (`auto_date_histogram`, counted from the points tree).
 */
export function documentsQuery(q: string, from: number, sort: TableSort | null = null, time: { field: string; range: TimeRange } | null = null) {
  const text = q.trim() ? { query_string: { query: q.trim() } } : { match_all: {} };
  const filter = time ? timeFilter(time.field, time.range) : null;
  const query = filter ? { bool: { must: [text], filter: [filter] } } : text;
  const s = sortClause(sort) ?? (time ? [{ [time.field]: "desc" }] : null);
  return {
    query,
    from,
    size: PAGE,
    track_total_hits: true,
    ...(s ? { sort: s } : {}),
    ...(time && from === 0 ? { aggs: { over_time: { auto_date_histogram: { field: time.field, buckets: 60 } } } } : {}),
  };
}

/** Columns picked for an index's table, kept in the browser per cluster and index. */
function columnsKey(cluster: string, index: string) {
  return `roll.search.columns.${cluster}/${index}`;
}

function loadColumns(key: string): string[] | null {
  try {
    const v = JSON.parse(window.localStorage.getItem(key) ?? "null");
    return Array.isArray(v) && v.every((c) => typeof c === "string") ? v : null;
  } catch {
    return null;
  }
}

function saveColumns(key: string, cols: string[] | null) {
  try {
    if (cols && cols.length) window.localStorage.setItem(key, JSON.stringify(cols));
    else window.localStorage.removeItem(key);
  } catch {
    // Storage full or disabled: the pick lasts for this view only.
  }
}

/** The column picker: every path of the page and every mapped leaf field, the shown ones first. */
function ColumnPicker({ shown, available, onChange, onReset }: { shown: string[]; available: string[]; onChange: (cols: string[]) => void; onReset: () => void }) {
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", close);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", close);
      document.removeEventListener("keydown", esc);
    };
  }, [open]);
  const all = [...shown, ...available.filter((c) => !shown.includes(c))];
  const f = filter.trim().toLowerCase();
  const list = f ? all.filter((c) => c.toLowerCase().includes(f)) : all;
  return (
    <div ref={ref} className="relative">
      <button type="button" onClick={() => setOpen((o) => !o)} className={btn} aria-expanded={open} title="Choose the table's columns">
        <Columns3 className="size-3.5" strokeWidth={1.5} /> Columns
      </button>
      {open && (
        <div className="rise absolute right-0 z-20 mt-1 w-64 rounded-lg border border-line bg-panel p-2 text-[12px]">
          <input
            autoFocus
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="Filter fields"
            spellCheck={false}
            className={`${input} mb-1.5 w-full font-mono text-[11px]`}
          />
          <ul className="max-h-64 overflow-y-auto">
            {list.map((c) => (
              <li key={c}>
                <label className="flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 transition hover:bg-panel-2">
                  <input type="checkbox" checked={shown.includes(c)} onChange={() => onChange(toggleColumn(shown, c))} className="accent-accent" />
                  <span className="truncate font-mono text-[11px]" title={c}>
                    {c}
                  </span>
                </label>
              </li>
            ))}
            {list.length === 0 && <li className="px-1.5 py-1 text-subtle">No field matches.</li>}
          </ul>
          <button type="button" onClick={onReset} className="mt-1.5 w-full rounded px-1.5 py-1 text-left text-muted transition hover:bg-panel-2 hover:text-fg">
            Reset to the most common fields
          </button>
        </div>
      )}
    </div>
  );
}

/** One index: its documents (paged `_search`), mapping and settings, refresh and delete. */
export function IndexBrowser({
  cluster,
  index,
  onClose,
  onDeleted,
  onChanged,
  onOpenConsole,
}: {
  cluster: SearchCluster;
  index: SearchIndex;
  onClose: () => void;
  onDeleted: () => void;
  /** Documents were written: the index's figures changed. */
  onChanged: () => void;
  onOpenConsole: (text: string) => void;
}) {
  const [view, setView] = useState<View>("documents");
  const [deleting, setDeleting] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const [generation, setGeneration] = useState(0);
  const path = indexPath(index.index);

  const act = async (name: string, f: () => Promise<unknown>, done: string) => {
    setBusy(name);
    try {
      await f();
      setNote({ ok: true, text: done });
      return true;
    } catch (e) {
      setNote({ ok: false, text: e instanceof Error ? e.message : String(e) });
      return false;
    } finally {
      setBusy(null);
    }
  };

  return (
    <Panel
      title={
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate font-mono text-[13px]">{index.index}</span>
          <span className="hidden shrink-0 font-mono text-[11px] text-subtle sm:inline">
            {formatCount(index.docs)} docs · {formatBytes(index.size_bytes)}
          </span>
        </span>
      }
      aside={
        <span className="flex shrink-0 items-center gap-2">
          <button
            onClick={async () => {
              if (await act("refresh", () => esJson(cluster.id, "POST", `${path}/_refresh`), "Refreshed: recent writes are searchable.")) {
                setGeneration((g) => g + 1);
                onChanged();
              }
            }}
            disabled={busy !== null}
            className={btn}
            title="POST /<index>/_refresh"
          >
            <RefreshCw className={`size-3.5 ${busy === "refresh" ? "animate-spin motion-reduce:animate-none" : ""}`} /> Refresh
          </button>
          <button onClick={() => setDeleting(true)} disabled={busy !== null} className={`${btn} hover:border-danger/50 hover:text-danger`}>
            <Trash2 className="size-3.5" /> Delete
          </button>
          <button onClick={onClose} className={btn} aria-label="Close index">
            <X className="size-3.5" />
          </button>
        </span>
      }
      className="rise"
    >
      {deleting && (
        <div className="border-b border-line px-5 py-4">
          <Confirm
            word={index.index}
            action="Delete index"
            busy={busy === "delete"}
            onCancel={() => setDeleting(false)}
            onConfirm={async () => {
              if (await act("delete", () => esJson(cluster.id, "DELETE", path), `Deleted ${index.index}.`)) onDeleted();
              setDeleting(false);
            }}
          >
            Deletes the index and its documents. Branches made before now keep their copy.
          </Confirm>
        </div>
      )}
      {note && (
        <p className={`rise border-b border-line px-5 py-2 text-[12px] ${note.ok ? "text-muted" : "text-danger"}`}>{note.text}</p>
      )}
      <div className="border-b border-line px-5 py-3">
        <div className="w-72 max-w-full">
          <Segmented
            value={view}
            options={[
              { label: "documents", value: "documents" },
              { label: "mapping", value: "mapping" },
              { label: "settings", value: "settings" },
            ]}
            onChange={setView}
          />
        </div>
      </div>
      {view === "documents" && <Documents key={generation} cluster={cluster} index={index.index} onChanged={onChanged} onOpenConsole={onOpenConsole} />}
      {view === "mapping" && <MappingView cluster={cluster} path={`${path}/_mapping`} onOpenConsole={onOpenConsole} />}
      {view === "settings" && <JsonDoc cluster={cluster} path={`${path}/_settings`} onOpenConsole={onOpenConsole} />}
    </Panel>
  );
}

/** The text of one GET, reloaded when the path changes. */
function useGet(cluster: string, path: string) {
  const [text, setText] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    setText(null);
    setErr(null);
    esRaw(cluster, "GET", path).then(
      (r) => alive && setText(r.text),
      (e) => alive && setErr(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [cluster, path]);
  return { text, err };
}

/** Copy and open-in-console buttons of a GET's view. */
function DocTools({ path, text, onOpenConsole }: { path: string; text: string | null; onOpenConsole: (text: string) => void }) {
  const { copied, copy } = useCopy();
  return (
    <span className="flex gap-1">
      {text && <CopyButton id="doc" text={text} copied={copied} onCopy={copy} />}
      <button onClick={() => onOpenConsole(`GET ${path}`)} className="inline-flex min-h-6 min-w-6 items-center justify-center rounded-md text-subtle transition hover:text-fg" title="Open in console">
        <SquareTerminal className="size-3.5" />
      </button>
    </span>
  );
}

function Loading({ err }: { err: string | null }) {
  return err ? (
    <p className="px-5 py-4 text-[13px] text-danger">{err}</p>
  ) : (
    <div className="px-5 py-4 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
  );
}

/** Pretty JSON of one GET (settings, a document). */
export function JsonDoc({ cluster, path, onOpenConsole }: { cluster: SearchCluster; path: string; onOpenConsole: (text: string) => void }) {
  const { text, err } = useGet(cluster.id, path);
  const pretty = useMemo(() => (text === null ? null : formatJson(text)), [text]);
  return (
    <div className="relative">
      <div className="absolute top-3 right-4">
        <DocTools path={path} text={pretty} onOpenConsole={onOpenConsole} />
      </div>
      {pretty === null ? (
        <Loading err={err} />
      ) : (
        <pre className="rise max-h-[32rem] overflow-auto px-5 py-4 font-mono text-[12px] leading-relaxed">
          <JsonText text={pretty} />
        </pre>
      )}
    </div>
  );
}

/** An index's mapping: its fields as a table (type, and what changes how each is indexed), or the JSON. */
function MappingView({ cluster, path, onOpenConsole }: { cluster: SearchCluster; path: string; onOpenConsole: (text: string) => void }) {
  const { text, err } = useGet(cluster.id, path);
  const [raw, setRaw] = useState(false);
  const [filter, setFilter] = useState("");
  const pretty = useMemo(() => (text === null ? null : formatJson(text)), [text]);
  const parsed = useMemo(() => {
    if (text === null) return null;
    try {
      const resp: unknown = JSON.parse(text);
      return { rows: mappingRows(resp), notes: mappingNotes(resp) };
    } catch {
      return { rows: [], notes: [] };
    }
  }, [text]);
  const q = filter.trim().toLowerCase();
  const rows = parsed ? (q ? parsed.rows.filter((r) => r.name.toLowerCase().includes(q) || r.type.includes(q)) : parsed.rows) : [];

  return (
    <div>
      <div className="flex flex-wrap items-center gap-3 px-5 pt-3">
        <div className="w-36">
          <Segmented
            value={raw ? "json" : "fields"}
            options={[
              { label: "fields", value: "fields" },
              { label: "json", value: "json" },
            ]}
            onChange={(v) => setRaw(v === "json")}
          />
        </div>
        {!raw && parsed && parsed.rows.length > 12 && (
          <input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder="Filter fields" className={`${input} w-48`} aria-label="Filter fields" />
        )}
        {!raw && parsed?.notes.map((n) => (
          <span key={n} className="font-mono text-[11px] text-subtle">
            {n}
          </span>
        ))}
        <span className="ml-auto">
          <DocTools path={path} text={pretty} onOpenConsole={onOpenConsole} />
        </span>
      </div>
      {pretty === null || parsed === null ? (
        <Loading err={err} />
      ) : raw ? (
        <pre className="rise max-h-[32rem] overflow-auto px-5 py-4 font-mono text-[12px] leading-relaxed">
          <JsonText text={pretty} />
        </pre>
      ) : parsed.rows.length === 0 ? (
        <p className="px-5 py-4 text-[13px] text-muted">No fields mapped yet: the first document maps its fields (unless dynamic mapping is off).</p>
      ) : (
        <div className="rise max-h-[32rem] overflow-auto px-5 py-3">
          <table className="w-full text-[13px]">
            <thead className="sticky top-0 bg-panel text-left text-[11px] text-subtle">
              <tr className="border-b border-line">
                <th className="py-2 pr-3 font-normal">Field</th>
                <th className="py-2 pr-3 font-normal">Type</th>
                <th className="py-2 font-normal">Details</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={`${r.runtime ? "rt:" : ""}${r.name}`} className="border-b border-line last:border-0 align-top">
                  <td className="py-1.5 pr-3 font-mono text-[12px]" style={q ? undefined : { paddingLeft: `${r.depth * 14}px` }}>
                    <span className={r.multi ? "text-muted" : undefined}>{q || r.depth === 0 ? r.name : r.name.slice(r.name.lastIndexOf(".") + 1)}</span>
                  </td>
                  <td className="whitespace-nowrap py-1.5 pr-3 font-mono text-[12px] text-muted">
                    {r.type}
                    {r.runtime && <span className="text-subtle"> · runtime</span>}
                  </td>
                  <td className="py-1.5 text-[12px] text-muted">{r.notes.join(" · ")}</td>
                </tr>
              ))}
              {rows.length === 0 && (
                <tr>
                  <td colSpan={3} className="py-3 text-muted">
                    No field matches.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

/** One line of a document's source, for the collapsed row. */
function preview(source: string | undefined) {
  if (source === undefined) return "(no _source)";
  const s = readableEscapes(formatJson(source, 0));
  return s.length > 240 ? `${s.slice(0, 240)}…` : s;
}

/** `\u00e9` as `é` in a one-line preview (the document itself is shown as stored): printable
 * characters only; control characters, surrogates and an escaped backslash before a `u` stay. */
function readableEscapes(s: string) {
  return s.replace(/(?<!\\)((?:\\\\)*)\\u([0-9a-fA-F]{4})/g, (m, before: string, hex: string) => {
    const c = parseInt(hex, 16);
    return c < 0x20 || (c >= 0xd800 && c <= 0xdfff) || c === 0x22 || c === 0x5c ? m : before + String.fromCharCode(c);
  });
}

type Layout = "rows" | "table";

function Documents({
  cluster,
  index,
  onChanged,
  onOpenConsole,
}: {
  cluster: SearchCluster;
  index: string;
  onChanged: () => void;
  onOpenConsole: (text: string) => void;
}) {
  const [q, setQ] = useState("");
  const [applied, setApplied] = useState("");
  const [from, setFrom] = useState(0);
  const [result, setResult] = useState<SearchResult | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [layout, setLayout] = useState<Layout>("rows");
  const [adding, setAdding] = useState(false);
  const [sort, setSort] = useState<TableSort | null>(null);
  const [fields, setFields] = useState<MappedField[] | null>(null);
  const [range, setRange] = useState<TimeRange>({ last: null });
  const [buckets, setBuckets] = useState<TimeBucket[]>([]);
  const colKey = columnsKey(cluster.id, index);
  const [picked, setPicked] = useState<string[] | null>(null);

  // The pick is the browser's, so read it after mounting (the server render has none).
  useEffect(() => {
    setPicked(loadColumns(colKey));
  }, [colKey]);

  // The mapping says which columns can sort (and by which field), offers fields the page lacks,
  // and whether the index is browsed by time. The first search waits for it.
  useEffect(() => {
    let live = true;
    esJson(cluster.id, "GET", `${indexPath(index)}/_mapping`).then(
      (m) => live && setFields(mappingFields(m)),
      () => live && setFields([]),
    );
    return () => {
      live = false;
    };
  }, [cluster.id, index]);
  const timeField = useMemo(() => (fields ? timeFieldOf(fields) : null), [fields]);
  const time = useMemo(() => (timeField ? { field: timeField, range } : null), [timeField, range]);

  const load = useCallback(async () => {
    if (fields === null) return;
    setLoading(true);
    try {
      const r = await esRaw<SearchResponse>(cluster.id, "POST", `${indexPath(index)}/_search`, documentsQuery(applied, from, sort, time));
      const sources = hitSources(r.text);
      setResult({ took: r.value.took, total: r.value.hits.total, hits: r.value.hits.hits.map((h, i) => ({ ...h, source: sources[i] })) });
      if (time && from === 0) setBuckets(timeBuckets(r.value));
      setErr(null);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setResult(null);
    } finally {
      setLoading(false);
    }
  }, [cluster.id, index, applied, from, sort, time, fields]);

  useEffect(() => {
    load();
  }, [load]);

  const total = result?.total;
  const hits = result?.hits ?? [];
  const last = from + hits.length;
  const consoleText = `POST ${indexPath(index)}/_search\n${JSON.stringify(documentsQuery(applied, from, sort, time), null, 2)}`;
  const cells = useMemo(() => (layout === "table" ? hits.map((h) => sourceCells(h.source)) : []), [layout, hits]);
  const pagePaths = useMemo(() => columnsOf(cells.map((c) => c.keys()), Infinity), [cells]);
  const columns = visibleColumns(picked, pagePaths);
  // Mapped leaves the page has no value for yet. Objects aren't columns, and neither are
  // multi-fields (`title.keyword`): they index the parent's value, `_source` has none of their own.
  const available = useMemo(() => {
    const leafTypes = new Map((fields ?? []).map((f) => [f.name, f.type]));
    const isMultiField = (name: string) => {
      for (let i = name.lastIndexOf("."); i > 0; i = name.lastIndexOf(".", i - 1)) {
        const t = leafTypes.get(name.slice(0, i));
        if (t && t !== "object" && t !== "nested") return true;
      }
      return false;
    };
    const mapped = (fields ?? []).filter((f) => f.type !== "object" && f.type !== "nested" && !pagePaths.includes(f.name) && !isMultiField(f.name)).map((f) => f.name);
    return [...pagePaths, ...mapped];
  }, [pagePaths, fields]);
  const pick = (cols: string[] | null) => {
    setPicked(cols && cols.length ? cols : null);
    saveColumns(colKey, cols);
  };
  const sortBy = (column: string, field: string) => {
    setFrom(0);
    setSort((s) => nextSort(s, column, field));
  };

  const expanded = (h: Hit) => (
    <SourceView
      cluster={cluster}
      hit={h}
      onOpenConsole={onOpenConsole}
      onChanged={() => {
        setOpen(null);
        load();
        onChanged();
      }}
    />
  );

  return (
    <div>
      <form
        className="flex flex-wrap items-center gap-2 border-b border-line px-5 py-3"
        onSubmit={(e) => {
          e.preventDefault();
          setFrom(0);
          setApplied(q);
          if (q === applied && from === 0) load();
        }}
      >
        {/* A row of its own on a phone, where the buttons would squeeze it to its icon. */}
        <div className="relative min-w-0 flex-1 basis-full sm:basis-0">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-subtle" />
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Query string, e.g. title:shoes AND price:<100 (empty: all documents)"
            spellCheck={false}
            className={`${input} w-full pl-8 font-mono text-[12px]`}
          />
        </div>
        <button type="submit" disabled={loading} className={btn}>
          Search
        </button>
        <div className="w-32">
          <Segmented
            value={layout}
            options={[
              { label: "rows", value: "rows" },
              { label: "table", value: "table" },
            ]}
            onChange={setLayout}
          />
        </div>
        {layout === "table" && <ColumnPicker shown={columns} available={available} onChange={pick} onReset={() => pick(null)} />}
        <button type="button" onClick={() => setAdding((a) => !a)} className={btn} title="Index a new document">
          <Plus className="size-3.5" /> Add
        </button>
        <button type="button" onClick={() => onOpenConsole(consoleText)} className={btn} title="Open this search in the console">
          <SquareTerminal className="size-3.5" /> Console
        </button>
      </form>
      {adding && (
        <DocEditor
          title="New document"
          initial={"{\n  \n}"}
          withId
          onCancel={() => setAdding(false)}
          onSave={async (id, doc) => {
            const r = writeRequest(index, id, { create: true });
            await esJson(cluster.id, r.method, r.path, doc);
            setAdding(false);
            load();
            onChanged();
          }}
        />
      )}
      {time && (
        <TimeHistogram
          field={time.field}
          range={range}
          buckets={buckets}
          total={result?.total}
          onRange={(r) => {
            setFrom(0);
            setRange(r);
          }}
        />
      )}
      {err ? (
        <p className="px-5 py-4 text-[13px] text-danger">{err}</p>
      ) : !result ? (
        <p className="px-5 py-6 text-[13px] text-subtle">
          <span className="shimmer">Searching…</span>
        </p>
      ) : hits.length === 0 ? (
        <p className="px-5 py-6 text-[13px] text-muted">
          {applied ? "No documents match." : "No documents yet (or none refreshed: writes become searchable after a refresh)."}
        </p>
      ) : layout === "table" ? (
        <div className={`scroll-fade-x overflow-x-auto ${loading ? "opacity-60 transition-opacity" : "transition-opacity"}`}>
          <table className="w-full border-collapse font-mono text-[11px]">
            <thead>
              <tr className="border-b border-line text-left text-subtle">
                <th className="px-5 py-2 font-normal">_id</th>
                {columns.map((c) => {
                  const field = sortField(c, fields ?? []);
                  const active = sort?.column === c ? sort.order : null;
                  return (
                    <th key={c} className="max-w-56 px-3 py-2 font-normal" aria-sort={active === "asc" ? "ascending" : active === "desc" ? "descending" : undefined}>
                      {field ? (
                        <button
                          type="button"
                          onClick={() => sortBy(c, field)}
                          className={`flex max-w-full items-center gap-1 truncate transition hover:text-fg ${active ? "text-accent" : ""}`}
                          title={active === "desc" ? `${c}: sorted descending (click for relevance)` : active === "asc" ? `${c}: sorted ascending` : `Sort by ${field}`}
                        >
                          <span className="truncate">{c}</span>
                          {active === "asc" && <ArrowUp className="size-3.5 shrink-0" strokeWidth={1.5} />}
                          {active === "desc" && <ArrowDown className="size-3.5 shrink-0" strokeWidth={1.5} />}
                        </button>
                      ) : (
                        <span className="block truncate" title={fields?.length ? `${c} (not sortable)` : c}>
                          {c}
                        </span>
                      )}
                    </th>
                  );
                })}
              </tr>
            </thead>
            <tbody>
              {hits.map((h, i) => {
                const key = `${h._index}/${h._id}`;
                const row = cells[i];
                const isOpen = open === key;
                return (
                  <Fragment key={key}>
                    <tr
                      {...pressable(() => setOpen(isOpen ? null : key))}
                      aria-expanded={isOpen}
                      className="cursor-pointer border-b border-line transition hover:bg-panel-2/60"
                    >
                      <td className="max-w-40 truncate px-5 py-1.5 text-fg" title={h._id}>
                        {h._id}
                      </td>
                      {columns.map((c) => {
                        const t = cellText(row?.get(c));
                        return (
                          <td key={c} className="max-w-56 truncate px-3 py-1.5 text-muted" title={t}>
                            {t}
                          </td>
                        );
                      })}
                    </tr>
                    {isOpen && (
                      <tr className="border-b border-line">
                        <td colSpan={columns.length + 1} className="p-0">
                          {expanded(h)}
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      ) : (
        <ul className={loading ? "opacity-60 transition-opacity" : "transition-opacity"}>
          {hits.map((h) => {
            const key = `${h._index}/${h._id}`;
            const isOpen = open === key;
            return (
              <li key={key} className="border-b border-line last:border-0">
                <button
                  onClick={() => setOpen(isOpen ? null : key)}
                  aria-expanded={isOpen}
                  className="flex w-full items-baseline gap-3 px-5 py-2 text-left transition hover:bg-panel-2/60"
                >
                  <span className="w-40 shrink-0 truncate font-mono text-[12px]" title={h._id}>
                    {h._id}
                  </span>
                  <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-subtle">{preview(h.source)}</span>
                  {h._score != null && applied && <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{h._score.toFixed(3)}</span>}
                </button>
                {isOpen && expanded(h)}
              </li>
            );
          })}
        </ul>
      )}
      {result && total && (
        <div className="flex items-center justify-between gap-3 border-t border-line px-5 py-2.5 text-[12px] text-subtle">
          <span className="font-mono tabular-nums">
            {hits.length ? `${formatCount(from + 1)}–${formatCount(last)}` : "0"} of {total.relation === "gte" ? "≥" : ""}
            {formatCount(total.value)} · {result.took} ms
          </span>
          <span className="flex gap-1">
            <button onClick={() => setFrom(Math.max(0, from - PAGE))} disabled={loading || from === 0} className={btn} aria-label="Previous page">
              <ChevronLeft className="size-3.5" />
            </button>
            <button
              onClick={() => setFrom(from + PAGE)}
              disabled={loading || hits.length < PAGE || last >= total.value || last >= 10_000}
              className={btn}
              aria-label="Next page"
            >
              <ChevronRight className="size-3.5" />
            </button>
          </span>
        </div>
      )}
    </div>
  );
}

/** A JSON document typed by hand (new, or an edit of an existing one). */
function DocEditor({
  title,
  initial,
  withId,
  onSave,
  onCancel,
}: {
  title: string;
  initial: string;
  withId?: boolean;
  /** `doc` is the JSON text as typed: sent as is. */
  onSave: (id: string | null, doc: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [text, setText] = useState(initial);
  const [id, setId] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const save = async () => {
    let doc: string;
    try {
      doc = parseDocument(text);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      return;
    }
    const given = withId ? id.trim() || null : null;
    const bad = given === null ? null : idProblem(given);
    if (bad) {
      setErr(bad);
      return;
    }
    setBusy(true);
    setErr(null);
    try {
      await onSave(given, doc);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="rise space-y-2 border-b border-line bg-bg/40 px-5 py-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[12px] text-muted">{title}</span>
        {withId && (
          <input
            value={id}
            onChange={(e) => setId(e.target.value)}
            placeholder="_id (empty: generated)"
            spellCheck={false}
            className={`${input} w-56 font-mono text-[12px]`}
          />
        )}
      </div>
      <textarea
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            save();
          } else if (e.key === "Escape") {
            onCancel();
          }
        }}
        spellCheck={false}
        autoFocus
        aria-label="Document JSON"
        className="min-h-40 w-full resize-y rounded-md border border-line bg-transparent px-3 py-2 font-mono text-[12px] leading-relaxed outline-none focus:border-line-2"
      />
      {err && <p className="text-[12px] text-danger">{err}</p>}
      <div className="flex gap-2">
        <button onClick={save} disabled={busy} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : "Save"}
        </button>
        <button onClick={onCancel} disabled={busy} className={btn}>
          Cancel
        </button>
      </div>
    </div>
  );
}

function SourceView({
  cluster,
  hit,
  onOpenConsole,
  onChanged,
}: {
  cluster: SearchCluster;
  hit: Hit;
  onOpenConsole: (text: string) => void;
  onChanged: () => void;
}) {
  const { copied, copy } = useCopy();
  const [mode, setMode] = useState<"view" | "edit" | "delete">("view");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const text = hit.source === undefined ? "null" : formatJson(hit.source);
  const docPath = `${indexPath(hit._index)}/_doc/${encodeURIComponent(hit._id)}${hit._routing ? `?routing=${encodeURIComponent(hit._routing)}` : ""}`;

  if (mode === "edit") {
    return (
      <DocEditor
        title={`Edit ${hit._id}`}
        initial={text}
        onCancel={() => setMode("view")}
        onSave={async (_, doc) => {
          const r = writeRequest(hit._index, hit._id, { routing: hit._routing });
          await esJson(cluster.id, r.method, r.path, doc);
          onChanged();
        }}
      />
    );
  }

  return (
    <div className="rise relative border-t border-line bg-bg/40">
      <div className="absolute top-2 right-4 flex items-center gap-1">
        <CopyButton id={`src-${hit._id}`} text={text} copied={copied} onCopy={copy} />
        {/* An id of . or .. can't be named in a path: such a document is only shown. */}
        {hit.source !== undefined && !idProblem(hit._id) && (
          <button onClick={() => setMode("edit")} className="inline-flex min-h-6 min-w-6 items-center justify-center rounded-md text-subtle transition hover:text-fg" title="Edit document">
            <Pencil className="size-3.5" />
          </button>
        )}
        {!idProblem(hit._id) && (
          <>
            <button onClick={() => setMode("delete")} className="inline-flex min-h-6 min-w-6 items-center justify-center rounded-md text-subtle transition hover:text-danger" title="Delete document">
              <Trash2 className="size-3.5" />
            </button>
            <button onClick={() => onOpenConsole(`PUT ${docPath}\n${text}`)} className="inline-flex min-h-6 min-w-6 items-center justify-center rounded-md text-subtle transition hover:text-fg" title="Edit in console">
              <SquareTerminal className="size-3.5" />
            </button>
          </>
        )}
      </div>
      {mode === "delete" && (
        <div className="rise flex flex-wrap items-center gap-2 border-b border-line px-5 py-2 text-[12px]">
          <span className="text-muted">
            Delete <span className="font-mono text-fg">{hit._id}</span>?
          </span>
          <button
            disabled={busy}
            className={`${btn} hover:border-danger/50 hover:text-danger`}
            onClick={async () => {
              setBusy(true);
              setErr(null);
              try {
                const r = deleteRequest(hit._index, hit._id, hit._routing);
                await esJson(cluster.id, r.method, r.path);
                onChanged();
              } catch (e) {
                setErr(e instanceof Error ? e.message : String(e));
                setBusy(false);
              }
            }}
          >
            {busy ? <span className="shimmer">Deleting…</span> : "Delete"}
          </button>
          <button onClick={() => setMode("view")} disabled={busy} className={btn}>
            Cancel
          </button>
          {err && <span className="text-danger">{err}</span>}
        </div>
      )}
      <pre className="max-h-96 overflow-auto px-5 py-3 pr-32 font-mono text-[12px] leading-relaxed">
        <JsonText text={text} />
      </pre>
    </div>
  );
}

/** A time on the histogram: with its date unless it's today (or the span crosses days), with
 * seconds when buckets are shorter than a minute. */
function when(ms: number, o: { day: boolean; seconds: boolean }, zone?: string) {
  return new Date(ms).toLocaleString("en-US", {
    timeZone: zone,
    ...(o.day ? { month: "short", day: "numeric" } : {}),
    hour: "2-digit",
    minute: "2-digit",
    ...(o.seconds ? { second: "2-digit" } : {}),
    hour12: false,
  });
}

/**
 * Documents over time on a time-based index (Kibana Discover's histogram): the range presets, a
 * bar per bucket of the current query, and a click on a bar narrows the range to it. Times are in
 * `zone` (the browser's when not given), which `extra` can name beside the field.
 */
export function TimeHistogram({
  field,
  range,
  buckets,
  total,
  zone,
  extra,
  onRange,
}: {
  field: string;
  range: TimeRange;
  buckets: TimeBucket[];
  total?: { value: number; relation: string };
  zone?: string;
  extra?: ReactNode;
  onRange: (r: TimeRange) => void;
}) {
  const max = Math.max(1, ...buckets.map((b) => b.count));
  const span = buckets.length > 1 ? buckets[buckets.length - 1].key - buckets[0].key : 0;
  const step = buckets.length > 1 ? buckets[1].key - buckets[0].key : 0;
  const first = buckets[0]?.key ?? Date.now();
  // "Today" is the shown zone's.
  const dayOf = (ms: number) => new Date(ms).toLocaleDateString("en-CA", { timeZone: zone });
  const fmt = { day: span >= 86_400_000 || dayOf(first) !== dayOf(Date.now()), seconds: step > 0 && step < 60_000 };
  const end = (i: number) => buckets[i + 1]?.key ?? buckets[i].key + (step || 1000);
  return (
    <div className="space-y-2 border-b border-line px-5 py-3">
      <div className="flex flex-wrap items-center gap-3">
        <div className="w-72 max-w-full">
          <Segmented value={"last" in range ? (range.last ?? "all") : "custom"} options={TIME_PRESETS.map((p) => ({ label: p.label, value: p.value ?? "all" }))} onChange={(v) => onRange({ last: v === "all" ? null : v })} />
        </div>
        {"gte" in range && (
          <button type="button" onClick={() => onRange({ last: null })} className={btn} title="Back to all time">
            {when(range.gte, { day: true, seconds: range.lt - range.gte < 60_000 }, zone)} – {when(range.lt, { day: false, seconds: range.lt - range.gte < 60_000 }, zone)} <X className="size-3.5" />
          </button>
        )}
        <span className="ml-auto font-mono text-[11px] text-subtle">
          by {field}
          {total && ` · ${formatCount(total.value)}${total.relation === "gte" ? "+" : ""} documents`}
        </span>
        {extra}
      </div>
      {buckets.length > 0 ? (
        <>
          <div className="flex h-16 items-end gap-px" role="list" aria-label="Documents over time">
            {buckets.map((b, i) => (
              <button
                key={b.key}
                type="button"
                role="listitem"
                onClick={() => onRange({ gte: b.key, lt: end(i) })}
                title={`${when(b.key, fmt, zone)} · ${formatCount(b.count)}`}
                className="group flex h-full min-w-0 flex-1 items-end"
              >
                <span className="w-full rounded-t-sm bg-fg/20 transition-[height,background-color] duration-200 ease-out group-hover:bg-accent motion-reduce:transition-none" style={{ height: b.count ? `${Math.max(4, (100 * b.count) / max)}%` : "0" }} />
              </button>
            ))}
          </div>
          <div className="flex justify-between font-mono text-[11px] text-subtle">
            <span>{when(buckets[0].key, fmt, zone)}</span>
            <span>{when(end(buckets.length - 1), fmt, zone)}</span>
          </div>
        </>
      ) : (
        <p className="text-[12px] text-subtle">No documents in this range.</p>
      )}
    </div>
  );
}
