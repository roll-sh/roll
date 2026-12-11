import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { appsApi, atLeast, followLog, isOperatorOnly, PRODUCTION, type LogLevel, type LogLine, type Service } from "@/lib/apps-api";
import { matchesTerms, splitFilter } from "@/lib/log-where";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Link } from "../link";
import { btn, Connecting, input, LoadError, panel } from "../ui";
import { clock, dayOf, lineTone, message } from "./shared";
import { usePageVisible } from "./live";

/** Lines kept on screen, newest last. */
const KEEP = 2000;
/** How far back a search across the project's services reads. */
const SEARCH_DAYS = 7;

type Line = LogLine & { service: string; key: number };

/**
 * A project's logs in one view (Railway's Log Explorer): each service's runtime log in one
 * environment, followed over its own stream (the same route and permission as its Logs tab, so
 * nothing new reads them) and merged by time, each line named by its service.
 */
/** New lines put where they belong by time (mostly at the end: a late line from one stream sits in place), the newest KEEP kept. */
function placed(all: Line[], more: Line[]): Line[] {
  const next = [...all];
  for (const line of more) {
    let i = next.length;
    while (i > 0 && next[i - 1]!.t > line.t) i--;
    next.splice(i, 0, line);
  }
  return next.length > KEEP ? next.slice(next.length - KEEP) : next;
}

export function ProjectLogs({ project }: { project: WorkspaceProject }) {
  const [services, setServices] = useState<Service[] | null>(null);
  const [envName, setEnvName] = useState(PRODUCTION);
  const [lines, setLines] = useState<Line[]>([]);
  const [paused, setPaused] = useState(false);
  const [filter, setFilter] = useState("");
  const [level, setLevel] = useState<LogLevel | "">("");
  const [only, setOnly] = useState("");
  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const seq = useRef(0);
  // Lines that came while paused: held, and put in place on Resume (a pause never loses lines).
  const held = useRef<Line[]>([]);
  const [heldCount, setHeldCount] = useState(0);
  // Which services' streams are connected: what the page says it's doing (live, connecting, reconnecting).
  const [open, setOpen] = useState<Record<string, boolean>>({});

  // A person who isn't roll's admin sees the project's empty state, as before; any other failure says so.
  const [servicesError, setServicesError] = useState<string | null>(null);
  const loadServices = () =>
    appsApi.services(project.id).then(
      (s) => {
        setServices(s);
        setServicesError(null);
      },
      (e: unknown) => (isOperatorOnly(e) ? setServices([]) : setServicesError(message(e))),
    );
  useEffect(() => {
    void loadServices();
  }, [project.id]);
  const envs = useMemo(() => [...new Set((services ?? []).flatMap((s) => s.environments.map((e) => e.name)))].sort((a, b) => (a === PRODUCTION ? -1 : b === PRODUCTION ? 1 : a.localeCompare(b))), [services]);
  const following = useMemo(() => (services ?? []).filter((s) => s.environments.some((e) => e.name === envName)), [services, envName]);
  const ids = following.map((s) => s.id).join(",");

  // A tab nobody sees follows nothing; shown again, it reads the newest lines afresh.
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    setLines([]);
    const stops = following.map((s) =>
      followLog(
        { runtime: { service: s.id, env: envName } },
        {
          tail: 200,
          onReset: () => setLines((all) => all.filter((l) => l.service !== s.name)),
          onOpen: (o) => setOpen((m) => ({ ...m, [s.id]: o })),
          onLine: (l) => {
            const line: Line = { ...l, service: s.name, key: seq.current++ };
            if (pausedRef.current) {
              held.current = [...held.current.slice(-(KEEP - 1)), line];
              setHeldCount(held.current.length);
              return;
            }
            setLines((all) => placed(all, [line]));
          },
        },
      ),
    );
    return () => stops.forEach((stop) => stop());
    // Restarted when the set of services or the environment changes, not on every poll.
  }, [ids, envName, visible]); // eslint-disable-line react-hooks/exhaustive-deps

  const connected = following.some((f) => open[f.id]);
  // Once a stream was up, a drop reads "Reconnecting" (sse.ts retries on its own).
  const reachedRef = useRef(false);
  if (connected) reachedRef.current = true;
  const reached = reachedRef.current;
  const split = useMemo(() => splitFilter(filter), [filter]);
  // A search back through the stored days across its services (Railway's Log Explorer), shown
  // instead of the live tail until left: each service's own search, merged by time.
  const [found, setFound] = useState<{ q: string; lines: Line[]; failed: string[]; truncated: boolean } | null>(null);
  const [searching, setSearching] = useState(false);
  const searchAll = async () => {
    const { where, words } = splitFilter(filter);
    if (!where && !words) return;
    setSearching(true);
    const since = Date.now() - SEARCH_DAYS * 86_400_000;
    const targets = following.filter((s) => !only || s.name === only);
    const got = await Promise.all(
      targets.map((s) =>
        appsApi.readLogs(s.id, envName, { ...(words ? { q: words } : {}), ...(where ? { where } : {}), level: level || undefined, since, tail: 1000 }).then(
          (r) => ({ s, r }),
          (e: unknown) => ({ s, e: message(e) }),
        ),
      ),
    );
    const merged: Line[] = [];
    for (const g of got) if ("r" in g) for (const l of g.r.lines) merged.push({ ...l, service: g.s.name, key: seq.current++ });
    merged.sort((a, b) => a.t - b.t);
    setFound({ q: filter.trim(), lines: merged.slice(-KEEP), failed: got.flatMap((g) => ("e" in g ? [`${g.s.name} (${g.e})`] : [])), truncated: got.some((g) => "r" in g && g.r.truncated) || merged.length > KEEP });
    setSearching(false);
  };
  const shown = useMemo(() => {
    if (found) return found.lines;
    const q = split.words.toLowerCase();
    return lines.filter((l) => (!only || l.service === only) && (!q || l.text.toLowerCase().includes(q)) && matchesTerms(split.terms, l.text) && atLeast(l, level));
  }, [lines, only, split, level, found]);

  // A line from another day (a search reads back a week) says its date.
  const today = dayOf(Date.now());
  const box = useRef<HTMLDivElement>(null);
  const [stuck, setStuck] = useState(true);
  useLayoutEffect(() => {
    if (stuck && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [shown, stuck]);

  if (services === null && servicesError) return <LoadError what="its services" error={servicesError} onRetry={() => void loadServices()} className="p-6" />;
  if (services === null) return <div className="p-6 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading services…" /></div>;
  if (services.length === 0) return <NoServices project={project} title="Logs">When this project runs a service, its logs show here, together with the others&apos;.</NoServices>;

  return (
    <div className="flex h-full min-h-0 flex-col gap-3 p-4">
      <div className="flex flex-wrap items-center gap-2">
        <select value={envName} onChange={(e) => setEnvName(e.target.value)} aria-label="Environment" className="h-8 rounded-lg border border-line bg-panel px-2 font-mono text-[12px] outline-none">
          {envs.map((e) => (
            <option key={e} value={e}>
              {e}
            </option>
          ))}
        </select>
        <select value={only} onChange={(e) => setOnly(e.target.value)} aria-label="Service" className="h-8 rounded-lg border border-line bg-panel px-2 font-mono text-[12px] outline-none">
          <option value="">every service ({following.length})</option>
          {following.map((s) => (
            <option key={s.id} value={s.name}>
              {s.name}
            </option>
          ))}
        </select>
        <select value={level} onChange={(e) => setLevel(e.target.value as LogLevel | "")} aria-label="Level" className="h-8 rounded-lg border border-line bg-panel px-2 text-[12px] outline-none">
          <option value="">every level</option>
          <option value="warn">warnings and worse</option>
          <option value="error">errors and worse</option>
        </select>
        <input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && void searchAll()}
          placeholder="Filter, or level:error user_id:42"
          aria-label="Filter lines"
          title={`Filters the live lines; Enter searches the last ${SEARCH_DAYS} days`}
          spellCheck={false}
          className={`${input} w-56 font-mono text-[12px]`}
        />
        <button type="button" className={btn} disabled={searching || !filter.trim()} onClick={() => void searchAll()}>
          {searching ? "Searching…" : `Search ${SEARCH_DAYS} days`}
        </button>
        <button
          type="button"
          className={btn}
          aria-pressed={paused}
          onClick={() => {
            if (paused && held.current.length) {
              const more = held.current;
              setLines((all) => placed(all, more));
            }
            held.current = [];
            setHeldCount(0);
            setPaused((p) => !p);
          }}
        >
          {paused ? (heldCount ? `Resume (${heldCount} new)` : "Resume") : "Pause"}
        </button>
        <span className="ml-auto flex items-center gap-1.5 text-[11.5px] text-subtle">
          <i aria-hidden className={`size-1.5 rounded-full ${connected ? "bg-ok" : "pulse-dot bg-accent"}`} />
          {connected ? "Live" : reached ? "Reconnecting…" : "Connecting…"}; each service&apos;s own Logs tab reads back through the stored days.
        </span>
      </div>
      {found && (
        <div role="status" className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-muted">
          <span>
            {found.lines.length.toLocaleString()} {found.lines.length === 1 ? "line" : "lines"} from the last {SEARCH_DAYS} days matching <span className="font-mono text-fg">{found.q}</span>
            {found.truncated ? ", the newest of more" : ""}
          </span>
          {found.failed.length > 0 && <span className="text-danger">not read: {found.failed.join(", ")}</span>}
          <button type="button" className="text-accent hover:underline" onClick={() => setFound(null)}>
            Back to live
          </button>
        </div>
      )}
      <div
        ref={box}
        onScroll={(e) => {
          const el = e.currentTarget;
          setStuck(el.scrollHeight - el.scrollTop - el.clientHeight < 24);
        }}
        className={`${panel} min-h-0 flex-1 overflow-auto py-2 font-mono text-[12px] leading-[1.6]`}
        role="log"
        aria-label={`${project.name}'s logs`}
      >
        {shown.length === 0 ? (
          <p className="px-3 text-subtle">{found ? `Nothing in the last ${SEARCH_DAYS} days matches.` : lines.length ? "No line matches." : connected ? "Waiting for lines…" : "Connecting to its services' logs…"}</p>
        ) : (
          shown.map((l) => (
            <div key={l.key} className="flex gap-3 px-3 hover:bg-fg/[0.03]">
              <span className="shrink-0 text-subtle tabular-nums select-none max-sm:hidden">{clock(l.t, dayOf(l.t) !== today)}</span>
              <span className="w-24 shrink-0 truncate text-muted select-none max-sm:w-14" title={`${l.service} · ${clock(l.t)}`}>
                {l.service}
              </span>
              {l.level && (l.level === "warn" || l.level === "error" || l.level === "fatal") && (
                <span className={`w-9 shrink-0 select-none uppercase ${l.level === "warn" ? "text-muted" : "text-danger"}`}>{l.level === "error" ? "err" : l.level}</span>
              )}
              <span className={`min-w-0 flex-1 [overflow-wrap:anywhere] whitespace-pre-wrap ${lineTone(l)}`}>{l.text}</span>
            </div>
          ))
        )}
      </div>
    </div>
  );
}

/**
 * A project tab about services, before there are any: what will show here, and the first step. Laid
 * out as the project's other tabs are (Members, Previews): its name as the heading in a centred column.
 */
export function NoServices({ project, title, children }: { project: WorkspaceProject; title: string; children: ReactNode }) {
  return (
    <div className="mx-auto flex w-full max-w-4xl flex-col gap-4 p-4">
      <h1 className="text-[18px] font-semibold tracking-[-0.04em]">{title}</h1>
      <div className={`${panel} arrive flex max-w-xl flex-col items-start gap-2 p-5`}>
        <p className="text-[13.5px] font-medium text-fg">No services yet</p>
        <p className="text-[13px] text-muted">{children}</p>
        <Link href={`/dashboard/projects/${encodeURIComponent(project.id)}?add=service`} className={`${btn} mt-1`}>
          Add a service
        </Link>
      </div>
    </div>
  );
}
