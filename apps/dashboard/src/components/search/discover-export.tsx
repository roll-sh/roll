import { useSyncExternalStore } from "react";
import { type DiscoverState } from "@/lib/search-discover";
import { EXPORT_FROM_MAX, EXPORT_MAX_ROWS, exportColumns, exportHeader, exportLine, exportName, exportPages, type ExportFormat, type ExportPage } from "@/lib/search-export";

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

/** The cluster an export reads. */
export interface ExportCluster {
  id: string;
  name: string;
}

type Job = {
  format: ExportFormat;
  rows: number;
  cap: number;
  state: "running" | "done" | "cancelled" | "failed";
  error?: string;
  name: string;
  full?: boolean;
  /** What it reads, as it was when it started. */
  cluster: ExportCluster;
  view: string;
  columns: string[];
};

/**
 * The export under way, outside any component: closing the panel, switching to ES|QL, clearing
 * the view or leaving the tab doesn't stop it (only Cancel does), and the bar shows it on return.
 * One at a time. Closing or reloading the browser tab would lose it, so the browser asks first
 * while one runs.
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
export async function startExport(state: DiscoverState, cluster: ExportCluster, format: ExportFormat, search: (body: Record<string, unknown> | string) => Promise<ExportPage>) {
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
  const what = { format, cap, name, cluster, view: view.view, columns: exportColumns(view) };
  const update = (j: Pick<Job, "rows" | "state"> & Partial<Job>) => setJob({ ...what, ...j });
  // Closing or reloading the tab ends the export: the browser asks first.
  const warn = (e: BeforeUnloadEvent) => {
    e.preventDefault();
    e.returnValue = "";
  };
  window.addEventListener("beforeunload", warn);
  update({ rows, state: "running" });
  try {
    await sink.write(exportHeader(format, exportColumns(view)));
    for await (const hits of exportPages(view, search, { stop: () => stopping })) {
      if (!(await sink.write(hits.map((h) => exportLine(format, h, view)).join("")))) {
        full = true;
        break;
      }
      rows += hits.length;
      update({ rows, state: "running" });
    }
    if (stopping) {
      await sink.abort();
      update({ rows, state: "cancelled" });
      return;
    }
    await sink.close();
    update({ rows, state: "done", full });
  } catch (e) {
    await sink.abort().catch(() => {});
    update({ rows, state: "failed", error: e instanceof Error ? e.message : String(e) });
  } finally {
    window.removeEventListener("beforeunload", warn);
  }
}

/** Ends the one under way, with nothing saved. */
export const stopExport = () => void (stopping = true);
