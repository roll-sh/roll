import { ArrowDown, Pause, Play, Search, X } from "lucide-react";
import { Fragment, memo, useEffect, useLayoutEffect, useRef, useState, type ReactNode, useMemo } from "react";
import { approvalLink, deployStatus, instanceStateLabel, instanceTone, type AccessLine, type DeployAnswer, type DeployStatus, type InstanceState, type LogLine, type Tone, type VariablesMove } from "@/lib/apps-api";
import { Link } from "@/components/link";
import { ApiError } from "@/lib/roll-api";
import { stringifySearch } from "@/lib/search";
import { useMarkActions } from "../mark-state";

export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A read's rejection handler for something that may not be there: a 404 is `null` (none), any
 *  other failure stays one (`.catch(absent)`). */
export function absent(e: unknown): null {
  if (e instanceof ApiError && e.status === 404) return null;
  throw e;
}

const TONE_DOT: Record<Tone, string> = {
  busy: "bg-accent pulse-dot",
  ok: "bg-ok",
  error: "bg-danger",
  muted: "bg-subtle",
};

/** A deployment's status: a dot (the accent only while it's on its way) and its word. */
export function DeployBadge({ status, className = "" }: { status: DeployStatus; className?: string }) {
  const s = deployStatus(status);
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12px] ${s.tone === "error" ? "text-danger" : s.tone === "muted" ? "text-muted" : "text-fg"} ${className}`}>
      <i className={`size-1.5 shrink-0 rounded-full ${TONE_DOT[s.tone]}`} />
      {s.label}
    </span>
  );
}

const STATE_DOT = { online: "bg-ok", starting: "bg-accent pulse-dot", idle: "border border-line-2 bg-transparent", failed: "bg-danger" } as const;

export function StateBadge({ state }: { state: InstanceState }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <i className={`inline-block size-2 shrink-0 rounded-full ${STATE_DOT[instanceTone(state)]}`} />
      {instanceStateLabel(state)}
    </span>
  );
}

/** A queued deploy that moved its environment's variables on the way (`variables_move`). */
export interface DeployMove {
  environment: string;
  move: VariablesMove;
}

function deployMove(out: unknown): DeployMove | null {
  const d = out as Partial<DeployAnswer> | null;
  return d && typeof d === "object" && d.variables_move && typeof d.environment === "string" ? { environment: d.environment, move: d.variables_move } : null;
}

/** Runs an action against rolld; a failure shows and plays `error` on every mark. */
export function useRunner(after: () => unknown) {
  const { play } = useMarkActions();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Where to ask for an approved reveal, when that's why it failed (`reveal_approval_required`).
  const [ask, setAsk] = useState<string | null>(null);
  // What failed (the action's key: "firewall", "restart:<instance>"), for the toast to name.
  const [failed, setFailed] = useState<string | null>(null);
  // What a deploy the action queued did with the environment's variables, for a toast to say.
  const [moved, setMoved] = useState<DeployMove | null>(null);
  const run = async <T,>(key: string, fn: () => Promise<T>): Promise<T | undefined> => {
    setBusy(key);
    setError(null);
    setMoved(null);
    try {
      const out = await fn();
      setMoved(deployMove(out));
      await after();
      return out;
    } catch (e) {
      setFailed(key.split(":")[0]);
      setAsk(approvalLink(e));
      setError(message(e));
      play([["error", 1600]]);
      return undefined;
    } finally {
      setBusy(null);
    }
  };
  return { busy, error, failed, ask, setError, moved, setMoved, run };
}
export type Runner = ReturnType<typeof useRunner>;

/** What a deploy's `variables_move` says, as a toast: its words, its dot, and where to look in roll secrets. */
export function moveNote(project: string, { environment, move: m }: DeployMove): { text: string; tone: Tone; href?: string; link?: string } | null {
  const at = (more: Record<string, string> = {}) => `/dashboard/projects/${project}/secrets${stringifySearch({ env: environment, path: m.folder, ...more })}`;
  switch (m.state) {
    case "moved":
      return m.links_refused
        ? { text: `Variables moved to roll secrets (${m.folder}); links stay in roll apps: ${m.links_refused}`, tone: "muted", href: at(), link: "Open in roll secrets" }
        : { text: `Variables moved to roll secrets (${m.folder})`, tone: "ok", href: at(), link: "Open in roll secrets" };
    case "requested":
      return { text: m.moved ? `Change request ${m.request} opened` : `Change request ${m.request} is waiting for approval`, tone: "busy", href: at({ tab: "requests" }), link: "Open the request" };
    case "declined":
      return { text: `Stayed in roll apps: change request ${m.request} ended without being applied`, tone: "muted" };
    case "apps":
      return { text: `Stayed in roll apps: ${m.refused ?? m.message ?? "roll secrets didn't take them"}`, tone: "muted" };
    default:
      return null;
  }
}

/**
 * A runner's error where it can be seen whatever was clicked: fixed to the bottom of the window
 * (Settings is screens tall: a note above the tabs is off-screen), naming what failed, until
 * dismissed or the next action. With `project`, what a queued deploy did with the environment's
 * variables shows there too ([`moveNote`]).
 */
export function RunnerError({ runner, project }: { runner: Runner; project?: string }) {
  const note = !runner.error && project && runner.moved ? moveNote(project, runner.moved) : null;
  if (note)
    return (
      <div role="status" className="rise fixed inset-x-4 bottom-4 z-50 mx-auto flex max-w-xl items-start gap-3 rounded-xl border border-line-2 bg-panel px-4 py-3 text-[13px]">
        <i className={`mt-1.5 size-1.5 shrink-0 rounded-full ${TONE_DOT[note.tone]}`} />
        <p className="min-w-0 flex-1 text-fg">
          {note.text}
          {note.href && (
            <Link href={note.href} className="ml-2 text-accent hover:underline">
              {note.link}
            </Link>
          )}
        </p>
        <button type="button" className="text-muted hover:text-fg" aria-label="Dismiss" onClick={() => runner.setMoved(null)}>
          <X className="size-3.5" strokeWidth={1.5} />
        </button>
      </div>
    );
  if (!runner.error) return null;
  return (
    <div role="alert" className="rise fixed inset-x-4 bottom-4 z-50 mx-auto flex max-w-xl items-start gap-3 rounded-xl border border-danger/40 bg-panel px-4 py-3 text-[13px]">
      <i className="mt-1.5 size-1.5 shrink-0 rounded-full bg-danger" />
      <p className="min-w-0 flex-1 text-fg">
        {runner.failed && <span className="text-muted">{runner.failed.replaceAll("-", " ")} didn't work: </span>}
        {runner.error}
        {runner.ask && (
          <Link href={runner.ask} className="ml-2 text-accent hover:underline">
            Ask for approval
          </Link>
        )}
      </p>
      <button type="button" className="text-muted hover:text-fg" aria-label="Dismiss" onClick={() => runner.setError(null)}>
        <X className="size-3.5" strokeWidth={1.5} />
      </button>
    </div>
  );
}

/** Unix ms as the time of day (and the date when it isn't today). */
export function clock(t: number, withDate = false) {
  const d = new Date(t);
  const time = d.toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
  return withDate ? `${d.toLocaleDateString("en-US", { month: "short", day: "numeric" })} ${time}` : time;
}

/** A deployment as a person tells it apart (Vercel's rollback names its commit, message and age):
 *  its short revision and message, else its id, and when it was deployed. */
export function deployLabel(d: { id: string; revision: string | null; message: string; created_at: number }, now = Date.now()): string {
  const what = [d.revision ? d.revision.slice(0, 7) : null, d.message ? `"${d.message}"` : null].filter(Boolean).join(" ") || d.id;
  return `${what}, deployed ${since(d.created_at, now)}`;
}

/** A line's day, as a log view heads it: "Wed, Dec 10" (the year when it isn't this one's). */
export function dayOf(t: number): string {
  const d = new Date(t);
  return d.toLocaleDateString("en-US", { weekday: "short", month: "short", day: "numeric", ...(d.getFullYear() === new Date().getFullYear() ? {} : { year: "numeric" }) });
}

/** A region as people read it: a node that names none is "This server". */
export function regionName(id: string): string {
  return id === "local" ? "This server" : id;
}

/** Where an environment runs and where the databases it links are, for the overview: "us-east-1 · Postgres in us-east-1". */
export function regionLine(env: { region?: string; databases_in?: { kind: string; region: string }[] }): string {
  const kinds: Record<string, string> = { postgres: "Postgres" };
  const where = [...new Set((env.databases_in ?? []).map((d) => `${kinds[d.kind] ?? d.kind} in ${regionName(d.region)}`))];
  return [regionName(env.region ?? "local"), ...where].join(" · ");
}

export function since(t: number, now = Date.now()) {
  const s = Math.max(0, Math.floor((now - t) / 1000));
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

/** How long something lasted: "45s", "12m", "3h 5m", "2d 4h". */
export function lasted(ms: number) {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

/** How far ahead `t` is: "in 4m", "in 3h", "in 2d". */
export function until(t: number, now = Date.now()) {
  const s = Math.max(0, Math.floor((t - now) / 1000));
  if (s < 60) return "in under a minute";
  if (s < 3600) return `in ${Math.round(s / 60)}m`;
  if (s < 86400) return `in ${Math.round(s / 3600)}h`;
  return `in ${Math.round(s / 86400)}d`;
}

/** A line's colour: what the app says its level is when it says one (an nginx notice on stderr
 *  isn't an error), else its stream. */
export function lineTone(l: LogLine): string {
  if (l.level === "error" || l.level === "fatal") return "text-danger";
  if (l.level) return l.level === "debug" || l.level === "trace" ? "text-muted" : "text-fg";
  return STREAM_TEXT[l.stream];
}

const STREAM_TEXT: Record<LogLine["stream"], string> = {
  stdout: "text-fg",
  stderr: "text-danger",
  build: "text-soft",
  system: "text-muted",
  http: "text-fg",
};

/** Why roll answered a request itself, as a person reads it. */
const BY: Record<NonNullable<AccessLine["by"]>, string> = {
  allow_list: "not on the allow list",
  firewall: "firewall rule",
  rate_limit: "rate limited",
  private: "private environment",
  maintenance: "maintenance",
  wake: "couldn't wake",
  capped: "spending limit",
  paused: "paused",
  not_deployed: "not deployed",
  moving: "moving nodes",
  unavailable: "settings unreadable",
};

/** An access line as a person reads it: `GET /path 200 12ms`, a 5xx in red, a cold start's wait. */
function AccessText({ text, onBlock, onTrace }: { text: string; onBlock?: (ip: string) => Promise<unknown>; onTrace?: (trace: string) => void }) {
  let a: AccessLine;
  try {
    a = JSON.parse(text) as AccessLine;
  } catch {
    return <>{text}</>;
  }
  return (
    <>
      <span className="text-muted">{a.method}</span> {a.path} <span className={a.status >= 500 ? "text-danger" : a.status >= 400 ? "text-soft" : "text-muted"}>{a.status}</span>{" "}
      <span className="text-subtle">
        {a.ms}ms{a.cold ? ` · cold +${a.waited_ms}ms` : ""}
        {a.by ? ` · ${BY[a.by] ?? a.by}` : ""}
        {a.ip ? ` · ${a.ip}` : ""}
      </span>
      {a.trace && onTrace && (
        <button type="button" className="ml-2 text-[11px] text-subtle underline-offset-2 hover:text-fg hover:underline select-none" onClick={() => onTrace(a.trace!)}>
          trace
        </button>
      )}
      {a.ip && onBlock && (
        <SureButton className="ml-2 text-[11px] text-subtle underline-offset-2 hover:text-fg hover:underline select-none" label={`Block ${a.ip}`} sure={`Block ${a.ip}?`} onSure={() => onBlock(a.ip!)}>
          block
        </SureButton>
      )}
    </>
  );
}

/** A log's entries: each line, but a stack trace's lines (`trace`) as one, at its first line. */
export function logEntries(lines: LogLine[]): { line: LogLine; more: LogLine[] }[] {
  const out: { line: LogLine; more: LogLine[] }[] = [];
  const open = new Map<string, { line: LogLine; more: LogLine[] }>();
  for (const l of lines) {
    const k = `${l.instance ?? ""}\u0001${l.stream}`;
    const into = l.trace === "more" ? open.get(k) : undefined;
    if (into) {
      into.more.push(l);
      continue;
    }
    const e = { line: l, more: [] as LogLine[] };
    out.push(e);
    if (l.trace === "start") open.set(k, e);
    else open.delete(k);
  }
  return out;
}

/** A trace's lines past its first, folded past a few until opened. */
function TraceMore({ more, onGroup }: { more: LogLine[]; onGroup?: () => void }) {
  const [open, setOpen] = useState(false);
  const shown = open || more.length <= 3 ? more : more.slice(0, 2);
  return (
    <>
      {shown.map((m, i) => (
        <span key={i} className="block">
          {m.text}
        </span>
      ))}
      <span className="mt-0.5 flex gap-3 text-[11px] text-subtle select-none">
        {shown.length < more.length && (
          <button type="button" className="hover:text-fg" onClick={() => setOpen(true)}>
            {more.length - shown.length} more {more.length - shown.length === 1 ? "line" : "lines"}
          </button>
        )}
        {onGroup && (
          <button type="button" className="text-accent hover:underline" onClick={onGroup}>
            Its group in Errors
          </button>
        )}
      </span>
    </>
  );
}

/**
 * A log in mono: time, (stream and instance), text. Follows the end while it's scrolled there;
 * scrolling up stops following until the end is reached again. A stack trace is one entry.
 */
export function LogView({
  lines,
  columns = false,
  empty,
  className = "h-[420px]",
  onGroup,
  onBlock,
  onTrace,
  onContext,
}: {
  lines: LogLine[];
  columns?: boolean;
  empty: ReactNode;
  className?: string;
  onGroup?: () => void;
  /** A request line's address, denied by a firewall rule (shown as "block" beside it). */
  onBlock?: (ip: string) => Promise<unknown>;
  /** A request line's trace, opened (shown as "trace" beside it). */
  onTrace?: (trace: string) => void;
  /** A line's neighbours, read around its time (a search's hit: "context" beside it). */
  onContext?: (line: LogLine) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [stuck, setStuck] = useState(true);
  const entries = useMemo(() => logEntries(lines), [lines]);
  // The newest SHOWN entries, more on asking: a long log isn't thousands of rows in the page.
  const [pages, setPages] = useState(1);
  const shown = useMemo(() => entries.slice(-SHOWN * pages), [entries, pages]);
  const hidden = entries.length - shown.length;
  const keys = useMemo(() => logKeys(shown.map((e) => e.line)), [shown]);
  useLayoutEffect(() => {
    if (stuck && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [lines, stuck]);
  return (
    <div className="relative">
      <div
        ref={box}
        onScroll={(e) => {
          const el = e.currentTarget;
          setStuck(el.scrollHeight - el.scrollTop - el.clientHeight < 24);
        }}
        className={`overflow-auto rounded-lg border border-line bg-bg py-2 font-mono text-[11.5px] leading-[1.6] ${className}`}
        role="log"
        aria-live="off"
      >
        {lines.length === 0 ? (
          <div className="px-3 text-subtle">{empty}</div>
        ) : (
          <>
            {hidden > 0 && (
              <button type="button" className="mx-3 mb-1 text-[11px] text-muted hover:text-fg" onClick={() => setPages((p) => p + 1)}>
                {hidden.toLocaleString()} earlier {hidden === 1 ? "line" : "lines"}: show {Math.min(hidden, SHOWN).toLocaleString()} more
              </button>
            )}
            {shown.map(({ line, more }, i) => {
              // A day's lines under its date (Railway's and Vercel's log views): a search reads
              // back days, and a time alone reads the same on each of them. Today's need none.
              const day = dayOf(line.t);
              const divider = (i === 0 ? day !== dayOf(Date.now()) : day !== dayOf(shown[i - 1]!.line.t)) ? day : null;
              return (
                <Fragment key={keys[i]}>
                  {divider && (
                    <div role="separator" aria-label={divider} className="sticky top-0 z-[1] bg-inherit px-3 pt-2 pb-0.5 font-sans text-[11px] font-medium text-muted select-none">
                      {divider}
                    </div>
                  )}
                  <LogRow line={line} more={more} columns={columns} onGroup={onGroup} onBlock={onBlock} onTrace={onTrace} onContext={onContext} />
                </Fragment>
              );
            })}
          </>
        )}
      </div>
      {!stuck && lines.length > 0 && (
        <button
          onClick={() => setStuck(true)}
          className="rise absolute right-3 bottom-3 inline-flex items-center gap-1 rounded-md border border-line-2 bg-panel px-2 py-1 text-[11px] text-muted hover:text-fg"
        >
          <ArrowDown className="size-3.5" /> Follow
        </button>
      )}
    </div>
  );
}

/** Entries a log view shows before "show more". */
const SHOWN = 1000;

/** Keys that stay a line's own as lines arrive and old ones fall off the front (a row isn't
 *  rendered again because others moved): its time, origin and length, numbered among equals. */
export function logKeys(lines: LogLine[]): string[] {
  const seen = new Map<string, number>();
  return lines.map((l) => {
    const k = `${l.t}|${l.instance ?? ""}|${l.stream}|${l.text.length}`;
    const n = seen.get(k) ?? 0;
    seen.set(k, n + 1);
    return `${k}|${n}`;
  });
}

const LogRow = memo(function LogRow({ line: l, more, columns, onGroup, onBlock, onTrace, onContext }: { line: LogLine; more: LogLine[]; columns: boolean; onGroup?: () => void; onBlock?: (ip: string) => Promise<unknown>; onTrace?: (trace: string) => void; onContext?: (line: LogLine) => void }) {
  return (
    // On a phone its time, source and level are a row above it (beside, the text had a third of
    // the width: an nginx error took twenty lines).
    <div className="group/row flex gap-3 px-3 hover:bg-fg/[0.03] max-sm:flex-wrap max-sm:gap-y-0 max-sm:pb-1.5">
      <span className="shrink-0 text-subtle tabular-nums select-none" title={new Date(l.t).toLocaleString("en-US", { weekday: "short", month: "short", day: "numeric", year: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false, timeZoneName: "short" })}>
        {clock(l.t)}
      </span>
      {columns && (
        <span className="w-24 shrink-0 truncate text-subtle select-none" title={l.instance ?? l.stream}>
          {l.stream === "stdout" || l.stream === "stderr" ? (l.instance ?? l.stream) : l.stream}
        </span>
      )}
      {l.level && (l.level === "warn" || l.level === "error" || l.level === "fatal") && (
        <span className={`w-9 shrink-0 select-none uppercase ${l.level === "warn" ? "text-muted" : "text-danger"}`} title={`The app says ${l.level}`}>
          {l.level === "fatal" ? "fatal" : l.level === "error" ? "err" : "warn"}
        </span>
      )}
      <span className={`min-w-0 flex-1 [overflow-wrap:anywhere] whitespace-pre-wrap max-sm:order-last max-sm:basis-full ${lineTone(l)}`}>
        {l.stream === "http" ? <AccessText text={l.text} onBlock={onBlock} onTrace={onTrace} /> : l.text}
        {more.length > 0 && <TraceMore more={more} onGroup={onGroup} />}
      </span>
      {onContext && (
        <button type="button" className="shrink-0 text-[11px] text-subtle opacity-0 select-none hover:text-fg group-hover/row:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100" onClick={() => onContext(l)} title="The lines around this one">
          context
        </button>
      )}
    </div>
  );
},
// The same line (lines are kept, not copied, as more arrive) with as many continued: the same
// row. Its entry's array is new on every render, its callbacks the view's.
(a, b) => a.line === b.line && a.more.length === b.more.length && a.columns === b.columns);

/** The bar over a live log: filter text, pause and follow. */
export function LogBar({
  filter,
  onFilter,
  paused,
  onPause,
  live,
  extra,
}: {
  filter: string;
  onFilter: (f: string) => void;
  paused: boolean;
  onPause: (p: boolean) => void;
  live: boolean;
  extra?: ReactNode;
}) {
  return (
    <div className="mb-2 flex flex-wrap items-center gap-2">
      <label className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-lg border border-line bg-panel px-2.5 text-subtle focus-within:border-line-2">
        <Search className="size-3.5 shrink-0" />
        <input value={filter} onChange={(e) => onFilter(e.target.value)} placeholder="Filter" aria-label="Filter the lines" className="min-w-0 flex-1 bg-transparent font-mono text-[12px] text-fg outline-none placeholder:text-subtle" />
      </label>
      {extra}
      <button onClick={() => onPause(!paused)} className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-line px-2.5 text-[12px] text-muted hover:border-line-2 hover:text-fg" aria-pressed={paused}>
        {paused ? <Play className="size-3.5" /> : <Pause className="size-3.5" />}
        {paused ? "Resume" : "Pause"}
      </button>
      <span className="inline-flex items-center gap-1.5 text-[11.5px] text-subtle">
        <i className={`size-1.5 rounded-full ${live && !paused ? "bg-accent pulse-dot" : "bg-subtle"}`} />
        {paused ? "paused" : live ? "live" : "connecting"}
      </span>
    </div>
  );
}

/** Keeps the latest value of something in a ref (for callbacks a stream holds on to). */
export function useLatest<T>(v: T) {
  const r = useRef(v);
  useEffect(() => {
    r.current = v;
  });
  return r;
}

/** The sizes an instance comes in. */
export const CPU = [0.25, 0.5, 1, 2, 4, 8];
export const MEMORY = [256, 512, 1024, 2048, 4096, 8192, 16384];
export const mb = (n: number) => (n >= 1024 ? `${n / 1024} GB` : `${n} MB`);

/**
 * A button for something that's hard to take back (a rollback, a removal, a restart): the first
 * click arms it ("Sure? …" for four seconds), the second does it. Lighter than typing a name,
 * for what doesn't destroy data.
 */
export function SureButton({
  className,
  disabled,
  title,
  label,
  sure,
  onSure,
  children,
}: {
  className: string;
  disabled?: boolean;
  title?: string;
  /** Its accessible name, armed or not (an icon-only button). */
  label?: string;
  /** What the armed button says. */
  sure: string;
  onSure: () => void;
  children: ReactNode;
}) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const t = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(t);
  }, [armed]);
  return (
    <button
      type="button"
      className={`${className} ${armed ? "!text-danger" : ""}`}
      disabled={disabled}
      title={title}
      aria-label={label && (armed ? `${sure} (click again)` : label)}
      onClick={() => {
        if (!armed) return setArmed(true);
        setArmed(false);
        onSure();
      }}
      onBlur={() => setArmed(false)}
    >
      {armed ? <span className="text-[12px]">{sure}</span> : children}
    </button>
  );
}

