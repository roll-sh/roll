import { useMemo, useState } from "react";
import { ArrowDown, ChevronRight, Search } from "lucide-react";
import { TraceWaterfall } from "@/components/apps/metrics";
import type { RouteStat, RouteStats } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { Say } from "../states";
import type { Desk } from "./desk";
import { FAILS, failing, findRoutes, oneIn, pathOf, routeName, sameRoute, sayRoutes, share, sortRoutes, time, type RouteSort } from "./figures";
import { Answer, Where } from "./figures-parts";
import { useTraces, type Figures } from "./figures-read";
import { titleOf } from "./model";
import { ago } from "./words";

const P50 = "Half are faster than this";
const P95 = "19 in 20 are faster than this";
const HEADS = [["slow", "p95", P95], ["asked", "Requests", "In the last hour"], ["failed", "Failed", "Answered with a 5xx"]] as const;
/** The rest is a click away. */
const FEW = 12;

/** Which route: every one of them on the same line, so the slow one is seen before it's read. */
export function Routes({ desk, figures, stats }: { desk: Desk; figures: Figures; stats: RouteStats }) {
  const { asked, go, app } = desk;
  const by: RouteSort = asked.sort === "failed" || asked.sort === "asked" ? asked.sort : "slow";
  const [find, setFind] = useState("");
  const [whole, setWhole] = useState(false);
  const sorted = useMemo(() => sortRoutes(stats.routes, by), [stats, by]);
  const pct = figures.run?.alerts?.error_pct ?? FAILS;
  if (!stats.routes.length) return <Say title="Nobody asked it anything">Its routes are read from the requests of the last hour, and there were none.</Say>;
  const found = findRoutes(sorted, find);
  const shown = whole || find ? found : found.slice(0, FEW);
  // One very slow one is what somebody looks for, so nothing is squeezed to make it look better.
  const top = Math.max(1, ...stats.routes.map((r) => r.p95_ms));
  const fails = by === "failed" ? undefined : failing(stats.routes, pct);
  const versions = stats.deployments ?? [];
  const deploys = app.deploys.value ?? [];
  // Somebody who just fixed it sees the hour before that as well.
  const live = versions.find((v) => v.deployment === app.env.value?.active?.id);
  const fixed = versions.length > 1 && !!live?.requests && !live.errors;
  return (
    <>
      <Answer said={sayRoutes(stats.routes, by)}>
        {fails && (
          <button type="button" className="an-bad" onClick={() => go({ sort: "failed" }, true)}>
            {routeName(fails)} fails {oneIn(fails.errors, fails.requests)}
            {fails.errors / fails.requests < 0.4 ? " times" : ""}
          </button>
        )}
        {fails && fixed && " Not in the version that's live now."}
      </Answer>
      <div className="an-table" style={{ "--rows": shown.length } as React.CSSProperties}>
        <div className="an-heads">
          {stats.routes.length > 8 ? (
            <label className="an-find">
              <Search />
              <input aria-label="Find a route" placeholder="Find a route" value={find} onChange={(e) => setFind(e.target.value)} onKeyDown={(e) => e.key === "Escape" && find && (e.preventDefault(), e.stopPropagation(), setFind(""))} />
            </label>
          ) : (
            <span />
          )}
          <p className="an-key">
            <span title={P50}>
              <i /> p50
            </span>
            <span title={P95}>
              <i data-far="" /> p95
            </span>
          </p>
          {HEADS.map(([id, name, title]) => (
            <button key={id} type="button" title={title} aria-pressed={id === by} onClick={() => go({ sort: id === "slow" ? null : id }, true)}>
              {id === by && <ArrowDown />}
              {name}
            </button>
          ))}
        </div>
        {versions.length > 1 && !find && (
          <ul aria-label="By deployment" className="an-versions">
            {versions.map((v) => {
              const d = deploys.find((x) => x.id === v.deployment);
              return (
                <li key={v.deployment}>
                  <button type="button" className="an-row" onClick={() => go({ place: "deployments", item: v.deployment })} disabled={!d}>
                    <span className="an-name">
                      <strong>{d ? titleOf(d, deploys).title : "An older deployment"}</strong>
                      {d && <small>{d.id === app.env.value?.active?.id ? "Live" : ago(d.created_at)}</small>}
                    </span>
                    <Span p50={v.p50_ms} p95={v.p95_ms} top={top} />
                    <Cells of={v} pct={pct} />
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        <ul aria-label="Routes">
          {shown.map((r) => (
            <Row key={routeName(r)} r={r} top={top} pct={pct} desk={desk} at={figures.at} open={asked.item === routeName(r)} />
          ))}
        </ul>
        {!shown.length && <p className="ap-none">No route is called that.</p>}
        {!find && found.length > FEW && (
          <button type="button" className="ap-more" onClick={() => setWhole(!whole)}>
            {whole ? "Only the first" : `All ${found.length} routes`}
          </button>
        )}
        {stats.cut && <p className="ap-none">It got so many requests that these are its newest 50,000.</p>}
      </div>
    </>
  );
}

/** How long half of them take, and nearly all of them. */
function Span({ p50, p95, top }: { p50: number; p95: number; top: number }) {
  return (
    <span className="an-span" aria-hidden>
      <i style={{ width: `max(2px, ${(p95 / top) * 100}%)` }} />
      <i data-half="" style={{ width: `max(2px, ${(p50 / top) * 100}%)` }} />
    </span>
  );
}
function Cells({ of, pct }: { of: Pick<RouteStat, "p95_ms" | "requests" | "errors">; pct: number }) {
  return (
    <>
      <b>{time(of.p95_ms)}</b>
      <span>{formatCount(of.requests)}</span>
      <span data-bad={(of.errors / (of.requests || 1)) * 100 >= pct || undefined} data-none={!of.errors || undefined}>
        {of.errors ? share(of.errors, of.requests) : "0"}
      </span>
    </>
  );
}

function Row({ r, top, pct, desk, at, open }: { r: RouteStat; top: number; pct: number; desk: Desk; at: string | null; open: boolean }) {
  const name = routeName(r);
  const rest = r.method === "*";
  return (
    <li data-open={open || undefined}>
      <button type="button" className="an-row" aria-expanded={open} onClick={() => desk.go({ item: open ? null : name }, true)}>
        <ChevronRight />
        <span className="an-name" title={name}>
          {!rest && <small>{r.method}</small>}
          <code>{rest ? "Everything else" : r.route}</code>
        </span>
        <Span p50={r.p50_ms} p95={r.p95_ms} top={top} />
        <Cells of={r} pct={pct} />
      </button>
      {open && <Inside r={r} desk={desk} at={at} />}
    </li>
  );
}

function Inside({ r, desk, at }: { r: RouteStat; desk: Desk; at: string | null }) {
  const { app, go, rights } = desk;
  const traced = !!app.env.value?.traces;
  const { value } = useTraces(at, traced);
  const [open, setOpen] = useState<string>();
  const own = useMemo(() => value?.traces.filter((t) => sameRoute(t.name, r)).sort((a, b) => b.ms - a.ms).slice(0, 5), [value, r]);
  return (
    <div className="an-inside">
      <dl>
        {([["Half are faster than", time(r.p50_ms)], ["19 in 20 are faster than", time(r.p95_ms)], ["The slowest took", time(r.max_ms)], ["Refused (4xx)", formatCount(r.client_errors)], ["Failed (5xx)", formatCount(r.errors)]] as const).map(([k, v]) => (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
      {!!own?.length && (
        <>
          <h3>Where its slowest requests spent their time</h3>
          <ul>
            {own.map((t) => (
              <li key={t.trace}>
                <button type="button" aria-expanded={open === t.trace} onClick={() => setOpen(open === t.trace ? undefined : t.trace)}>
                  <ChevronRight />
                  <b data-bad={t.error || undefined}>{time(t.ms)}</b>
                  <span>
                    {t.spans} {t.spans === 1 ? "step" : "steps"}
                  </span>
                  <time>{ago(t.start_ms)}</time>
                </button>
                {open === t.trace && (
                  <div className="an-steps">
                    <TraceWaterfall service={app.id} env={app.name} trace={t.trace} />
                    <button type="button" className="an-link" onClick={() => go({ place: "logs", end: String(Math.round(t.start_ms + t.ms + 1000)) })}>
                      See what it printed then
                    </button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
      <p>
        {!traced && rights.deploy && (
          <Where desk={desk} item="environment">
            Turn on traces to see where the time goes
          </Where>
        )}
        <button type="button" className="an-link" onClick={() => go({ place: "logs", show: "requests", find: pathOf(r) || null })}>
          See the requests
        </button>
      </p>
    </div>
  );
}
