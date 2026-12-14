/**
 * A cluster's metrics outside roll (the Performance tab): the Prometheus scrape target to copy,
 * and the push over OTLP (`/v1/search/clusters/{id}/export`, crates/search-control/src/exports.rs)
 * to up to `max_targets` collectors, each with its encoding (OTLP's JSON or protobuf), its status, each stream's state, a test send, a
 * skip of a batch the collector refuses and removal. Header values are write-only: the API answers their names, and a value typed here
 * replaces the one it has. docs/search/guides/metrics-prometheus-datadog.md is the guide.
 */

import { ExternalLink, Pencil, Plus, Send, Share2, SkipForward, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import {
  DEFAULT_EXPORT_TARGET,
  EXPORT_ENCODINGS,
  EXPORT_STREAMS,
  exactStreamsError,
  exportTargetNameError,
  formatCount,
  searchApi,
  type ExportEncoding,
  type ExportStream,
  type SearchCluster,
  type SearchExport,
  type SearchExportBody,
  type SearchExports,
  type SearchExportStream,
} from "@/lib/search-api";
import { agoMs } from "@/lib/time";
import { usePageVisible } from "../apps/live";
import { btn, Connecting, CopyButton, danger, input, primary, useCopy } from "../ui";

const GUIDE = "https://github.com/roll-sh/roll/blob/main/docs/search/guides/metrics-prometheus-datadog.md";

const STREAM_LABEL: Record<ExportStream, string> = { metrics: "Metrics", slowlog: "Slow log", audit: "Audit log" };
const ENCODING_LABEL: Record<ExportEncoding, string> = { json: "JSON", protobuf: "Protobuf" };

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
  const [data, setData] = useState<SearchExports | undefined>(undefined);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  /** The target being changed, or `null` for a new one. */
  const [editing, setEditing] = useState<string | null | undefined>(undefined);
  const [note, setNote] = useState<string | null>(null);
  const [actErr, setActErr] = useState<string | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [busy, setBusy] = useState(false);
  const { copied, copy } = useCopy();
  const visible = usePageVisible();
  const scrape = searchApi.prometheusUrl(id);

  const load = useCallback(async () => {
    try {
      setData(await searchApi.export(id));
      setLoadErr(null);
    } catch (e) {
      setLoadErr(message(e));
    }
  }, [id]);

  // Looked at again every 30 s, and every 3 s while a test waits for the collector's answer.
  const targets = data?.targets ?? [];
  const queued = targets.some((t) => t.test && "state" in t.test);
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

  const max = data?.max_targets ?? 0;
  const many = targets.length > 1;
  const changing = editing === undefined ? undefined : editing === null ? null : targets.find((t) => t.name === editing) ?? null;
  return (
    <section className="min-w-0 overflow-hidden rounded-xl border border-line bg-panel" aria-label="Export">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5">
        <p className="inline-flex items-center gap-1.5 text-[12px] text-muted">
          <Share2 size={14} strokeWidth={1.5} aria-hidden />
          Export: the cluster&apos;s numbers in Prometheus, Grafana or Datadog
        </p>
        <a href={GUIDE} target="_blank" rel="noreferrer" className="inline-flex min-h-6 items-center gap-1 text-[12px] text-accent hover:underline">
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
          <p className="text-[12px] text-muted">Push over OTLP: metrics, the slow log and the audit log to your collectors</p>
          {targets.length > 0 && editing === undefined &&
            (targets.length < max ? (
              <button type="button" className={btn} onClick={() => setEditing(null)}>
                <Plus size={14} strokeWidth={1.5} aria-hidden /> Add a collector
              </button>
            ) : (
              <span className="text-[12px] text-subtle">Up to {max} collectors: remove one to add another</span>
            ))}
        </div>

        {data === undefined && !loadErr && <Connecting shape="lines" rows={2} label="Reading the export…" />}
        {loadErr && <p className="text-[12.5px] text-danger">The export didn&apos;t load: {loadErr}</p>}

        {data && targets.length === 0 && editing === undefined && (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="max-w-xl text-[12.5px] text-subtle">Not set. roll sends each finished minute and every new slow log and audit entry over OTLP/HTTP to a collector on a public https address, at least once, and keeps its place across restarts.</p>
            <button type="button" className={btn} onClick={() => setEditing(null)}>
              <Plus size={14} strokeWidth={1.5} aria-hidden /> Set up push
            </button>
          </div>
        )}

        {editing === undefined &&
          targets.map((ex) => (
            <Target
              key={ex.name}
              ex={ex}
              named={many || ex.name !== DEFAULT_EXPORT_TARGET}
              asking={asking?.target === ex.name ? asking.what : null}
              busy={busy}
              onAsk={(what) => setAsking(what ? { target: ex.name, what } : null)}
              onChange={() => setEditing(ex.name)}
              onTest={() => void act(async () => (await searchApi.testExport(id, ex.name), null))}
              onRemove={() => void act(async () => (await searchApi.deleteExport(id, ex.name), many ? `Collector ${ex.name} removed.` : "Export removed."))}
              onSkip={(s) =>
                void act(async () => {
                  const r = await searchApi.skipExport(id, ex.name, s);
                  return r.skipped == null ? `Skipped the ${STREAM_LABEL[s].toLowerCase()}'s unreadable audit object.` : `Skipped ${formatCount(r.skipped)} ${r.skipped === 1 ? "record" : "records"} of the ${STREAM_LABEL[s].toLowerCase()}: the collector never gets them.`;
                })
              }
            />
          ))}

        {changing !== undefined && data && (
          <ExportForm
            current={changing}
            taken={targets.map((t) => t.name)}
            busy={busy}
            onCancel={() => {
              setEditing(undefined);
              setActErr(null);
            }}
            onSave={(name, body) =>
              void act(async () => {
                await searchApi.setExport(id, name, body);
                setEditing(undefined);
                return changing ? "Saved. Each stream is tried again at once." : "Saved. Send a test to check the collector takes it.";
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

/** What a target's confirm is about: removing it, or skipping a stream's held batch. */
interface Asking {
  target: string;
  what: "remove" | ExportStream;
}

/** One collector: its status, URL and header names, its last test, its streams and its actions. */
function Target({
  ex,
  named,
  asking,
  busy,
  onAsk,
  onChange,
  onTest,
  onRemove,
  onSkip,
}: {
  ex: SearchExport;
  named: boolean;
  asking: Asking["what"] | null;
  busy: boolean;
  onAsk: (what: Asking["what"] | null) => void;
  onChange: () => void;
  onTest: () => void;
  onRemove: () => void;
  onSkip: (s: ExportStream) => void;
}) {
  const test = ex.test;
  const queued = !!test && "state" in test;
  return (
    <div className="space-y-3" role="group" aria-label={`Collector ${ex.name}`}>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-[12.5px]">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-4 gap-y-1" aria-label="Export status">
          {named && <span className="font-mono text-[12px]">{ex.name}</span>}
          <State state={ex.status} />
          <code className="min-w-0 truncate font-mono text-[12px]" title={ex.url}>
            {ex.url}
          </code>
          {ex.exact && <span className="text-subtle">as is</span>}
          {ex.encoding === "protobuf" && <span className="text-subtle">protobuf</span>}
          <span className="text-subtle">{ex.headers.length ? `headers ${ex.headers.join(", ")} (values hidden)` : "no headers"}</span>
        </div>
        <div className="flex flex-wrap gap-2">
          <button type="button" className={btn} disabled={busy || queued} onClick={onTest}>
            <Send size={14} strokeWidth={1.5} aria-hidden /> Send test
          </button>
          <button type="button" className={btn} onClick={onChange}>
            <Pencil size={14} strokeWidth={1.5} aria-hidden /> Change
          </button>
          <button type="button" className={btn} onClick={() => onAsk("remove")}>
            <Trash2 size={14} strokeWidth={1.5} aria-hidden /> Remove
          </button>
        </div>
      </div>
      {ex.paused && <p className="text-[12.5px] text-danger">Paused: {ex.paused.replace(/^paused: /, "")}. Each stream keeps its place; it goes on once they can again, or set it again yourself.</p>}
      {test && (
        <p role="status" className={`text-[12.5px] ${"ok" in test && !test.ok ? "text-danger" : "text-subtle"}`}>
          {"state" in test ? <span className="shimmer">Test queued…</span> : test.ok ? `The collector took the test record ${agoMs(test.at)}.` : `The test failed ${agoMs(test.at)}: ${test.error ?? "no answer"}`}
        </p>
      )}
      <StreamList ex={ex} asking={asking} busy={busy} onAsk={onAsk} onSkip={onSkip} />
      {asking === "remove" && (
        <Sure action={named ? `Remove ${ex.name}` : "Remove the export"} busy={busy} onCancel={() => onAsk(null)} onConfirm={onRemove}>
          Pushing to this collector stops and each of its streams&apos; places goes with it: set it again and it starts from then. Other collectors and the scrape keep working.
        </Sure>
      )}
    </div>
  );
}

function StreamList({ ex, asking, busy, onAsk, onSkip }: { ex: SearchExport; asking: Asking["what"] | null; busy: boolean; onAsk: (s: ExportStream | null) => void; onSkip: (s: ExportStream) => void }) {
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

/** Sets a new target or changes one. On a change, the headers stay unless replaced; replacing
 * them sends every value again. The first target is `default` unless named. */
function ExportForm({ current, taken, busy, onSave, onCancel }: { current: SearchExport | null; taken: string[]; busy: boolean; onSave: (name: string, b: SearchExportBody) => void; onCancel: () => void }) {
  const [name, setName] = useState(current?.name ?? (taken.length ? "" : DEFAULT_EXPORT_TARGET));
  const [url, setUrl] = useState(current?.url ?? "");
  const [exact, setExact] = useState(current?.exact ?? false);
  const [streams, setStreams] = useState<ExportStream[]>(current ? EXPORT_STREAMS.filter((s) => current.streams[s]) : [...EXPORT_STREAMS]);
  // What the target has: JSON for a new one, and for one a rolld from before encodings answers.
  const had: ExportEncoding = current?.encoding ?? "json";
  const [encoding, setEncoding] = useState<ExportEncoding>(had);
  const [replace, setReplace] = useState(!current);
  const [rows, setRows] = useState<Row[]>(current?.headers.length ? current.headers.map((name) => ({ name, value: "" })) : [{ name: "", value: "" }]);
  const [err, setErr] = useState<string | null>(null);
  const kept = current?.headers ?? [];
  const moved = !!current && kept.length > 0 && origin(url) !== null && origin(url) !== origin(current.url);

  const submit = () => {
    const filled = rows.filter((r) => r.name.trim() || r.value);
    const empty = filled.find((r) => !r.name.trim() || !r.value);
    const target = name.trim();
    if (!current) {
      const bad = exportTargetNameError(target);
      if (bad) return setErr(bad);
      if (taken.includes(target)) return setErr(`There's a collector named ${target} already: change it instead.`);
    }
    if (!url.trim()) return setErr("Give the collector's URL.");
    if (!streams.length) return setErr("Pick at least one stream.");
    const mixed = exactStreamsError(exact, streams);
    if (mixed) return setErr(mixed);
    if (replace && empty) return setErr(empty.name.trim() ? `Give ${empty.name.trim()} a value.` : "Give each header a name.");
    setErr(null);
    // Always said: a change that leaves it out keeps the target's.
    const body: SearchExportBody = { url: url.trim(), exact, streams };
    // Said only when it changes: left out, a target keeps its own and a new one sends JSON.
    if (encoding !== had) body.encoding = encoding;
    if (replace) body.headers = Object.fromEntries(filled.map((r) => [r.name.trim(), r.value]));
    onSave(current?.name ?? target, body);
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
      {!current && taken.length > 0 && (
        <label className="block space-y-1">
          <span className="block text-[12px] text-muted">Name (a-z, 0-9 and -)</span>
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="backup" className={`${input} w-full font-mono text-[12px] sm:w-64`} spellCheck={false} autoFocus />
        </label>
      )}
      <label className="block space-y-1">
        <span className="block text-[12px] text-muted">
          {exact ? "Endpoint URL (one signal's, used as is, as you'd give OTEL_EXPORTER_OTLP_LOGS_ENDPOINT or _METRICS_ENDPOINT)" : "Collector URL (the base you'd give OTEL_EXPORTER_OTLP_ENDPOINT: roll adds /v1/metrics and /v1/logs)"}
        </span>
        <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://otlp.example.com:4318" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} autoFocus={!!current || !taken.length} />
      </label>
      <label className="inline-flex items-center gap-1.5 text-[13px]">
        <input type="checkbox" className="accent-accent" checked={exact} onChange={(e) => setExact(e.target.checked)} />
        Use the URL as is (an intake whose paths aren&apos;t OTLP&apos;s own takes one signal at its URL: add a collector for each)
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

      <fieldset className="space-y-1">
        <legend className="text-[12px] text-muted">Encoding</legend>
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-[13px]">
          {EXPORT_ENCODINGS.map((e) => (
            <label key={e} className="inline-flex items-center gap-1.5">
              <input type="radio" name="export-encoding" className="accent-accent" checked={encoding === e} onChange={() => setEncoding(e)} />
              {ENCODING_LABEL[e]}
            </label>
          ))}
        </div>
        <p className="text-[12px] text-subtle">OTLP/HTTP JSON suits most collectors. Pick Protobuf for an intake that takes only that, such as Datadog&apos;s logs intake.</p>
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
                <button type="button" aria-label={`Remove header ${i + 1}`} className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg" onClick={() => setRows((x) => x.filter((_, j) => j !== i))}>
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
          {busy ? <span className="shimmer">Saving…</span> : current ? "Save changes" : taken.length ? "Add collector" : "Start pushing"}
        </button>
        <button type="button" className={btn} onClick={onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
