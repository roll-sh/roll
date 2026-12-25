import { useSyncExternalStore } from "react";
import { esRaw, indexPath, type SearchCluster } from "@/lib/search-api";
import { BulkBatcher, bulkFailures, bulkLines, columnTypes, csvDocument, csvHeader, CsvReader, detectFormat, JSON_MAX_BYTES, jsonDocuments, NdjsonReader, type ColumnType, type ImportFormat, type ReadError } from "@/lib/search-import";
import { formatBytes } from "@/lib/roll-api";

/** Read of the file at a time. */
const CHUNK = 1024 * 1024;
/** The rows that say what a CSV's columns are. */
const TELL = 1000;
type Doc = Record<string, unknown>;

/** A file somebody chose, looked into but not sent. */
export type Picked = {
  file: File;
  format: ImportFormat;
  encoding: string;
  /** Its first documents, as they'd be stored. */
  first: Doc[];
  columns: { name: string; is: string }[];
  /** Number fields that have decimals somewhere. The first document may not show it. */
  decimals: string[];
  csv?: { header: string[]; types: ColumnType[]; delimiter: string };
  /** JSON is read whole. */
  docs?: Doc[];
  odd: ReadError[];
  odds: number;
};

const WORDS: Record<ColumnType, string> = { long: "number", double: "number", boolean: "yes or no", date: "date", string: "text" };
/** What a field holds, by the documents that have it. */
function holds(docs: readonly Doc[], name: string) {
  const kinds = new Set(docs.map((d) => d[name]).filter((v) => v !== null && v !== undefined).map((v) => (Array.isArray(v) ? "list" : typeof v === "object" ? ("rawJSON" in (v as object) ? "number" : "more fields") : typeof v === "boolean" ? "yes or no" : typeof v === "number" ? "number" : /^\d{4}-\d\d-\d\d(T|$)/.test(String(v)) ? "date" : "text")));
  return kinds.size === 1 ? [...kinds][0]! : kinds.size ? "mixed" : "";
}
function columnsOf(docs: readonly Doc[]) {
  const names = new Set<string>();
  for (const d of docs) for (const k of Object.keys(d)) names.add(k);
  return [...names].map((name) => ({ name, is: holds(docs, name) }));
}

/** The fields that hold a number with decimals, as the engine calls them: `size.width`. */
function decimalsIn(docs: readonly Doc[]) {
  const found = new Set<string>();
  const walk = (v: unknown, name: string): void => {
    if (typeof v === "number") return void (Number.isInteger(v) || found.add(name));
    if (Array.isArray(v)) return v.forEach((x) => walk(x, name));
    if (!v || typeof v !== "object") return;
    if ("rawJSON" in v) return void (/[.eE]/.test(String(v.rawJSON)) && found.add(name));
    for (const [k, x] of Object.entries(v)) walk(x, name ? `${name}.${k}` : k);
  };
  for (const d of docs) walk(d, "");
  return [...found];
}

/** Older spreadsheets write their own alphabet, which read as today's would lose every accent. */
export function encodingOf(head: Uint8Array) {
  if (head[0] === 0xff && head[1] === 0xfe) return "utf-16le";
  if (head[0] === 0xfe && head[1] === 0xff) return "utf-16be";
  try {
    // The last letter may be cut in half.
    new TextDecoder("utf-8", { fatal: true }).decode(head, { stream: true });
    return "utf-8";
  } catch {
    return "windows-1252";
  }
}
/** What a file is that can't be read as text, in words. */
export function notText(name: string, head: Uint8Array) {
  if (/\.(xlsx?|numbers|ods)$/i.test(name)) return "That's a spreadsheet. Save it as CSV there, and choose that.";
  if (/\.(zip|gz|tgz|bz2|zst|7z)$/i.test(name) || (head[0] === 0x50 && head[1] === 0x4b) || (head[0] === 0x1f && head[1] === 0x8b)) return "That's packed. Unpack it first, and choose what's inside.";
  if (/\.parquet$/i.test(name) || (!/^utf-16/.test(encodingOf(head)) && head.subarray(0, 4096).includes(0))) return "That isn't a text file. It takes CSV, JSON and NDJSON.";
  return "";
}

export async function lookInto(file: File): Promise<Picked> {
  if (!file.size) throw new Error("The file is empty.");
  const bytes = new Uint8Array(await file.slice(0, CHUNK).arrayBuffer());
  const not = notText(file.name, bytes);
  if (not) throw new Error(not);
  const encoding = encodingOf(bytes);
  const whole = file.size <= CHUNK;
  const head = new TextDecoder(encoding).decode(bytes, { stream: !whole });
  const format = detectFormat(file.name, head);
  if (format === "json") {
    if (file.size > JSON_MAX_BYTES) throw new Error(`One JSON of more than ${formatBytes(JSON_MAX_BYTES)} can't be read here. Save it with one document on each line (NDJSON), and it can be any size.`);
    let read;
    try {
      read = jsonDocuments(new TextDecoder(encoding).decode(await file.arrayBuffer()));
    } catch (e) {
      throw new Error(`It can't be read as JSON: ${e instanceof Error ? e.message : e}`);
    }
    if (!read.docs.length) throw new Error("There are no documents in it.");
    return { file, format, encoding, first: read.docs.slice(0, 5), columns: columnsOf(read.docs.slice(0, 50)), decimals: decimalsIn(read.docs), docs: read.docs, odd: read.errors, odds: read.errorCount };
  }
  if (format === "ndjson") {
    const r = new NdjsonReader();
    const docs = whole ? [...r.push(head), ...r.end()] : r.push(head);
    if (!docs.length) throw new Error(r.errors[0] ? `Line ${r.errors[0].at} isn't a document: ${r.errors[0].message}` : "There are no documents in it.");
    return { file, format, encoding, first: docs.slice(0, 5), columns: columnsOf(docs.slice(0, 50)), decimals: decimalsIn(docs), odd: r.errors, odds: r.errorCount };
  }
  const r = new CsvReader();
  const rows = whole ? [...r.push(head), ...r.end()] : r.push(head);
  if (rows.length < 2) throw new Error("A CSV needs a first row with the names of its columns, and at least one row under it.");
  const header = csvHeader(rows[0]!.cells);
  const cells = rows.slice(1, TELL + 1).map((x) => x.cells);
  const types = columnTypes(cells, header.length);
  return { file, format, encoding, first: cells.slice(0, 5).map((c) => csvDocument(header, types, c)), columns: header.map((name, i) => ({ name, is: WORDS[types[i]!] })), decimals: header.filter((name, i) => name && types[i] === "double"), csv: { header, types, delimiter: r.delimiter ?? "," }, odd: [], odds: 0 };
}

const HOLDS: Record<string, string> = { text: "text", keyword: "text", date: "a date", boolean: "yes or no", long: "a whole number", integer: "a whole number", short: "a whole number", byte: "a whole number", float: "a number", double: "a number", scaled_float: "a number", half_float: "a number" };
/** Why a document was refused: the field that didn't fit in words, anything else as the cluster says it. */
export function whyRefused(reason: string) {
  const [, field, type, value] = /failed to parse field \[(.+?)\] of type \[(.+?)\].*?(?:Preview of field's value: '(.*)')?$/s.exec(reason) ?? [];
  if (!field) return reason.replace(/^[a-z_]+: /, "");
  return `${field} holds ${HOLDS[type!] ?? type} in this index${value === undefined ? ", and this doesn't fit" : value.startsWith("{") ? ", and has more fields inside here" : `, and here it's ${value.length > 60 ? `${value.slice(0, 60)}…` : value || "empty"}`}.`;
}

/** The column that tells documents apart, where one plainly does. */
export const apartBy = (p: Picked) => p.columns.find((c) => c.name === "id" || c.name === "_id")?.name ?? "";

export type Job = {
  file: string;
  size: number;
  json: boolean;
  index: string;
  /** What tells documents apart; nothing gives each an id of its own. */
  by: string;
  read: number;
  sent: number;
  /** What the engine refused, and what in the file wasn't a document: the first few, and how many. */
  refused: { doc: number; reason: string }[];
  failed: number;
  odd: ReadError[];
  odds: number;
  state: "running" | "done" | "stopped";
  wrong?: string;
  /** Somebody saw how it ended. */
  seen?: boolean;
};
const FEW = 5;
/** Refused because the cluster was busy: nothing of it was stored, so the same can be sent again. */
const busy = (e: unknown) => /es_rejected_execution|too_many_requests|HTTP 429|circuit_breaking/i.test(String(e));

/** Reads the file to its end and sends it on, a piece at a time. */
export async function bring(p: Picked, index: string, by: string, most: number, send: (body: string) => Promise<unknown>, tell: (j: Job) => void, stopped: () => boolean, wait = (ms: number) => new Promise<void>((r) => setTimeout(r, ms))) {
  const job: Job = { file: p.file.name, size: p.file.size, json: p.format === "json", index, by, read: 0, sent: 0, refused: [], failed: 0, odd: p.docs ? p.odd.slice(0, FEW) : [], odds: p.docs ? p.odds : 0, state: "running" };
  const show = () => tell({ ...job, refused: [...job.refused], odd: [...job.odd] });
  const batch = new BulkBatcher(most);
  let n = 0;
  const off = async (b: { body: string; docs: number } | null) => {
    if (!b) return;
    for (let i = 0; ; i++) {
      try {
        for (const f of bulkFailures(await send(b.body))) {
          job.failed++;
          if (job.refused.length < FEW) job.refused.push({ doc: job.sent + f.at + 1, reason: f.reason });
        }
        break;
      } catch (e) {
        if (!busy(e) || i === 5 || stopped()) throw e;
        await wait(1000 * 2 ** i);
      }
    }
    job.sent += b.docs;
    show();
  };
  const add = async (doc: Doc) => {
    n++;
    const lines = bulkLines(doc, by || null);
    if ("error" in lines) {
      job.odds++;
      if (job.odd.length < FEW) job.odd.push({ at: n, message: lines.error });
    } else await off(batch.add(lines.lines));
  };
  show();
  try {
    if (p.docs) {
      for (const d of p.docs) {
        if (stopped()) break;
        await add(d);
        job.read = Math.round((p.file.size * n) / p.docs.length);
      }
    } else {
      const text = new TextDecoder(p.encoding);
      const lines = p.csv ? null : new NdjsonReader();
      const csv = p.csv && new CsvReader(p.csv.delimiter);
      let names = true;
      let known = 0;
      for (let at = 0; at < p.file.size && !stopped(); at += CHUNK) {
        const last = at + CHUNK >= p.file.size;
        const piece = text.decode(await p.file.slice(at, at + CHUNK).arrayBuffer(), { stream: !last });
        if (lines) {
          const docs = last ? [...lines.push(piece), ...lines.end()] : lines.push(piece);
          job.odds += lines.errorCount - known;
          known = lines.errorCount;
          for (const e of lines.errors) if (job.odd.length < FEW && !job.odd.includes(e)) job.odd.push(e);
          for (const d of docs) if (!stopped()) await add(d);
        } else if (csv) {
          for (const r of last ? [...csv.push(piece), ...csv.end()] : csv.push(piece)) {
            if (names) names = false;
            else if (!stopped()) await add(csvDocument(p.csv!.header, p.csv!.types, r.cells));
          }
        }
        job.read = Math.min(p.file.size, at + CHUNK);
        show();
      }
    }
    if (!stopped()) await off(batch.take());
    job.state = stopped() ? "stopped" : "done";
    if (job.state === "done") job.read = p.file.size;
  } catch (e) {
    job.state = "stopped";
    job.wrong = e instanceof Error ? e.message : String(e);
  }
  show();
}

// --- What's under way, whichever page is open ----------------------------------------------------

const jobs = new Map<string, Job>();
const ends = new Set<string>();
const readers = new Set<() => void>();
const put = (id: string, job: Job | null) => {
  if (job) jobs.set(id, job);
  else jobs.delete(id);
  readers.forEach((r) => r());
};
const subscribe = (r: () => void) => (readers.add(r), () => void readers.delete(r));
export const useJob = (id: string) => useSyncExternalStore(subscribe, () => jobs.get(id), () => undefined);
/** The browser asks before a tab is closed that a file is being read in. */
const ask = (e: BeforeUnloadEvent) => e.preventDefault();
const going = new Set<string>();
export const stopJob = (id: string) => void ends.add(id);
export const forgetJob = (id: string) => put(id, null);
export const sawJob = (id: string, job: Job) => put(id, { ...job, seen: true });

/**
 * What a new index has to know before its first document. A price of 20 makes a field of whole numbers, and one of 55.5
 * after it is then searched as 55. Only for fields nothing else decides: a template of the cluster's keeps its say.
 */
export const beginsWith = ({ decimals }: Picked) =>
  decimals.length ? { mappings: { dynamic_templates: decimals.map((name) => ({ [name]: { path_match: name, match_mapping_type: "long", mapping: { type: "double" } } })) } } : undefined;

/** Starts a file on its way into an index. It goes on while somebody works elsewhere on the page. */
export async function startJob(c: SearchCluster, p: Picked, index: string, by: string, fresh: boolean) {
  if (going.has(c.id)) return;
  going.add(c.id);
  ends.delete(c.id);
  window.addEventListener("beforeunload", ask);
  // Half of what the cluster takes at once, and small enough that something moves.
  const most = Math.min(4 * CHUNK, (c.max_body_mb * CHUNK) / 2);
  const path = indexPath(index);
  // Where it can't be made like this, the documents make it, or say why they can't.
  const first = fresh && beginsWith(p);
  if (first) await esRaw(c.id, "PUT", path, first).catch(() => {});
  let last: Job | undefined;
  const tell = (j: Job) => ((last = j), j.state === "running" && put(c.id, j));
  await bring(p, index, by, most, async (body) => (await esRaw(c.id, "POST", `${path}/_bulk`, body)).value, tell, () => ends.has(c.id));
  // It can be found right away, not a moment later.
  if (last?.sent) await esRaw(c.id, "POST", `${path}/_refresh`).catch(() => {});
  if (last) put(c.id, last);
  going.delete(c.id);
  if (!going.size) window.removeEventListener("beforeunload", ask);
}
