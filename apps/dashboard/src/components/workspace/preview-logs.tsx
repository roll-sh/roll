import { RefreshCw } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { BUSY, followLogs, previewsApi, type KeptOutput, type Preview } from "@/lib/previews-api";
import { isProblem, keptGroups, keptLabel, logFilter, logLevel } from "@/lib/preview-logs";
import { Connecting } from "../loading";
import { errorText, since, useVisible } from "./previews-common";

/** Lines a followed log keeps. */
const LOG_KEEP = 2000;

/** What the tab shows: the service's output now, a running job's as it comes, or a kept one. */
type Source = { live: string } | { job: string } | { kept: KeptOutput };

const key = (k: Pick<KeptOutput, "head" | "attempt" | "what">) => `kept:${k.head}:${k.attempt}:${k.what}`;

/** The sheet's Logs tab: a service's output (followed while it runs), a running job's, or what
 * the preview keeps of its starts' and jobs' output, picked by head and attempt, newest first. */
export function Logs({ preview: p }: { preview: Preview }) {
  const [service, setService] = useState(p.services[0]?.name ?? "");
  const [pick, setPick] = useState("live");
  const [kept, setKept] = useState<KeptOutput[]>([]);
  // Each line, and whether it came on stderr (known while it's followed; a tail read once doesn't say).
  const [lines, setLines] = useState<{ text: string; stderr: boolean }[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [n, setN] = useState(0);
  // A filter over what's shown (text, or `/regex/`), warnings-and-worse only and stderr only: in
  // the browser, on the masked lines, never sent anywhere.
  const [q, setQ] = useState("");
  const [problems, setProblems] = useState(false);
  const [stderrOnly, setStderrOnly] = useState(false);
  const busy = BUSY.has(p.state);
  const source: Source = pick.startsWith("job:") ? { job: pick.slice(4) } : pick.startsWith("kept:") ? { kept: kept.find((k) => key(k) === pick) ?? kept[0] } : { live: service };
  // A running service's log, or a running job's, follows as it comes (pushed) while the page is
  // in view; anything else is read once.
  const running = "live" in source && p.services.some((x) => x.name === service && x.state === "running");
  const follows = running || "job" in source;
  const visible = useVisible();
  const sourceKey = "kept" in source ? (source.kept ? key(source.kept) : "") : "job" in source ? `job:${source.job}` : `live:${service}`;
  useEffect(() => {
    if (!visible || !p.services.length) return;
    let live = true;
    setError(null);
    if ("kept" in source) {
      if (!source.kept) return;
      setLines(null);
      previewsApi.keptLogs(p.id, source.kept).then(
        (l) => live && setLines(l.lines.map((text) => ({ text, stderr: false }))),
        (e) => live && setError(errorText(e)),
      );
      return () => {
        live = false;
      };
    }
    if (!follows) {
      previewsApi.logs(p.id, { service, lines: 300 }).then(
        (l) => {
          if (!live) return;
          setLines(l.lines.map((text) => ({ text, stderr: false })));
          setKept(l.kept ?? []);
        },
        (e) => live && setError(errorText(e)),
      );
      return () => {
        live = false;
      };
    }
    // Followed: what's kept is read apart (the stream doesn't say).
    previewsApi.logs(p.id, { service, lines: 1 }).then(
      (l) => live && setKept(l.kept ?? []),
      () => {},
    );
    const abort = new AbortController();
    let got: { text: string; stderr: boolean }[] = [];
    setLines(null);
    followLogs(
      p.id,
      "job" in source ? { job: source.job } : { service },
      300,
      (text, stderr) => {
        got = [...got.slice(-(LOG_KEEP - 1)), { text, stderr }];
        if (live) setLines(got);
      },
      abort.signal,
    ).then(
      () => live && setLines(got),
      (e) => live && !abort.signal.aborted && setError(errorText(e)),
    );
    return () => {
      live = false;
      abort.abort();
    };
    // `source` is named by `sourceKey`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [p.id, sourceKey, follows, visible, n]);
  // It follows the newest line, as a log view does, unless its person scrolled up to read.
  const box = useRef<HTMLPreElement>(null);
  const stuck = useRef(true);
  useLayoutEffect(() => {
    if (stuck.current && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [lines]);
  const filter = logFilter(q);
  const shown = (lines ?? []).map(({ text, stderr }) => ({ line: text, stderr, level: logLevel(text) })).filter((l) => (filter ? filter(l.line) : true) && (!problems || isProblem(l.level)) && (!stderrOnly || l.stderr));
  if (!p.services.length) return <p className="text-[11.5px] text-subtle">No services, so no logs.</p>;
  const field = "h-7 min-w-0 rounded-md border border-line-2 bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60";
  const shownKept = "kept" in source ? source.kept : undefined;
  return (
    <>
      <div className="mb-2 flex items-center gap-2">
        {"live" in source && (
          <select aria-label="Service" value={service} onChange={(e) => setService(e.target.value)} className={`${field} flex-1`}>
            {p.services.map((s) => (
              <option key={s.name} value={s.name}>
                {s.name}
              </option>
            ))}
          </select>
        )}
        <select aria-label="Output" value={pick} onChange={(e) => setPick(e.target.value)} className={`${field} flex-1`}>
          <option value="live">Now</option>
          {busy && (
            <>
              <option value="job:release">release, as it runs</option>
              <option value="job:seed">seed, as it runs</option>
            </>
          )}
          {keptGroups(kept).map(({ head, items }) => (
            <optgroup key={head} label={`at ${head.slice(0, 12)}`}>
              {items.map((k) => (
                <option key={key(k)} value={key(k)}>
                  {keptLabel(k)}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
        <button onClick={() => setN((x) => x + 1)} aria-label="Read the logs again" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <RefreshCw className="size-3.5" />
        </button>
      </div>
      {shownKept && (
        <p className="mb-1.5 font-mono text-[10.5px] text-subtle">
          Kept {since(shownKept.at)}
          {shownKept.cut ? ": its last 1 MiB" : ""}, masked as its logs are.
        </p>
      )}
      <div className="mb-2 flex items-center gap-2">
        <input
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder="Filter (text or /regex/)"
          aria-label="Filter the log"
          className={`h-7 min-w-0 flex-1 rounded-md border bg-canvas px-2 font-mono text-[11.5px] outline-none focus:border-accent/60 ${filter ? "border-line-2" : "border-danger/60"}`}
        />
        <label className="flex shrink-0 items-center gap-1.5 text-[11.5px] text-soft">
          <input type="checkbox" checked={problems} onChange={(e) => setProblems(e.target.checked)} className="accent-[var(--color-accent)]" />
          Problems only
        </label>
        {running && (
          <label className="flex shrink-0 items-center gap-1.5 text-[11.5px] text-soft">
            <input type="checkbox" checked={stderrOnly} onChange={(e) => setStderrOnly(e.target.checked)} className="accent-[var(--color-accent)]" />
            stderr
          </label>
        )}
      </div>
      {error ? (
        <p className="text-[11.5px] text-danger">{error}</p>
      ) : !lines ? (
        <div className="text-[11.5px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      ) : (
        <>
          {(q.trim() || problems || stderrOnly) && lines.length > 0 && (
            <p className="mb-1.5 font-mono text-[10.5px] text-subtle">{filter ? `${shown.length} of ${lines.length} lines` : "That regex doesn't read: fix it to filter."}</p>
          )}
          <pre
            ref={box}
            onScroll={(e) => {
              const el = e.currentTarget;
              stuck.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
            }}
            className="max-h-[60vh] overflow-auto rounded-lg border border-line-2 bg-canvas p-2.5 font-mono text-[10.5px] leading-relaxed whitespace-pre-wrap text-soft [scrollbar-width:thin]">
            {!lines.length
              ? "No output yet."
              : !shown.length
                ? "No lines match."
                : shown.map(({ line, level, stderr }, i) => (
                    <span key={i} title={stderr ? "stderr" : undefined} className={level === "error" || level === "fatal" ? "text-danger" : level === "warn" || stderr ? "text-fg" : undefined}>
                      {line}
                      {"\n"}
                    </span>
                  ))}
          </pre>
        </>
      )}
    </>
  );
}
