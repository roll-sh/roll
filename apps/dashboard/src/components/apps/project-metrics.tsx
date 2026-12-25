import { openHref } from "@/components/resource/address";
import { useEffect, useMemo, useState } from "react";
import { appsApi, formatMs, isOperatorOnly, PRODUCTION, type Metrics, type Service } from "@/lib/apps-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Connecting, input, LoadError, panel } from "../ui";
import { message } from "./shared";
import { usePageVisible } from "./live";
import { Link } from "@/components/link";
import { ProjectBoard } from "./project-board";
import { NoServices } from "./project-logs";

const RANGES = [
  { label: "Last hour", minutes: 60 },
  { label: "Last day", minutes: 1440 },
  { label: "Last 7 days", minutes: 7 * 1440 },
];

/** Read again this often while the page is shown, as a service's Metrics tab does. */
const REFRESH_MS = 30_000;

/** One service's row: what its own Metrics tab reads, summed over the range. */
export interface Row {
  id: string;
  name: string;
  requests: number;
  /** Share of requests answered 5xx, 0–100. */
  errorPct: number;
  /** Its worst minute's p95 (ms), when it answered any. */
  p95: number | null;
  /** Error groups seen in the range that aren't resolved or muted. */
  openErrors: number;
  series: number[];
  /** Why it couldn't be read (its own metrics answered an error). */
  failed?: string;
}

/** A service's row from its metrics and its errors. */
export function rowOf(s: Pick<Service, "id" | "name">, m: Metrics, groups: { state?: string }[]): Row {
  const requests = m.requests.reduce((a, b) => a + b, 0);
  const errors = m.errors.reduce((a, b) => a + b, 0);
  const p95s = m.p95_ms.filter((v, i) => v > 0 && m.requests[i] > 0);
  return {
    id: s.id,
    name: s.name,
    requests,
    errorPct: requests ? (errors * 100) / requests : 0,
    p95: p95s.length ? Math.max(...p95s) : null,
    openErrors: groups.filter((g) => (g.state ?? "open") === "open").length,
    series: m.requests,
  };
}

/** The worst first: errors, then open error groups, then the slowest p95. */
export function worstFirst(rows: Row[]): Row[] {
  return [...rows].sort((a, b) => b.errorPct - a.errorPct || b.openErrors - a.openErrors || (b.p95 ?? 0) - (a.p95 ?? 0) || a.name.localeCompare(b.name));
}

/**
 * A project's services side by side in one environment (Railway's Observability, Vercel's): each
 * one's requests, 5xx share, worst p95 and open error groups, the worst first. Each row reads its
 * service's own Metrics and Errors routes, so nothing new reads them and each read is allowed as
 * its tab's is.
 */
export function ProjectMetrics({ project }: { project: WorkspaceProject }) {
  const [services, setServices] = useState<Service[] | null>(null);
  const [envName, setEnvName] = useState(PRODUCTION);
  const [range, setRange] = useState(RANGES[0]);
  const [rows, setRows] = useState<Row[] | null>(null);
  // Bumped every REFRESH_MS while the tab is shown: the rows read again, keeping the last on screen.
  const [tick, setTick] = useState(0);
  const visible = usePageVisible();
  useEffect(() => {
    if (!visible) return;
    const t = setInterval(() => setTick((n) => n + 1), REFRESH_MS);
    return () => clearInterval(t);
  }, [visible]);
  const [shownKey, setShownKey] = useState("");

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
  const shown = useMemo(() => (services ?? []).filter((s) => s.run.type === "web" && s.environments.some((e) => e.name === envName)), [services, envName]);

  useEffect(() => {
    let live = true;
    // A new environment or range starts blank; a refresh keeps what's there until it's read.
    const key = `${envName}:${range.minutes}:${shown.map((s) => s.id).join(",")}`;
    if (key !== shownKey) setRows(null);
    setShownKey(key);
    void Promise.all(
      shown.map(async (s) => {
        try {
          // Its open errors failing to read is said on its row, never a 0.
          const [m, e] = await Promise.all([
            appsApi.metrics(s.id, envName, range.minutes),
            appsApi.errors(s.id, envName, range.minutes).then(
              (x) => ({ groups: x.groups, failed: undefined }),
              (x: unknown) => ({ groups: [], failed: `Couldn't load its open errors: ${message(x)}` }),
            ),
          ]);
          return { ...rowOf(s, m, e.groups), failed: e.failed };
        } catch (e) {
          return { id: s.id, name: s.name, requests: 0, errorPct: 0, p95: null, openErrors: 0, series: [], failed: e instanceof Error ? e.message : String(e) } satisfies Row;
        }
      }),
    ).then((r) => live && setRows(worstFirst(r)));
    return () => {
      live = false;
    };
  }, [shown, envName, range, tick]); // eslint-disable-line react-hooks/exhaustive-deps

  if (services === null && servicesError) return <LoadError what="its services" error={servicesError} onRetry={() => void loadServices()} className="mx-auto max-w-5xl px-6 py-6" />;
  if (services?.length === 0) return <NoServices project={project} title="Metrics">When this project runs a web service, its requests, errors and latency show here, the worst first.</NoServices>;

  return (
    <div className="mx-auto max-w-5xl space-y-4 px-6 py-6">
      <div className="flex flex-wrap items-center gap-2">
        <select value={envName} onChange={(e) => setEnvName(e.target.value)} aria-label="Environment" className={`${input} !w-auto text-[12px]`}>
          {(envs.length ? envs : [PRODUCTION]).map((e) => (
            <option key={e}>{e}</option>
          ))}
        </select>
        <select value={range.minutes} onChange={(e) => setRange(RANGES.find((r) => r.minutes === Number(e.target.value)) ?? RANGES[0])} aria-label="Range" className={`${input} !w-auto text-[12px]`}>
          {RANGES.map((r) => (
            <option key={r.minutes} value={r.minutes}>
              {r.label}
            </option>
          ))}
        </select>
        <span className="text-[12px] text-subtle">its web services, the worst first</span>
      </div>
      {services !== null && <ProjectBoard project={project.id} services={services} minutes={range.minutes} />}
      <section className={`${panel} overflow-hidden`} aria-label="Services">
        {rows === null ? (
          <div className="px-4 py-3"><Connecting shape="lines" rows={3} label={services === null ? "Reading its services…" : "Reading their metrics…"} /></div>
        ) : rows.length === 0 ? (
          <p className="px-4 py-3 text-[13px] text-muted">No web service runs in {envName}.</p>
        ) : (
          <div className="scroll-fade-x overflow-x-auto">
          <table className="w-full text-[12.5px]">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-subtle">
                <th className="px-4 py-2 font-normal max-sm:hidden">Service</th>
                <th className="px-3 py-2 text-right font-normal max-sm:pl-4 max-sm:text-left">Requests</th>
                <th className="px-3 py-2 text-right font-normal">5xx</th>
                <th className="px-3 py-2 text-right font-normal">Worst p95</th>
                <th className="px-3 py-2 text-right font-normal">Open errors</th>
                <th className="px-4 py-2 font-normal">Requests over time</th>
              </tr>
            </thead>
            {rows.map((r) => {
              const name = (
                <>
                  <Link href={openHref(`service:${r.id}`, { place: "numbers", env: envName })} className="font-medium break-words hover:text-accent">
                    {r.name}
                  </Link>
                  {r.failed && <span className="ml-2 text-[11.5px] text-danger">{r.failed}</span>}
                </>
              );
              return (
                <tbody key={r.id} className="border-b border-line last:border-0">
                  {/* On a phone the name has a line of its own above its numbers. */}
                  <tr className="sm:hidden">
                    <td colSpan={5} className="px-4 pt-2.5">{name}</td>
                  </tr>
                  <tr>
                    <td className="px-4 py-2 max-sm:hidden">{name}</td>
                    <td className="px-3 py-2 text-right font-mono max-sm:pl-4 max-sm:text-left">{r.requests.toLocaleString()}</td>
                    <td className={`px-3 py-2 text-right font-mono ${r.errorPct >= 1 ? "text-danger" : "text-muted"}`}>{r.requests ? `${r.errorPct.toFixed(r.errorPct < 10 ? 1 : 0)}%` : "–"}</td>
                    <td className="px-3 py-2 text-right font-mono text-muted">{r.p95 === null ? "–" : formatMs(r.p95)}</td>
                    <td className={`px-3 py-2 text-right font-mono ${r.openErrors ? "text-fg" : "text-subtle"}`}>{r.openErrors || "–"}</td>
                    <td className="px-4 py-2">
                      <Spark values={r.series} />
                    </td>
                  </tr>
                </tbody>
              );
            })}
          </table>
          </div>
        )}
      </section>
    </div>
  );
}

/** A small line of a series (no axes: its row says the numbers). */
function Spark({ values }: { values: number[] }) {
  if (values.length < 2 || !values.some((v) => v > 0)) return <span className="text-subtle">–</span>;
  const max = Math.max(1, ...values);
  const w = 120;
  const pts = values.map((v, i) => `${((i / (values.length - 1)) * w).toFixed(1)},${(18 - (v / max) * 16).toFixed(1)}`).join(" ");
  return (
    <svg width={w} height={20} viewBox={`0 0 ${w} 20`} aria-hidden className="text-accent">
      <polyline points={pts} fill="none" stroke="currentColor" strokeWidth={1.25} />
    </svg>
  );
}
