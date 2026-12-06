/**
 * A cluster's metrics outside roll (the Performance tab): the Prometheus scrape target to copy,
 * and the push over OTLP (`/v1/search/clusters/{id}/export`, crates/search-control/src/exports.rs)
 * with its status, each stream's state, a test send, a skip of a batch the collector refuses and
 * removal. Header values are write-only: the API answers their names, and a value typed here
 * replaces the one it has. docs/search/guides/metrics-prometheus-datadog.md is the guide.
 */

import { ExternalLink, Pencil, Plus, Send, Share2, SkipForward, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { EXPORT_STREAMS, formatCount, searchApi, type ExportStream, type SearchCluster, type SearchExport, type SearchExportBody, type SearchExportStream } from "@/lib/search-api";
import { agoMs } from "@/lib/time";
import { usePageVisible } from "../apps/live";
import { btn, Connecting, CopyButton, danger, input, primary, useCopy } from "../ui";

const GUIDE = "https://github.com/roll-sh/roll/blob/main/docs/search/guides/metrics-prometheus-datadog.md";

const STREAM_LABEL: Record<ExportStream, string> = { metrics: "Metrics", slowlog: "Slow log", audit: "Audit log" };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The scheme, host and port a URL names; null when it isn't one yet. */
function origin(url: string) {
  try {
    return new URL(url.trim()).origin;
  } catch {
    return null;
  }
}

/** A state as a dot and a word: held or paused in the danger colour, the rest quiet. */
function State({ state }: { state: SearchExport["status"] | SearchExportStream["state"] }) {
  const bad = state === "failing" || state === "error";
  const paused = state === "paused";
  const word = state === "error" ? "held" : state === "new" ? "starting" : state;
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12px] ${bad || paused ? "text-danger" : state === "ok" ? "text-fg" : "text-muted"}`}>
      <i className={`inline-block size-1.5 rounded-full ${bad ? "bg-danger" : paused ? "border border-danger" : state === "ok" ? "bg-ok" : "bg-line-2"}`} aria-hidden />
      {word}
    </span>
  );
}

/** A destructive step said in full, with its own button and a way back. */
function Sure({ children, action, busy, onConfirm, onCancel }: { children: ReactNode; action: string; busy: boolean; onConfirm: () => void; onCancel: () => void }) {
  return (
    <div role="alertdialog" aria-label={action} className="rise space-y-3 rounded-lg border border-danger/40 bg-danger/5 p-3 text-[12.5px] text-muted">
      <div>{children}</div>
      <div className="flex gap-2">
        <button type="button" className={danger} disabled={busy} onClick={onConfirm}>
          {busy ? <span className="shimmer">Working…</span> : action}
        </button>
        <button type="button" className={btn} onClick={onCancel}>
          Cancel
        </button>
      </div>
    </div>
  );
}

export function OtlpExport({ cluster }: { cluster: SearchCluster }) {
  const id = cluster.id;
  const [ex, setEx] = useState<SearchExport | null | undefined>(undefined);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [actErr, setActErr] = useState<string | null>(null);
  const [asking, setAsking] = useState<null | "remove" | ExportStream>(null);
  const [busy, setBusy] = useState(false);
  const { copied, copy } = useCopy();
  const visible = usePageVisible();
  const scrape = searchApi.prometheusUrl(id);

  const load = useCallback(async () => {
    try {
      const r = await searchApi.export(id);
      setEx(r.export);
      setLoadErr(null);
    } catch (e) {
      setLoadErr(message(e));
    }
  }, [id]);

  // Looked at again every 30 s, and every 3 s while a test waits for the collector's answer.
  const queued = ex?.test && "state" in ex.test;
  useEffect(() => {
    if (!visible) return;
    void load();
    const timer = setInterval(() => void load(), queued ? 3_000 : 30_000);
    return () => clearInterval(timer);
  }, [load, visible, queued]);

  const act = async (what: () => Promise<string | null>) => {
    setBusy(true);
    setActErr(null);
    setNote(null);
    try {
      setNote(await what());
      setAsking(null);
      await load();
    } catch (e) {
      setActErr(message(e));
    } finally {
      setBusy(false);
    }
  };

  const test = ex?.test;
  return (
    <section className="min-w-0 overflow-hidden rounded-xl border border-line bg-panel" aria-label="Export">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5">
        <p className="inline-flex items-center gap-1.5 text-[12px] text-muted">
          <Share2 size={14} strokeWidth={1.5} aria-hidden />
          Export: the cluster&apos;s numbers in Prometheus, Grafana or Datadog
        </p>
        <a href={GUIDE} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-[12px] text-accent hover:underline">
          Guide <ExternalLink size={14} strokeWidth={1.5} aria-hidden />
        </a>
      </div>

      <div className="space-y-1.5 border-b border-line px-4 py-3">
        <p className="text-[12px] text-muted">Scrape (Prometheus, Grafana Alloy, Datadog&apos;s OpenMetrics check)</p>
        <div className="flex min-w-0 items-center gap-1 rounded-lg border border-line bg-bg px-2.5 py-1.5">
          <code title={scrape} className="min-w-0 flex-1 truncate font-mono text-[11.5px]">
            {scrape}
          </code>
          <CopyButton id="scrape" text={scrape} copied={copied} onCopy={copy} />
        </div>
        <p className="text-[12px] text-subtle">
          OpenMetrics text, read with a token that may read this cluster (<code className="font-mono">roll token create prometheus --product search --resource {id} --allow read</code>). A scrape never wakes it.
        </p>
      </div>

      <div className="space-y-3 px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-[12px] text-muted">Push over OTLP: metrics, the slow log and the audit log to your collector</p>
          {ex && !editing && (
            <div className="flex flex-wrap gap-2">
              <button type="button" className={btn} disabled={busy || !!queued} onClick={() => void act(async () => (await searchApi.testExport(id), null))}>
                <Send size={14} strokeWidth={1.5} aria-hidden /> Send test
              </button>
              <button type="button" className={btn} onClick={() => setEditing(true)}>
                <Pencil size={14} strokeWidth={1.5} aria-hidden /> Change
              </button>
              <button type="button" className={btn} onClick={() => setAsking("remove")}>
                <Trash2 size={14} strokeWidth={1.5} aria-hidden /> Remove
              </button>
            </div>
          )}
        </div>

        {ex === undefined && !loadErr && <Connecting shape="lines" rows={2} label="Reading the export…" />}
        {loadErr && <p className="text-[12.5px] text-danger">The export didn&apos;t load: {loadErr}</p>}

        {ex === null && !editing && (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="max-w-xl text-[12.5px] text-subtle">Not set. roll sends each finished minute and every new slow log and audit entry over OTLP/HTTP to a collector on a public https address, at least once, and keeps its place across restarts.</p>
            <button type="button" className={btn} onClick={() => setEditing(true)}>
              <Plus size={14} strokeWidth={1.5} aria-hidden /> Set up push
            </button>
          </div>
        )}

        {ex && !editing && (
          <>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px]" aria-label="Export status">
              <State state={ex.status} />
              <code className="min-w-0 truncate font-mono text-[12px]" title={ex.url}>{ex.url}</code>
              <span className="text-subtle">{ex.headers.length ? `headers ${ex.headers.join(", ")} (values hidden)` : "no headers"}</span>
            </div>
            {ex.paused && <p className="text-[12.5px] text-danger">Paused: {ex.paused.replace(/^paused: /, "")}. Each stream keeps its place; it goes on once they can again, or set it again yourself.</p>}
            {test && (
              <p role="status" className={`text-[12.5px] ${"ok" in test && !test.ok ? "text-danger" : "text-subtle"}`}>
                {"state" in test ? <span className="shimmer">Test queued…</span> : test.ok ? `The collector took the test record ${agoMs(test.at)}.` : `The test failed ${agoMs(test.at)}: ${test.error ?? "no answer"}`}
              </p>
            )}
            <StreamList ex={ex} asking={asking} busy={busy} onAsk={setAsking} onSkip={(s) => void act(async () => {
              const r = await searchApi.skipExport(id, s);
              return r.skipped == null ? `Skipped the ${STREAM_LABEL[s].toLowerCase()}'s unreadable audit object.` : `Skipped ${formatCount(r.skipped)} ${r.skipped === 1 ? "record" : "records"} of the ${STREAM_LABEL[s].toLowerCase()}: the collector never gets them.`;
            })} />
            {asking === "remove" && (
              <Sure action="Remove the export" busy={busy} onCancel={() => setAsking(null)} onConfirm={() => void act(async () => (await searchApi.deleteExport(id), "Export removed."))}>
                Pushing stops and each stream&apos;s place goes with it: set it again and it starts from then. The scrape keeps working.
              </Sure>
            )}
          </>
        )}

        {editing && ex !== undefined && (
          <ExportForm
            current={ex}
            busy={busy}
            onCancel={() => {
              setEditing(false);
              setActErr(null);
            }}
            onSave={(body) =>
              void act(async () => {
                await searchApi.setExport(id, body);
                setEditing(false);
                return ex ? "Saved. Each stream is tried again at once." : "Saved. Send a test to check the collector takes it.";
              })
            }
          />
        )}

        {note && <p role="status" className="text-[12.5px] text-subtle">{note}</p>}
        {actErr && <p role="alert" className="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12.5px] text-danger">{actErr}</p>}
      </div>
    </section>
  );
}

function StreamList({ ex, asking, busy, onAsk, onSkip }: { ex: SearchExport; asking: string | null; busy: boolean; onAsk: (s: ExportStream | null) => void; onSkip: (s: ExportStream) => void }) {
  const on = EXPORT_STREAMS.filter((s) => ex.streams[s]);
  return (
    <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Streams">
      {on.map((s) => {
        const st = ex.streams[s]!;
        return (
          <li key={s} className="space-y-2 px-3 py-2.5 text-[12.5px]" aria-label={STREAM_LABEL[s]}>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
              <span className="w-20">{STREAM_LABEL[s]}</span>
              <State state={st.state} />
              <span className="text-muted">{st.last_success_at ? `delivered ${agoMs(st.last_success_at)}` : "nothing delivered yet"}</span>
              <span className="font-mono text-[12px] text-muted tabular-nums">
                {formatCount(st.records)} sent{st.rejected > 0 && <span className="text-danger"> · {formatCount(st.rejected)} rejected</span>}
              </span>
              {st.state === "error" && (
                <button type="button" className={`${btn} ml-auto`} onClick={() => onAsk(s)}>
                  <SkipForward size={14} strokeWidth={1.5} aria-hidden /> Skip held batch
                </button>
              )}
            </div>
            {st.last_error && (
              <p className="break-words text-[12px] text-danger">
                {st.last_error}
                <span className="text-subtle">
                  {st.last_error_at ? ` · ${agoMs(st.last_error_at)}` : ""}
                  {st.state === "error" && st.retry_at ? ` · ${st.failures} ${st.failures === 1 ? "failure" : "failures"} in a row, next try at ${new Date(st.retry_at).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit", hour12: false })}` : ""}
                </span>
              </p>
            )}
            {asking === s && (
              <Sure action="Skip and drop the batch" busy={busy} onCancel={() => onAsk(null)} onConfirm={() => onSkip(s)}>
                {s === "audit"
                  ? "The audit batch the collector refuses (or an audit object that won't read, whole and unread) is dropped: the collector never gets those entries. "
                  : `The ${STREAM_LABEL[s].toLowerCase()} batch the collector refuses is dropped: the collector never gets its records. `}
                Only that batch: whatever came after it is sent as usual. The cluster&apos;s audit log records the skip, and roll never skips one on its own.
              </Sure>
            )}
          </li>
        );
      })}
    </ul>
  );
}

interface Row {
  name: string;
  value: string;
}

/** Sets or changes the export. On a change, the headers stay unless replaced; replacing them
 * sends every value again. */
function ExportForm({ current, busy, onSave, onCancel }: { current: SearchExport | null; busy: boolean; onSave: (b: SearchExportBody) => void; onCancel: () => void }) {
  const [url, setUrl] = useState(current?.url ?? "");
  const [streams, setStreams] = useState<ExportStream[]>(current ? EXPORT_STREAMS.filter((s) => current.streams[s]) : [...EXPORT_STREAMS]);
  const [replace, setReplace] = useState(!current);
  const [rows, setRows] = useState<Row[]>(current?.headers.length ? current.headers.map((name) => ({ name, value: "" })) : [{ name: "", value: "" }]);
  const [err, setErr] = useState<string | null>(null);
  const kept = current?.headers ?? [];
  const moved = !!current && kept.length > 0 && origin(url) !== null && origin(url) !== origin(current.url);

  const submit = () => {
    const filled = rows.filter((r) => r.name.trim() || r.value);
    const empty = filled.find((r) => !r.name.trim() || !r.value);
    if (!url.trim()) return setErr("Give the collector's URL.");
    if (!streams.length) return setErr("Pick at least one stream.");
    if (replace && empty) return setErr(empty.name.trim() ? `Give ${empty.name.trim()} a value.` : "Give each header a name.");
    setErr(null);
    const body: SearchExportBody = { url: url.trim(), streams };
    if (replace) body.headers = Object.fromEntries(filled.map((r) => [r.name.trim(), r.value]));
    onSave(body);
  };

  return (
    <form
      aria-label="Set the export"
      className="space-y-3 rounded-lg border border-line p-3"
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <label className="block space-y-1">
        <span className="block text-[12px] text-muted">Collector URL (the base you&apos;d give OTEL_EXPORTER_OTLP_ENDPOINT: roll adds /v1/metrics and /v1/logs)</span>
        <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://otlp.example.com:4318" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} autoFocus />
      </label>

      <fieldset className="space-y-1">
        <legend className="text-[12px] text-muted">Streams</legend>
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-[13px]">
          {EXPORT_STREAMS.map((s) => (
            <label key={s} className="inline-flex items-center gap-1.5">
              <input type="checkbox" className="accent-accent" checked={streams.includes(s)} onChange={(e) => setStreams((x) => (e.target.checked ? EXPORT_STREAMS.filter((t) => t === s || x.includes(t)) : x.filter((t) => t !== s)))} />
              {STREAM_LABEL[s]}
            </label>
          ))}
        </div>
        <p className="text-[12px] text-subtle">A stream turned on starts from now. Leave Metrics off if you already scrape this cluster: both count the same requests.</p>
      </fieldset>

      <div className="space-y-1.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-[12px] text-muted">Headers (the collector&apos;s key)</span>
          {current && !replace && (
            <button type="button" className={btn} onClick={() => setReplace(true)}>
              Replace headers
            </button>
          )}
        </div>
        {!replace ? (
          <p className="text-[12.5px] text-subtle">{kept.length ? `${kept.join(", ")}: kept as set (values are never shown).` : "None."}</p>
        ) : (
          <>
            {rows.map((r, i) => (
              <div key={i} className="flex min-w-0 flex-wrap gap-2 sm:flex-nowrap">
                <input aria-label={`Header ${i + 1} name`} value={r.name} onChange={(e) => setRows((x) => x.map((y, j) => (j === i ? { ...y, name: e.target.value } : y)))} placeholder="Authorization" className={`${input} min-w-0 flex-1 font-mono text-[12px] sm:w-48 sm:flex-none`} spellCheck={false} />
                <input aria-label={`Header ${i + 1} value`} type="password" autoComplete="off" value={r.value} onChange={(e) => setRows((x) => x.map((y, j) => (j === i ? { ...y, value: e.target.value } : y)))} placeholder={current?.headers.includes(r.name) ? "new value" : "value"} className={`${input} min-w-0 flex-[2] font-mono text-[12px]`} spellCheck={false} />
                <button type="button" aria-label={`Remove header ${i + 1}`} className="p-1 text-subtle hover:text-fg" onClick={() => setRows((x) => x.filter((_, j) => j !== i))}>
                  <X size={14} strokeWidth={1.5} />
                </button>
              </div>
            ))}
            <div className="flex flex-wrap items-center gap-2">
              <button type="button" className={btn} disabled={rows.length >= 8} onClick={() => setRows((x) => [...x, { name: "", value: "" }])}>
                <Plus size={14} strokeWidth={1.5} aria-hidden /> Add header
              </button>
              <span className="text-[12px] text-subtle">{current ? "These replace every header it has (none listed: it sends none)." : "At most 8. Sealed by roll and never shown again."}</span>
            </div>
          </>
        )}
        <p className={`text-[12px] ${moved && !replace ? "text-danger" : "text-subtle"}`}>
          {moved && !replace
            ? "This is another collector (scheme, host or port): give its headers again, or replace them with none. A key only goes where it was given for."
            : "Values are write-only: a new value replaces the old one. Moving to another collector (scheme, host or port) needs its headers again."}
        </p>
      </div>

      {err && <p className="text-[12.5px] text-danger">{err}</p>}
      <div className="flex gap-2">
        <button type="submit" className={primary} disabled={busy}>
          {busy ? <span className="shimmer">Saving…</span> : current ? "Save changes" : "Start pushing"}
        </button>
        <button type="button" className={btn} onClick={onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
