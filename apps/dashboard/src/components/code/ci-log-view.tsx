import { showNotice } from "@/lib/notice";
import { ArrowDownToLine, ChevronDown, ChevronUp, Copy, Download, Search } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { copyPlain } from "@/lib/clipboard";
import { isCutMarker, LINE_SHOW_MAX, LogText, markMatches, parseLine, parseLineHash, plainLine, searchLines, visibleRange, type Seg, errorLines } from "@/lib/ci-log";
import { btn, input } from "../ui";

/** One row's height, in px: the window's arithmetic depends on every line having it (no wrapping). */
const LH = 20;

/** Styled segments of one line of a log, as text: React escapes it; links are http(s) only. */
export function LogSegs({ segs }: { segs: (Seg & { mark?: boolean })[] }) {
  return (
    <>
      {segs.map((s, i) => {
        const cls = `${s.cls}${s.mark ? " rounded-[2px] bg-accent/25 text-fg" : ""}`;
        if (s.href)
          return (
            <a key={i} href={s.href} target="_blank" rel="noopener noreferrer nofollow" className={`${cls} underline decoration-line-2 underline-offset-2 hover:decoration-current`}>
              {s.text}
            </a>
          );
        return cls ? (
          <span key={i} className={cls}>
            {s.text}
          </span>
        ) : (
          s.text
        );
      })}
    </>
  );
}

/** A line as shown: a very long one is cut on screen (copy and download keep it whole). */
function shown(line: string): { segs: Seg[]; more: number } {
  if (line.length <= LINE_SHOW_MAX) return { segs: parseLine(line), more: 0 };
  return { segs: parseLine(line.slice(0, LINE_SHOW_MAX)), more: line.length - LINE_SHOW_MAX };
}

/** roll's own words in a log (its cut marker), never mistaken for the job's. */
function RollLine({ children }: { children: ReactNode }) {
  return (
    <span className="text-muted italic">
      <span className="mr-2 rounded border border-line-2 px-1 py-px font-sans text-[10px] not-italic text-subtle">roll</span>
      {children}
    </span>
  );
}

/**
 * A few lines of a log, whole, with no window: the end of a failed check's output on the change
 * page. Same rendering as the full view.
 */
export function LogExcerpt({ text, className = "" }: { text: string; className?: string }) {
  const lines = useMemo(() => text.replace(/\n$/, "").split("\n"), [text]);
  return (
    // Wrapped, not scrolled: a check's column is narrow, and a sideways scroller there is out of a
    // keyboard's reach (axe `scrollable-region-focusable`). The run page shows the lines unwrapped.
    <pre dir="ltr" className={`font-mono text-[11.5px] leading-5 [unicode-bidi:isolate] ${className}`}>
      {lines.map((l, i) => (
        <div key={i} className="min-h-5 whitespace-pre-wrap [overflow-wrap:anywhere]">
          <LogSegs segs={shown(l).segs} />
        </div>
      ))}
    </pre>
  );
}

interface Props {
  log: LogText;
  /** Changes when `log` grew. */
  version: number;
  /** The log passed its cap: its last line is roll's marker. */
  cut: boolean;
  /** Still being written: following the tail makes sense. */
  live: boolean;
  /** File name for Download. */
  name: string;
  /** Shown in the status strip (connecting, waiting, the end). */
  status?: ReactNode;
  /** The run failed: once it's ended, the log opens at its first error (GitHub Actions' failed step), not its tail. */
  failed?: boolean;
}

/**
 * A run's whole log (up to 16 MiB, ~200,000 lines) without putting it all in the DOM: only the
 * lines on screen and a margin are rendered, each one row high (no wrapping; the panel scrolls
 * sideways). While the reader is at the bottom it follows the tail; scrolling up stops that and
 * "Follow" starts it again. `#L12` links a line, search finds lines by their shown text, and copy
 * and download take the whole log.
 */
export function LogView({ log, version, cut, live, name, status, failed = false }: Props) {
  const box = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 600 });
  const [follow, setFollow] = useState(true);
  const [hl, setHl] = useState<{ from: number; to: number } | null>(null);
  const [query, setQuery] = useState("");
  const [matches, setMatches] = useState<number[]>([]);
  const [at, setAt] = useState(0);
  const [copied, setCopied] = useState(false);
  const programmatic = useRef(false);
  const lines = log.lines;
  const digits = String(Math.max(lines, 1)).length;

  // Parsed lines, kept while they're near the screen; the last line is parsed again while it grows.
  const cache = useRef(new Map<number, ReturnType<typeof shown>>());
  useEffect(() => {
    cache.current.delete(lines - 1);
    cache.current.delete(lines - 2);
  }, [version, lines]);
  const row = useCallback(
    (i: number) => {
      let r = cache.current.get(i);
      if (!r) {
        if (cache.current.size > 4000) cache.current.clear();
        r = shown(log.line(i));
        cache.current.set(i, r);
      }
      return r;
    },
    [log],
  );

  const scrollTo = useCallback((top: number) => {
    const el = box.current;
    if (!el) return;
    programmatic.current = true;
    el.scrollTop = top;
  }, []);

  // A linked line (#L12, #L12-L20) on arrival: there, highlighted, not following.
  useEffect(() => {
    const read = () => {
      const h = parseLineHash(window.location.hash);
      if (!h) return;
      setHl(h);
      setFollow(false);
    };
    read();
    window.addEventListener("hashchange", read);
    return () => window.removeEventListener("hashchange", read);
  }, []);
  const linked = hl?.from;
  const jumped = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (linked === undefined || jumped.current === linked || lines < linked) return;
    jumped.current = linked;
    const el = box.current;
    if (el) scrollTo(Math.max(0, (linked - 1) * LH - el.clientHeight / 3));
  }, [linked, lines, scrollTo]);

  // Following: the newest line stays in view as the log grows.
  useLayoutEffect(() => {
    const el = box.current;
    if (!el || !follow) return;
    scrollTo(el.scrollHeight);
  }, [follow, version, lines, scrollTo]);

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const measure = () => setView({ top: el.scrollTop, height: el.clientHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const onScroll = () => {
    const el = box.current!;
    setView({ top: el.scrollTop, height: el.clientHeight });
    const bottom = el.scrollTop + el.clientHeight >= el.scrollHeight - LH * 1.5;
    if (programmatic.current) {
      programmatic.current = false;
      return;
    }
    // The reader moved: at the bottom it follows again, anywhere else it stays put.
    setFollow(bottom);
  };

  // Search: debounced, and again as the log grows (at most every second while it's live).
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setMatches([]);
      return;
    }
    const t = setTimeout(() => setMatches(searchLines(log, q)), live ? 1000 : 200);
    return () => clearTimeout(t);
  }, [query, version, log, live]);
  // Enter shows the first match, then steps; a new query starts over.
  const stepped = useRef<number | null>(null);
  useEffect(() => {
    setAt(0);
    stepped.current = null;
  }, [query]);
  const goMatch = useCallback(
    (k: number) => {
      if (!matches.length) return;
      const i = ((k % matches.length) + matches.length) % matches.length;
      stepped.current = i;
      setAt(i);
      setFollow(false);
      const el = box.current;
      if (el) scrollTo(Math.max(0, matches[i] * LH - el.clientHeight / 3));
    },
    [matches, scrollTo],
  );
  const current = matches.length ? matches[Math.min(at, matches.length - 1)] : -1;

  // The lines that read as errors, stepped through with "Errors" (read again as a live log grows).
  const [errors, setErrors] = useState<number[]>([]);
  const [atError, setAtError] = useState(-1);
  useEffect(() => {
    const t = setTimeout(() => setErrors(errorLines(log)), live ? 1000 : 0);
    return () => clearTimeout(t);
  }, [log, version, live]);
  const goError = useCallback(
    (k: number) => {
      if (!errors.length) return;
      const i = ((k % errors.length) + errors.length) % errors.length;
      setAtError(i);
      setFollow(false);
      setHl({ from: errors[i] + 1, to: errors[i] + 1 });
      const el = box.current;
      if (el) scrollTo(Math.max(0, errors[i] * LH - el.clientHeight / 3));
    },
    [errors, scrollTo],
  );
  // A failed run that's over opens where it failed, unless a line was linked.
  const opened = useRef(false);
  useEffect(() => {
    if (opened.current || live || !failed || !errors.length || parseLineHash(window.location.hash)) return;
    opened.current = true;
    goError(0);
  }, [live, failed, errors, goError]);

  const { first, last } = visibleRange(view.top, view.height, LH, lines);
  const q = query.trim();
  const rows: ReactNode[] = [];
  for (let i = first; i < last; i++) {
    const n = i + 1;
    const lit = hl && n >= hl.from && n <= hl.to;
    const marker = isCutMarker(log, i, cut);
    const r = row(i);
    rows.push(
      <div key={i} className={`flex h-5 min-w-max ${lit ? "bg-accent/10" : i === current ? "bg-fg/[0.06]" : "hover:bg-fg/[0.03]"}`} style={{ transform: `translateY(${first * LH}px)` }}>
        <a
          href={`#L${n}`}
          onClick={(e) => {
            e.preventDefault();
            const range = e.shiftKey && hl ? { from: Math.min(hl.from, n), to: Math.max(hl.from, n) } : { from: n, to: n };
            history.replaceState(history.state, "", `#L${range.from}${range.to !== range.from ? `-L${range.to}` : ""}`);
            setHl(range);
            setFollow(false);
          }}
          className="sticky left-0 shrink-0 bg-panel pr-3 pl-3 text-right text-subtle tabular-nums select-none hover:text-fg"
          style={{ width: `${digits + 3}ch` }}
          aria-label={`Line ${n}`}
        >
          {n}
        </a>
        <span className="pr-4 whitespace-pre">
          {marker ? (
            <RollLine>{log.line(i)}</RollLine>
          ) : (
            <>
              <LogSegs segs={q ? markMatches(r.segs, q) : r.segs} />
              {r.more > 0 && <span className="ml-2 font-sans text-[11px] text-subtle italic">… {r.more.toLocaleString("en-US")} more characters on this line (Download has them)</span>}
            </>
          )}
        </span>
      </div>,
    );
  }

  const copyAll = async () => {
    let out = "";
    for (let i = 0; i < log.lines; i++) out += `${plainLine(log.line(i))}\n`;
    // Copied only once it was (a long log goes through the box's own selection over plain http).
    const ok = await copyPlain(out, box.current).then(
      () => true,
      () => (showNotice({ text: "Couldn't copy the log: use Download instead.", error: true }), false),
    );
    if (!ok) return;
    setCopied(true);
    setTimeout(() => setCopied(false), 1200);
  };
  const download = () => {
    const url = URL.createObjectURL(new Blob([log.toString()], { type: "text/plain;charset=utf-8" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = name;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  return (
    <div className="min-w-0 overflow-hidden rounded-xl border border-line bg-panel">
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2">
        <label className="relative flex min-w-0 flex-1 items-center sm:max-w-xs">
          <Search className="pointer-events-none absolute left-2.5 size-3.5 text-subtle" />
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                goMatch(stepped.current === null ? 0 : at + (e.shiftKey ? -1 : 1));
              }
            }}
            placeholder="Search the log"
            aria-label="Search the log"
            spellCheck={false}
            className={`${input} w-full py-1 pl-8 text-[12px]`}
          />
        </label>
        {q && (
          <span className="flex items-center gap-1 font-mono text-[11px] text-subtle tabular-nums">
            {matches.length ? `${Math.min(at, matches.length - 1) + 1}/${matches.length.toLocaleString("en-US")}` : "0"}
            <button type="button" onClick={() => goMatch(at - 1)} disabled={!matches.length} className="grid size-6 place-items-center rounded-md hover:bg-panel-2 hover:text-fg disabled:opacity-40" aria-label="Previous match">
              <ChevronUp className="size-3.5" />
            </button>
            <button type="button" onClick={() => goMatch(at + 1)} disabled={!matches.length} className="grid size-6 place-items-center rounded-md hover:bg-panel-2 hover:text-fg disabled:opacity-40" aria-label="Next match">
              <ChevronDown className="size-3.5" />
            </button>
          </span>
        )}
        <span className="ml-auto flex items-center gap-1.5">
          {errors.length > 0 && (
            <button type="button" onClick={() => goError(atError + 1)} className={`${btn} text-danger`} title="Each line that reads as an error, in turn">
              {atError >= 0 ? `Error ${atError + 1} of ${errors.length}` : `${errors.length >= 1000 ? "1000+" : errors.length} ${errors.length === 1 ? "error" : "errors"}`}
            </button>
          )}
          {live && (
            <button
              type="button"
              onClick={() => setFollow(true)}
              aria-pressed={follow}
              className={`${btn} ${follow ? "border-accent/40 text-accent" : ""}`}
              title={follow ? "Following the end of the log; scroll up to stop" : "Jump to the end and follow it"}
            >
              <ArrowDownToLine className="size-3.5" /> {follow ? "Following" : "Follow"}
            </button>
          )}
          <button type="button" onClick={copyAll} disabled={!lines} className={btn} title="Copy the whole log as text">
            <Copy className="size-3.5" /> {copied ? "Copied" : "Copy"}
          </button>
          <button type="button" onClick={download} disabled={!lines} className={btn} title="Download the whole log">
            <Download className="size-3.5" /> <span className="hidden sm:inline">Download</span>
          </button>
        </span>
      </div>
      <div
        ref={box}
        onScroll={onScroll}
        dir="ltr"
        tabIndex={0}
        role="log"
        aria-label="Log"
        className="relative h-[max(18rem,calc(100dvh-30rem))] overflow-auto overscroll-contain font-mono text-[12px] leading-5 [unicode-bidi:isolate] outline-none"
      >
        <div style={{ height: lines * LH + LH }} className="min-w-full">
          {rows}
        </div>
        {lines === 0 && <div className="absolute inset-x-0 top-0 px-4 py-3 font-sans text-[12px] text-subtle">{status ?? "Nothing printed yet."}</div>}
      </div>
      <div className="flex min-h-9 flex-wrap items-center gap-x-3 gap-y-1 border-t border-line px-3 py-1.5 text-[11.5px] text-subtle">
        <span className="font-mono tabular-nums">{lines.toLocaleString("en-US")} lines</span>
        {lines > 0 && status}
      </div>
    </div>
  );
}
