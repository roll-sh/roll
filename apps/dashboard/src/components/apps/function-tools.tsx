import { ChevronRight, Send } from "lucide-react";
import { useEffect, useState } from "react";
import { appsApi, followLog, type LogLine, type SentAnswer } from "@/lib/apps-api";
import { parseHeaders, shownBody } from "@/lib/apps-function";
import { input, panel } from "../ui";
import { LogView, message } from "./shared";

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const MAX_LINES = 2000;

/**
 * "Send a request" under a function's editor (Cloud Run's Testing tab, Lambda's test events): a
 * method, a path, headers and a body sent to the environment through roll, past its gates
 * (`POST …/fetch`: a path on it, never a host), and the answer's status, headers and body.
 */
export function SendRequest({ service, env }: { service: string; env: string }) {
  const [method, setMethod] = useState("GET");
  const [path, setPath] = useState("/");
  const [headers, setHeaders] = useState("");
  const [body, setBody] = useState("");
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [answer, setAnswer] = useState<SentAnswer | null>(null);
  const [error, setError] = useState<string | null>(null);
  const bodied = method !== "GET" && method !== "HEAD";
  const send = async () => {
    const h = parseHeaders(headers);
    if (typeof h === "string") {
      setMore(true);
      return setError(h);
    }
    setBusy(true);
    setError(null);
    try {
      setAnswer(await appsApi.sendRequest(service, env, { method, path: path.trim() || "/", headers: h, body: bodied ? body : undefined }));
    } catch (e) {
      setAnswer(null);
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  const area = `${input} w-full resize-y font-mono !text-[12px] leading-relaxed`;
  return (
    <section className={`${panel} p-4`}>
      <h3 className="mb-2.5 text-[13px] font-medium">Send a request</h3>
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (!busy) void send();
        }}
      >
        <select value={method} onChange={(e) => setMethod(e.target.value)} aria-label="Method" className={`${input} !w-auto font-mono !text-[12px]`}>
          {METHODS.map((m) => (
            <option key={m}>{m}</option>
          ))}
        </select>
        <input value={path} onChange={(e) => setPath(e.target.value)} aria-label="Path" spellCheck={false} placeholder="/" className={`${input} min-w-0 flex-1 font-mono !text-[12px]`} />
        <button type="submit" disabled={busy} className="inline-flex shrink-0 items-center gap-1.5 rounded-lg border border-line px-2.5 text-[12px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg disabled:opacity-40">
          <Send className="size-3.5" strokeWidth={1.5} />
          {busy ? "Sending…" : "Send"}
        </button>
      </form>
      <button type="button" aria-expanded={more} onClick={() => setMore(!more)} className="mt-2 inline-flex items-center gap-1 text-[12px] text-muted transition-colors duration-150 hover:text-fg">
        <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${more ? "rotate-90" : ""}`} strokeWidth={1.5} />
        Headers{bodied ? " and body" : ""}
      </button>
      {more && (
        <div className={`mt-2 grid gap-2 ${bodied ? "md:grid-cols-2" : ""}`}>
          <textarea value={headers} onChange={(e) => setHeaders(e.target.value)} aria-label="Headers" spellCheck={false} rows={4} placeholder={"Content-Type: application/json\nAuthorization: Bearer …"} className={area} />
          {bodied && <textarea value={body} onChange={(e) => setBody(e.target.value)} aria-label="Body" spellCheck={false} rows={4} placeholder={'{"hello": "world"}'} className={area} />}
        </div>
      )}
      {error && <p className="mt-2.5 text-[12px] text-danger">{error}</p>}
      {answer && <Answer a={answer} />}
    </section>
  );
}

function Answer({ a }: { a: SentAnswer }) {
  const names = Object.keys(a.headers);
  return (
    <div className="mt-3 border-t border-line pt-3">
      <div className="flex items-center gap-2 text-[12px]">
        <span className={`font-mono font-medium tabular-nums ${a.status >= 400 ? "text-danger" : "text-fg"}`}>{a.status}</span>
        <span className="font-mono text-subtle tabular-nums">{a.took_ms} ms</span>
        {a.truncated && <span className="text-subtle">· the first 256 KiB</span>}
      </div>
      <details className="mt-2 text-[12px]">
        <summary className="cursor-pointer text-muted transition-colors duration-150 hover:text-fg">{names.length} headers</summary>
        <dl className="mt-1.5 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-3 gap-y-0.5 font-mono text-[11.5px]">
          {names.map((n) => (
            <div key={n} className="contents">
              <dt className="text-subtle">{n}</dt>
              <dd className="break-all text-muted">{a.headers[n]}</dd>
            </div>
          ))}
        </dl>
      </details>
      {a.body ? <pre className="mt-2 max-h-80 overflow-auto rounded-lg bg-fg/[0.03] p-2.5 font-mono text-[12px] leading-relaxed whitespace-pre-wrap break-all">{shownBody(a.headers, a.body, a.truncated)}</pre> : <p className="mt-2 text-[12px] text-subtle">No body.</p>}
    </div>
  );
}

/** A function's runtime log, followed beside its build log (the environment's `…/logs`, as the Logs tab reads it). */
export function FunctionLog({ service, env, scheduled }: { service: string; env: string; scheduled: boolean }) {
  const [lines, setLines] = useState<LogLine[]>([]);
  const [open, setOpen] = useState(false);
  useEffect(
    () =>
      followLog(
        { runtime: { service, env } },
        {
          tail: 200,
          onReset: () => setLines([]),
          onOpen: setOpen,
          onLine: (l) => setLines((ls) => (ls.length >= MAX_LINES ? [...ls.slice(1 - MAX_LINES), l] : [...ls, l])),
        },
      ),
    [service, env],
  );
  return (
    <section className="min-w-0">
      <div className="mb-2 flex items-center gap-2">
        <h3 className="text-[13px] font-medium">Runtime log</h3>
        <span className={`size-1.5 rounded-full ${open ? "bg-accent" : "bg-subtle"}`} title={open ? "Following" : "Connecting"} />
      </div>
      <LogView lines={lines} className="h-[460px]" empty={!open ? <span className="shimmer">Connecting…</span> : scheduled ? "Nothing yet: its runs' output shows here." : "Nothing yet: send it a request."} />
    </section>
  );
}
