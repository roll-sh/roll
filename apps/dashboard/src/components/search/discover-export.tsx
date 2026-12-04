import { Download, X } from "lucide-react";
import { useSyncExternalStore } from "react";
import { formatCount } from "@/lib/search-api";
import { piped, type DiscoverState } from "@/lib/search-discover";
import { EXPORT_FROM_MAX, EXPORT_MAX_ROWS, exportColumns, exportHeader, exportLine, exportName, exportPages, type ExportFormat, type ExportPage } from "@/lib/search-export";
import { btn } from "../ui";

/** The most a file put together in the browser may hold (no save picker). */
export const EXPORT_MEMORY_BYTES = 200 * 1024 * 1024;

/** Where a file goes as it's written. `write` answers false when the text didn't fit (the
 * in-browser file is full) and nothing of it was kept. */
interface Sink {
  write: (text: string) => Promise<boolean>;
  /** Put together in the browser, so bounded by [`EXPORT_MEMORY_BYTES`]. */
  inMemory: boolean;
  close: () => Promise<void>;
  abort: () => Promise<void>;
}

type SavePicker = (o: { suggestedName: string; types: { description: string; accept: Record<string, string[]> }[] }) => Promise<{ createWritable: () => Promise<{ write: (t: string) => Promise<void>; close: () => Promise<void>; abort: () => Promise<void> }> }>;

const MIME: Record<ExportFormat, string> = { csv: "text/csv", ndjson: "application/x-ndjson" };

/**
 * The file: written to disk page by page where the browser has a save picker (Chromium's File
 * System Access), else each page kept as a `Blob` part (which browsers may hold on disk) and
 * downloaded at the end. `null`: the viewer closed the picker.
 */
async function openSink(name: string, format: ExportFormat): Promise<Sink | null> {
  const picker = (window as unknown as { showSaveFilePicker?: SavePicker }).showSaveFilePicker;
  if (picker) {
    try {
      const handle = await picker({ suggestedName: name, types: [{ description: format.toUpperCase(), accept: { [MIME[format]]: [`.${format}`] } }] });
      const w = await handle.createWritable();
      return { write: (t) => w.write(t).then(() => true), inMemory: false, close: () => w.close(), abort: () => w.abort() };
    } catch (e) {
      if (e instanceof DOMException && e.name === "AbortError") return null;
      // No permission or no picker after all: the download below.
    }
  }
  let parts: Blob[] = [];
  let bytes = 0;
  return {
    inMemory: true,
    write: async (t) => {
      const b = new Blob([t]);
      if (bytes + b.size > EXPORT_MEMORY_BYTES) return false;
      bytes += b.size;
      parts.push(b);
      return true;
    },
    close: async () => {
      const url = URL.createObjectURL(new Blob(parts, { type: MIME[format] }));
      parts = [];
      const a = document.createElement("a");
      a.href = url;
      a.download = name;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    },
    abort: async () => {
      parts = [];
    },
  };
}

type Job = { format: ExportFormat; rows: number; cap: number; state: "running" | "done" | "cancelled" | "failed"; error?: string; name: string; full?: boolean };

/**
 * The export under way, outside any component: closing the panel, switching to ES|QL, clearing
 * the view or leaving the tab doesn't stop it (only Cancel does), and the bar shows it on return.
 * One at a time.
 */
let job: Job | null = null;
let stopping = false;
const listeners = new Set<() => void>();
const setJob = (j: Job) => {
  job = j;
  for (const l of listeners) l();
};
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};
/** The export under way or last finished (the Export button's label, the panel's status). */
export const useExportJob = () => useSyncExternalStore(subscribe, () => job, () => null);

/** Writes the view's documents as `format`: the save picker or the in-browser file, the pages
 * through `search`, until the end, the cap, Cancel or the in-browser limit. */
async function runExport(state: DiscoverState, format: ExportFormat, search: (body: Record<string, unknown> | string) => Promise<ExportPage>) {
  if (job?.state === "running") return;
  // The view as it is now: later edits don't change a running export.
  const view = { ...state, columns: [...state.columns] };
  const name = exportName(view.view, Date.now(), format);
  const cap = view.timeField ? EXPORT_MAX_ROWS : EXPORT_FROM_MAX;
  const sink = await openSink(name, format);
  if (!sink) return;
  stopping = false;
  let rows = 0;
  let full = false;
  setJob({ format, rows, cap, state: "running", name });
  try {
    await sink.write(exportHeader(format, exportColumns(view)));
    for await (const hits of exportPages(view, search, { stop: () => stopping })) {
      if (!(await sink.write(hits.map((h) => exportLine(format, h, view)).join("")))) {
        full = true;
        break;
      }
      rows += hits.length;
      setJob({ format, rows, cap, state: "running", name });
    }
    if (stopping) {
      await sink.abort();
      setJob({ format, rows, cap, state: "cancelled", name });
      return;
    }
    await sink.close();
    setJob({ format, rows, cap, state: "done", name, full });
  } catch (e) {
    await sink.abort().catch(() => {});
    setJob({ format, rows, cap, state: "failed", name, error: e instanceof Error ? e.message : String(e) });
  }
}

/**
 * The bar's Export panel: the view's documents (its query, filters and range as they are when it
 * starts) as CSV or NDJSON, the time field and the visible columns, at most [`EXPORT_MAX_ROWS`].
 * Pages are read with `search_after` through Discover's own search (lib/search-export.ts). The
 * export runs outside the panel ([`runExport`]): closing it doesn't stop one.
 */
export function ExportPanel({ state, total, search }: { state: DiscoverState; total?: { value: number; relation: string }; search: (body: Record<string, unknown> | string) => Promise<ExportPage> }) {
  const current = useExportJob();
  const running = current?.state === "running";
  const columns = exportColumns(state);
  const memoryOnly = typeof window !== "undefined" && !("showSaveFilePicker" in window);
  const cap = state.timeField ? EXPORT_MAX_ROWS : EXPORT_FROM_MAX;
  const exportable = !!state.view && !piped(state.mode) && state.timeField !== undefined;
  const count = total ? `${total.relation === "gte" ? "≥ " : ""}${formatCount(total.value)}` : null;
  return (
    <section aria-label="Export" className="rise space-y-2 rounded-lg border border-line bg-panel px-4 py-3 text-[12px] text-muted">
      {exportable ? (
        <p>
          {count ? `The ${count} matching documents` : "The matching documents"} of this range, newest first{state.sort ? ` by ${state.sort.column}` : ""}: <span className="font-mono text-fg">{columns.join(", ")}</span>
          {state.timeField ? " (times in UTC)" : ""}. At most {cap.toLocaleString("en-US")} rows, read {state.timeField ? "a page at a time" : "by offset"} with your access to the view
          {memoryOnly ? "; this browser has no save picker, so the file is put together here, up to 200 MB (Chromium saves the whole file as it's read)" : ""}. Closing this panel doesn't stop an export.
        </p>
      ) : (
        <p>Export reads KQL and DQL views.</p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        {exportable &&
          (["csv", "ndjson"] as const).map((f) => (
            <button key={f} type="button" disabled={running} onClick={() => void runExport(state, f, search)} className={btn}>
              <Download className="size-3.5" strokeWidth={1.5} /> {f === "csv" ? "CSV" : "NDJSON"}
            </button>
          ))}
        {running && (
          <button
            type="button"
            onClick={() => {
              stopping = true;
            }}
            className={btn}
          >
            <X className="size-3.5" strokeWidth={1.5} /> Cancel
          </button>
        )}
        {current && (
          <span role="status" className={`font-mono tabular-nums ${current.state === "failed" ? "text-danger" : ""}`}>
            {current.state === "running" ? (
              <span className="shimmer">
                {current.name}: {formatCount(current.rows)} rows…
              </span>
            ) : current.state === "done" ? (
              `${current.name}: ${formatCount(current.rows)} rows${current.full ? " (the first 200 MB: the most this browser holds)" : current.rows >= current.cap ? ` (the first ${current.cap.toLocaleString("en-US")})` : ""}`
            ) : current.state === "cancelled" ? (
              `Cancelled after ${formatCount(current.rows)} rows; nothing saved`
            ) : (
              `Stopped after ${formatCount(current.rows)} rows: ${current.error}`
            )}
          </span>
        )}
      </div>
    </section>
  );
}
