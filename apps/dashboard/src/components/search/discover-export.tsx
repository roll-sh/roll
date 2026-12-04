import { Download, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { formatCount } from "@/lib/search-api";
import type { DiscoverState } from "@/lib/search-discover";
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

type Job = { format: ExportFormat; rows: number; state: "running" | "done" | "cancelled" | "failed"; error?: string; name: string; full?: boolean };

/**
 * The bar's Export panel: the view's documents (its query, filters and range as they are when it
 * starts) as CSV or NDJSON, the time field and the visible columns, at most [`EXPORT_MAX_ROWS`].
 * Pages are read with `search_after` through Discover's own search (lib/search-export.ts).
 */
export function ExportPanel({
  state,
  total,
  search,
  onBusy,
}: {
  state: DiscoverState;
  total?: { value: number; relation: string };
  search: (body: Record<string, unknown> | string) => Promise<ExportPage>;
  /** Whether an export is running (closing the panel cancels it, so the bar asks first). */
  onBusy?: (busy: boolean) => void;
}) {
  const [job, setJob] = useState<Job | null>(null);
  const stop = useRef(false);
  const running = job?.state === "running";
  useEffect(() => onBusy?.(running), [onBusy, running]);
  useEffect(
    () => () => {
      stop.current = true;
    },
    [],
  );
  const columns = exportColumns(state);
  const memoryOnly = typeof window !== "undefined" && !("showSaveFilePicker" in window);
  const cap = state.timeField ? EXPORT_MAX_ROWS : EXPORT_FROM_MAX;
  const run = async (format: ExportFormat) => {
    const started = Date.now();
    const name = exportName(state.view, started, format);
    const sink = await openSink(name, format);
    if (!sink) return;
    stop.current = false;
    let rows = 0;
    setJob({ format, rows, state: "running", name });
    let full = false;
    try {
      await sink.write(exportHeader(format, columns));
      for await (const hits of exportPages(state, search, { stop: () => stop.current || full })) {
        if (!(await sink.write(hits.map((h) => exportLine(format, h, state)).join("")))) {
          full = true;
          break;
        }
        rows += hits.length;
        setJob({ format, rows, state: "running", name });
      }
      if (stop.current) {
        await sink.abort();
        setJob({ format, rows, state: "cancelled", name });
        return;
      }
      await sink.close();
      setJob({ format, rows, state: "done", name, full });
    } catch (e) {
      await sink.abort().catch(() => {});
      setJob({ format, rows, state: "failed", name, error: e instanceof Error ? e.message : String(e) });
    }
  };
  const count = total ? `${total.relation === "gte" ? "≥ " : ""}${formatCount(total.value)}` : null;
  return (
    <section aria-label="Export" className="rise space-y-2 rounded-lg border border-line bg-panel px-4 py-3 text-[12px] text-muted">
      <p>
        {count ? `The ${count} matching documents` : "The matching documents"} of this range, newest first{state.sort ? ` by ${state.sort.column}` : ""}: <span className="font-mono text-fg">{columns.join(", ")}</span>
        {state.timeField ? " (times in UTC)" : ""}. At most {cap.toLocaleString("en-US")} rows, read {state.timeField ? "a page at a time" : "by offset"} with your access to the view
        {memoryOnly ? "; this browser has no save picker, so the file is put together here, up to 200 MB (Chromium saves the whole file as it's read)" : ""}.
      </p>
      <div className="flex flex-wrap items-center gap-2">
        {(["csv", "ndjson"] as const).map((f) => (
          <button key={f} type="button" disabled={running} onClick={() => void run(f)} className={btn}>
            <Download className="size-3.5" strokeWidth={1.5} /> {f === "csv" ? "CSV" : "NDJSON"}
          </button>
        ))}
        {running && (
          <button
            type="button"
            onClick={() => {
              stop.current = true;
            }}
            className={btn}
          >
            <X className="size-3.5" strokeWidth={1.5} /> Cancel
          </button>
        )}
        {job && (
          <span role="status" className={`font-mono tabular-nums ${job.state === "failed" ? "text-danger" : ""}`}>
            {job.state === "running" ? (
              <span className="shimmer">
                {job.name}: {formatCount(job.rows)} rows…
              </span>
            ) : job.state === "done" ? (
              `${job.name}: ${formatCount(job.rows)} rows${job.full ? " (the first 200 MB: the most this browser holds)" : job.rows >= cap ? ` (the first ${cap.toLocaleString("en-US")})` : ""}`
            ) : job.state === "cancelled" ? (
              `Cancelled after ${formatCount(job.rows)} rows; nothing saved`
            ) : (
              `Stopped after ${formatCount(job.rows)} rows: ${job.error}`
            )}
          </span>
        )}
      </div>
    </section>
  );
}
