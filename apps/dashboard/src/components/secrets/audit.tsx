import { Check, Copy, Download, Pause, Play, Plus, Radio, Send, ShieldAlert, ShieldCheck, Trash2 } from "lucide-react";
import { copySecret } from "@/lib/clipboard";
import { useEffect, useState } from "react";
import type { AuditEntry, AuditFilter, AuditFormat, Sink, SinkFormat } from "@/lib/secrets-api";
import { Picker, type PickerOption } from "../agents/ui/picker";
import { Select } from "../agents/ui/select";
import { actorOptions, usePeople } from "./people";
import { Link } from "@/components/link";
import { secretsHref, useSecrets } from "./secrets-page";
import { ActorMark, ApprovalMark, ago, button, card, dangerButton, ErrorNote, errorText, field, sized, ghost, primary, saveText, Section, stamp, Teach, useLoad } from "./ui";

const PAGE = 100;
/** Action families the filter offers (`action` is a prefix: `secrets.` is every key read and write). */
const ACTIONS: PickerOption[] = [
  { id: "secrets.reveal", label: "Reveals", hint: "secrets.reveal" },
  { id: "secrets.export", label: "Exports", hint: "secrets.export" },
  { id: "secrets.resolve", label: "Resolves (roll run, apps)", hint: "secrets.resolve" },
  { id: "secrets.", label: "Every key read and write", hint: "secrets.*" },
  { id: "request.", label: "Change requests", hint: "request.*" },
  { id: "secrets.leaked", label: "Leaks", hint: "secrets.leaked" },
  { id: "secrets.scan", label: "Scans", hint: "secrets.scan" },
  { id: "share.", label: "Shares", hint: "share.*" },
  { id: "sync.", label: "Syncs", hint: "sync.*" },
  { id: "identity.", label: "Workload identities", hint: "identity.*" },
  { id: "folder.", label: "Folders", hint: "folder.*" },
  { id: "env.", label: "Environments", hint: "env.*" },
  { id: "backup.", label: "Backups", hint: "backup.*" },
];
const ALL = "*";
const SINCE = [
  { value: "all", label: "All time" },
  { value: "1", label: "Last 24 hours" },
  { value: "7", label: "Last 7 days" },
  { value: "30", label: "Last 30 days" },
] as const;
type Since = (typeof SINCE)[number]["value"];

/** One line on the log's hash chain: how far roll's signed digests vouch for it, or where it breaks. */
function Integrity() {
  const { api } = useSecrets();
  const { data: v } = useLoad(() => api.verifyAudit(), [api]);
  if (!v || v.head === null) return null;
  if (!v.ok && v.broken) {
    return (
      <p className="mb-3 flex items-center gap-1.5 text-[12px] text-danger" role="alert">
        <ShieldAlert className="size-3.5" strokeWidth={1.5} /> The audit log doesn't verify{v.broken.seq ? ` at #${v.broken.seq}` : ""}: {v.broken.detail}
      </p>
    );
  }
  return (
    <p className="mb-3 flex items-center gap-1.5 text-[12px] text-muted" title="Each row is hashed with the one before it, and roll signs the chain hourly; roll secrets audit verify checks an export offline">
      <ShieldCheck className="size-3.5" strokeWidth={1.5} />
      {v.through !== null && v.signed_at !== null ? `Verified through #${v.through}, signed ${ago(v.signed_at)}` : `Chained through #${v.head}, not signed yet`}
      {v.unchained > 0 && <span className="text-subtle">· {v.unchained} older rows unchained</span>}
    </p>
  );
}

/** Every reveal, export, resolve and write, newest first (values never appear here). */
export function AuditView() {
  const { api, envs, project } = useSecrets();
  const [env, setEnv] = useState(ALL);
  const [key, setKey] = useState("");
  const [actor, setActor] = useState("");
  const [action, setAction] = useState("");
  const [since, setSince] = useState<Since>("all");
  const { dir, me } = usePeople();
  const [now] = useState(() => Date.now());
  const [rows, setRows] = useState<AuditEntry[] | null>(null);
  const [end, setEnd] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const filter: AuditFilter = {
    env: env === ALL ? undefined : env,
    key: key.trim() || undefined,
    actor: actor.trim() || undefined,
    action: action.trim() || undefined,
    since: since === "all" ? undefined : now - Number(since) * 86_400_000,
    limit: PAGE,
  };
  const sig = JSON.stringify(filter);
  // The list leaves out roll's hourly signed digests unless asked for by action; exports keep them
  // (an export is verified with them).
  const listed: AuditFilter = { ...filter, digests: filter.action ? undefined : false };

  // Filters typed into fields settle for a moment before they load.
  useEffect(() => {
    let live = true;
    const t = setTimeout(() => {
      api.audit(listed).then(
        (r) => {
          if (!live) return;
          setRows(r);
          setEnd(r.length < PAGE);
          setError(null);
        },
        (e) => live && setError(errorText(e)),
      );
    }, 200);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [api, sig]);

  const older = () => {
    const last = rows?.[rows.length - 1];
    if (!last) return;
    api.audit({ ...listed, before: last.id }).then(
      (r) => {
        setRows((x) => [...(x ?? []), ...r]);
        setEnd(r.length < PAGE);
      },
      (e) => setError(errorText(e)),
    );
  };

  const [exporting, setExporting] = useState<AuditFormat | null>(null);
  const exportAs = async (format: AuditFormat) => {
    setExporting(format);
    setError(null);
    try {
      saveText(`${project.name}.audit.${format}`, await api.auditText(filter, format), format === "csv" ? "text/csv" : "application/x-ndjson");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setExporting(null);
    }
  };

  return (
    <div className="mx-auto max-w-5xl space-y-8 px-4 py-5">
      <div>
        <div className="flex flex-wrap items-start gap-x-3">
          <Integrity />
          <Link href={`${secretsHref(project.id, { view: "environments" })}#audit-streams`} className="mb-3 ml-auto text-[12px] text-accent hover:underline">
            Stream it to a SIEM
          </Link>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Select label="Environment" value={env} onChange={setEnv} options={[{ value: ALL, label: "All environments" }, ...envs.map((e) => ({ value: e.slug, label: e.name }))]} className="w-44" />
          <input value={key} onChange={(e) => setKey(e.target.value)} placeholder="Key" aria-label="Key" className={`${sized} w-40 font-mono`} />
          <Picker label="Actor" placeholder="Anyone" searchPlaceholder="A person, a token…" value={actor || null} onChange={(v) => setActor(v ?? "")} options={actorOptions(dir, me)} custom clearable className="w-52" />
          <Picker label="Action" placeholder="Any action" searchPlaceholder="Reveals, writes, requests…" value={action || null} onChange={(v) => setAction(v ?? "")} options={ACTIONS} custom clearable className="w-52" />
          <Select label="Since" value={since} onChange={setSince} options={SINCE} className="w-36" />
          <span className="ml-auto flex items-center gap-1" title="These filters as a file, up to 10,000 rows (exporting is audited too)">
            {(["csv", "jsonl"] as const).map((f) => (
              <button key={f} className={button} disabled={!!exporting} onClick={() => exportAs(f)}>
                <Download className="size-3.5" /> {exporting === f ? "Exporting…" : f.toUpperCase()}
              </button>
            ))}
          </span>
        </div>
        <ErrorNote error={error} className="mt-3" />
        {rows && rows.length === 0 ? (
          <Teach title="Nothing in the audit log matches" cli={[`roll secrets audit -p ${project.name} --key DATABASE_URL`]}>
            Every reveal, export, resolve and write is recorded here with who did it, from where and to which keys. Values never are. Rows are kept for 400 days.
          </Teach>
        ) : (
          <div className="mt-3 scroll-fade-x overflow-x-auto">
            <table className="w-full text-[12px] sm:min-w-[720px]">
              <thead>
                <tr className="text-left text-[11px] text-subtle">
                  <th className="py-1.5 pr-3 font-medium">When</th>
                  <th className="py-1.5 pr-3 font-medium">Actor</th>
                  <th className="py-1.5 pr-3 font-medium max-sm:hidden">Action</th>
                  <th className="py-1.5 pr-3 font-medium max-sm:hidden">Where</th>
                  <th className="py-1.5 font-medium">What</th>
                </tr>
              </thead>
              <tbody>
                {rows?.map((r) => (
                  <tr key={r.id} className="border-t border-line align-top">
                    <td className="py-1.5 pr-3 whitespace-nowrap text-muted" title={stamp(r.at)}>
                      {ago(r.at)}
                    </td>
                    <td className="max-w-40 py-1.5 pr-3 text-soft">
                      <ActorMark who={r.actor} asOperator={r.as_operator} />
                      {r.approval && <span className="block"><ApprovalMark approval={r.approval} /></span>}
                    </td>
                    <td className="py-1.5 pr-3 font-mono text-[11.5px] whitespace-nowrap max-sm:hidden">{r.action}</td>
                    <td className="py-1.5 pr-3 font-mono text-[11px] whitespace-nowrap text-muted max-sm:hidden">
                      {r.environment ?? "—"}
                      {r.path && r.path !== "/" ? r.path : ""}
                    </td>
                    {/* The last column takes what's left and never widens the table: long text clamps, whole on hover. */}
                    <td className="w-full max-w-0 py-1.5">
                      {/* A phone has no room for the action and where columns: they lead the row's text. */}
                      <span className="block font-mono text-[11px] text-muted sm:hidden">
                        {r.action}
                        {r.environment ? ` · ${r.environment}${r.path && r.path !== "/" ? r.path : ""}` : ""}
                      </span>
                      <span className="line-clamp-2 break-words text-soft" title={r.summary}>
                        {r.summary}
                      </span>
                      {r.keys.length > 0 && (
                        <span className="mt-0.5 block truncate font-mono text-[10.5px] text-subtle" title={r.keys.join(", ")}>
                          {r.keys.join(" ")}
                        </span>
                      )}
                      {r.ip && <span className="ml-1.5 font-mono text-[10.5px] text-faint">{r.ip}</span>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {rows && !end && (
              <button onClick={older} className={`${ghost} mx-auto mt-3 flex`}>
                Older entries
              </button>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

/** Audit streams to a SIEM (`admin`): new rows in order, in signed batches. In Settings, under the project's other set-up. */
export function Streams() {
  const { api } = useSecrets();
  const sinks = useLoad(() => api.sinks(), [api]);
  const [adding, setAdding] = useState(false);
  const [url, setUrl] = useState("");
  const [fromStart, setFromStart] = useState(false);
  const [format, setFormat] = useState<SinkFormat>("roll");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<{ host: string; secret: string } | null>(null);
  const [copied, setCopied] = useState(false);
  const [deleting, setDeleting] = useState<string | null>(null);
  /** The stream whose Pause is being confirmed: a SIEM that stops getting rows is what an intruder wants. */
  const [pausing, setPausing] = useState<string | null>(null);
  /** Streams with a call in flight: one click is one call (a double click paused and resumed). */
  const [inFlight, setInFlight] = useState<ReadonlySet<string>>(() => new Set());
  const run = (s: Sink, call: () => Promise<unknown>) => {
    if (inFlight.has(s.id)) return;
    setInFlight((m) => new Set(m).add(s.id));
    call()
      .catch((e) => setError(errorText(e)))
      .finally(() =>
        setInFlight((m) => {
          const next = new Set(m);
          next.delete(s.id);
          return next;
        }),
      );
  };
  // A test event's answer, by sink.
  const [tested, setTested] = useState<Record<string, string>>({});
  // An HTTPS endpoint, or a roll bucket, search index or stream topic of this project's canvas.
  // A SIEM's own format is an HTTPS endpoint with its token.
  const urlOk = format === "roll" ? /^https:\/\/[^\s/]+/.test(url.trim()) || /^bucket:[a-z0-9][a-z0-9.-]{1,62}$/.test(url.trim()) || /^search:[^\s/]+\/[a-z0-9][a-z0-9._-]{0,254}$/.test(url.trim()) || /^stream:[^\s/]+\/[A-Za-z0-9._-]{1,249}$/.test(url.trim()) : /^https:\/\/[^\s/]+/.test(url.trim()) && token.trim() !== "";

  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      const s = await api.createSink(url.trim(), fromStart, format, token.trim());
      // A SIEM's batches carry its token, not roll's signature: nothing to copy.
      if (format === "roll") setMade({ host: host(s.url), secret: s.secret });
      setAdding(false);
      setUrl("");
      setToken("");
      setFormat("roll");
      setFromStart(false);
      sinks.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const del = (s: Sink) => run(s, () => api.deleteSink(s.id).then(() => (setDeleting(null), sinks.reload())));
  const pause = (s: Sink, paused: boolean) => run(s, () => api.pauseSink(s.id, paused).then(() => (setPausing(null), sinks.reload())));
  const test = (s: Sink) => run(s, () => api.testSink(s.id).then((t) => (setTested((m) => ({ ...m, [s.id]: t.ok ? "took the test event" : `didn't take the test event: ${t.error ?? ""}` })), sinks.reload())));
  const statusText = (s: Sink) => (s.status === "new" ? "nothing sent yet" : s.status === "closing" ? "deleted: taking its last rows" : s.status === "error" && s.failing_since ? `failing, first ${ago(s.failing_since)}` : s.status);

  return (
    <Section
      title="Streams"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add a stream
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">New audit rows go to each HTTPS endpoint in order, in batches of up to 200; a failed batch is sent again, waiting longer after each failure (up to an hour). A paused or deleted stream first takes the row that says so.</p>
      <ErrorNote error={error ?? sinks.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      {made && (
        <div className="fade-in mb-3 rounded-xl border border-accent/40 bg-panel p-3 shadow-card inset-shadow-highlight" role="status">
          <p className="text-[12.5px]">
            <b className="font-medium">{made.host}</b> <span className="text-muted">is added. Copy its signing secret now: it isn&apos;t shown again.</span>
          </p>
          <div className="mt-2 flex items-center gap-2">
            <code aria-label="Signing secret" className="min-w-0 flex-1 break-all rounded-md border border-line-2 bg-panel-2 px-2 py-1.5 font-mono text-[12px] select-all">
              {made.secret}
            </code>
            <button
              className={button}
              onClick={() => {
                void copySecret(made.secret).catch(() => {});
                setCopied(true);
                setTimeout(() => setCopied(false), 1200);
              }}
            >
              {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />} Copy
            </button>
            <button className={ghost} onClick={() => setMade(null)}>
              Done
            </button>
          </div>
          <p className="mt-2 text-[11px] text-subtle">
            Check each batch: <span className="font-mono">X-Roll-Signature-256</span> is <span className="font-mono">sha256=</span>HMAC-SHA256(secret, <span className="font-mono">X-Roll-Timestamp + &quot;.&quot; + body</span>) in hex.
          </p>
        </div>
      )}
      {adding && (
        <form
          className="rise mb-3 flex flex-wrap items-end gap-2 rounded-xl border border-line-2 bg-panel p-3"
          onSubmit={(e) => {
            e.preventDefault();
            if (urlOk && !busy) void add();
          }}
        >
          <label className="w-40">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Format</span>
            <select value={format} onChange={(e) => setFormat(e.target.value as SinkFormat)} className={`${field} text-[12px]`}>
              <option value="roll">roll (signed JSON)</option>
              <option value="splunk">Splunk HEC</option>
              <option value="datadog">Datadog logs</option>
              <option value="bearer">Bearer token</option>
            </select>
          </label>
          <label className="min-w-64 flex-1">
            <span className="mb-1 block text-[11px] font-medium text-subtle">{format === "roll" ? <>HTTPS endpoint, or on this canvas: bucket:&lt;name&gt;, search:&lt;cluster&gt;/&lt;index&gt; or stream:&lt;stream&gt;/&lt;topic&gt;</> : "HTTPS endpoint"}</span>
            <input
              autoFocus
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder={{ roll: "https://siem.example.com/roll  or  search:cl_…/roll-audit", splunk: "https://splunk.example.com:8088/services/collector/event", datadog: "https://http-intake.logs.datadoghq.com/api/v2/logs", bearer: "https://collector.example.com/roll" }[format]}
              spellCheck={false}
              className={`${field} font-mono text-[12px]`}
            />
          </label>
          {format !== "roll" && (
            <label className="w-64">
              <span className="mb-1 block text-[11px] font-medium text-subtle">{{ splunk: "HEC token", datadog: "API key", bearer: "Token" }[format]} (sealed, never shown again)</span>
              <input type="password" value={token} onChange={(e) => setToken(e.target.value)} autoComplete="off" spellCheck={false} className={`${field} font-mono text-[12px]`} />
            </label>
          )}
          <label className="flex h-8 items-center gap-1.5 text-[12px] text-muted" title="Otherwise it starts with the rows written from now on">
            <input type="checkbox" checked={fromStart} onChange={(e) => setFromStart(e.target.checked)} className="accent-[var(--accent)]" />
            Send the existing log first
          </label>
          <button type="submit" className={primary} disabled={!urlOk || busy}>
            {busy ? "Adding…" : "Add stream"}
          </button>
          <button type="button" className={ghost} onClick={() => setAdding(false)}>
            Cancel
          </button>
        </form>
      )}
      {sinks.data && sinks.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No streams. Add one to send this project&apos;s audit log to a SIEM as it&apos;s written.</p>
      ) : (
        sinks.data && (
          <div className={`${card} divide-y divide-line`}>
            {sinks.data.map((s) => (
              <div key={s.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <Radio className={`size-3.5 ${s.status === "error" ? "text-danger" : s.status === "ok" ? "text-ok" : "text-subtle"}`} />
                <span className="font-mono text-[12px]" title={s.url}>
                  {host(s.url)}
                </span>
                {s.format !== "roll" && <span className="rounded-full border border-line-2 px-1.5 text-[10.5px] text-muted">{{ splunk: "Splunk", datadog: "Datadog", bearer: "bearer" }[s.format]}</span>}
                <span className={`text-[11.5px] ${s.status === "error" ? "text-danger" : "text-muted"}`}>{statusText(s)}</span>
                {s.error && (
                  <span className="min-w-0 basis-full truncate pl-6.5 text-[11.5px] text-danger" title={s.error}>
                    {s.error}
                  </span>
                )}
                {tested[s.id] && (
                  <span className="min-w-0 basis-full truncate pl-6.5 text-[11.5px] text-muted" role="status">
                    {host(s.url)} {tested[s.id]}
                  </span>
                )}
                <span className="ml-auto text-[11px] text-subtle">
                  {s.delivered_at ? `last delivered ${ago(s.delivered_at)}` : `added ${ago(s.created_at)}`} · <ActorMark who={s.created_by} />
                </span>
                {pausing === s.id && s.status !== "paused" ? (
                  <span className="flex items-center gap-1">
                    <span className="text-[11.5px] text-muted">{host(s.url)} gets no rows until it&apos;s resumed.</span>
                    <button className={dangerButton} disabled={inFlight.has(s.id)} onClick={() => pause(s, true)}>
                      Pause
                    </button>
                    <button className={ghost} onClick={() => setPausing(null)}>
                      Keep sending
                    </button>
                  </span>
                ) : (
                  s.status !== "closing" && (
                    <span className="flex gap-1">
                      <button className={ghost} disabled={inFlight.has(s.id)} onClick={() => test(s)} aria-label={`Send a test event to ${host(s.url)}`} title="Send a test event">
                        <Send className="size-3.5" />
                      </button>
                      <button
                        className={ghost}
                        disabled={inFlight.has(s.id)}
                        onClick={() => (s.status === "paused" ? pause(s, false) : setPausing(s.id))}
                        aria-label={`${s.status === "paused" ? "Resume" : "Pause"} the stream to ${host(s.url)}`}
                        title={s.status === "paused" ? "Resume: it takes every row since it paused" : "Pause: it holds the rows until you resume it (asks first)"}
                      >
                        {s.status === "paused" ? <Play className="size-3.5" /> : <Pause className="size-3.5" />}
                      </button>
                    </span>
                  )
                )}
                {pausing === s.id && s.status !== "paused" ? null : deleting === s.id ? (
                  <span className="flex gap-1">
                    <button className={dangerButton} disabled={inFlight.has(s.id)} onClick={() => del(s)}>
                      Delete
                    </button>
                    <button className={ghost} onClick={() => setDeleting(null)}>
                      Keep
                    </button>
                  </span>
                ) : (
                  <button className={ghost} onClick={() => setDeleting(s.id)} aria-label={`Delete the stream to ${host(s.url)}`}>
                    <Trash2 className="size-3.5" />
                  </button>
                )}
              </div>
            ))}
          </div>
        )
      )}
    </Section>
  );
}

function host(url: string) {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}
