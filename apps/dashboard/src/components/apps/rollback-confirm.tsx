import { Database, RotateCcw } from "lucide-react";
import { useEffect, useState } from "react";
import { appsApi, type DataRollback, type DataRollbackPlan, type Deployment } from "@/lib/apps-api";
import { btn, Connecting, primary } from "../ui";
import { clock, deployLabel, message, since, type Runner } from "./shared";

/** A database of a rollback with its data, as the confirm names it. */
function dbName(d: { kind: string; ref: string; branch?: string }) {
  return `${d.kind === "postgres" ? "Postgres" : "Redis"} ${d.ref}`;
}

/**
 * The rollback confirm under a deployment's row: what rolls back, and "Also rewind the data" with
 * each linked roll Postgres and Redis and the time it goes back to (the server's dry run, so it
 * says what this caller may rewind). With it, the rollback's steps follow here until it's done.
 */
export function RollbackConfirm({ service, env, d, keepVars, runner, onClose }: { service: string; env: string; d: Deployment; keepVars: boolean; runner: Runner; onClose: () => void }) {
  const [plan, setPlan] = useState<DataRollbackPlan | null>(null);
  const [noData, setNoData] = useState<string | null>(null);
  const [rewind, setRewind] = useState(false);
  const [going, setGoing] = useState<DataRollback | null>(null);
  useEffect(() => {
    let live = true;
    appsApi.rollbackPlan(service, env, d.id).then(
      (p) => live && setPlan(p),
      (e: unknown) => live && setNoData(message(e)),
    );
    return () => {
      live = false;
    };
  }, [service, env, d.id]);
  // A rollback with its data goes on in the background: followed until it's done or failed.
  const following = going && going.state !== "done" && going.state !== "failed" ? going.id : null;
  useEffect(() => {
    if (!following) return;
    const t = setInterval(() => {
      appsApi.dataRollback(service, env).then(
        (r) => r.id === following && setGoing(r),
        () => {},
      );
    }, 1000);
    return () => clearInterval(t);
  }, [service, env, following]);
  const rows = plan?.databases ?? [];
  const now = Date.now();
  const go = async () => {
    if (!rewind) {
      await runner.run(`rollback:${d.id}`, () => appsApi.rollback(service, env, d.id, keepVars));
      return onClose();
    }
    const r = await runner.run(`rollback:${d.id}`, () => appsApi.rollbackWithData(service, env, d.id, keepVars));
    if (r) setGoing(r);
  };
  return (
    <div className="rise border-t border-line bg-fg/[0.02] px-4 py-3" role="group" aria-label={`Roll back to ${d.id}`} onClick={(e) => e.stopPropagation()}>
      <p className="text-[13px]">
        Roll {env} back to <span title={d.id}>{deployLabel(d)}</span>: its image runs again{keepVars ? " with today's variables" : " with its variables as they were"}.
      </p>
      {!plan && !noData && (
        <div className="mt-2">
          <Connecting shape="lines" rows={2} label="Reading where its databases were…" />
        </div>
      )}
      {noData && <p className="mt-2 text-[12px] text-muted">Its data can't go back with it: {noData}</p>}
      {plan && rows.length > 0 && (
        <div className="mt-3">
          <label className={`flex items-center gap-2 text-[13px] ${plan.ready ? "" : "text-muted"}`}>
            <input type="checkbox" checked={rewind} disabled={!plan.ready || !!going} onChange={(e) => setRewind(e.target.checked)} />
            Also rewind the data
          </label>
          <ul className="mt-2 space-y-1.5 pl-6">
            {rows.map((x) => (
              <li key={`${x.kind}:${x.ref}`} className="flex flex-wrap items-baseline gap-x-2 text-[12.5px]">
                <Database className="size-3.5 shrink-0 translate-y-0.5 text-muted" strokeWidth={1.5} />
                <span>{dbName(x)}</span>
                {x.branch && x.kind === "redis" && <span className="font-mono text-[11px] text-subtle">{x.branch}</span>}
                <span className="text-muted">
                  back to <span title={x.lsn ? `LSN ${x.lsn}` : undefined}>{clock(x.at * 1000, true)}</span> ({since(x.at * 1000, now)})
                </span>
                {x.unrewindable && <span className="text-danger">can't: {x.unrewindable}</span>}
                {!x.unrewindable && !x.allowed && <span className="text-danger">you may not rewind it</span>}
                {going && <DbState state={going.databases.find((g) => g.kind === x.kind && g.ref === x.ref)?.state} />}
              </li>
            ))}
          </ul>
          <p className="mt-2 pl-6 text-[12px] text-subtle">
            {plan.ready
              ? `Back to before ${plan.points_of}. ${env} is in maintenance meanwhile; what each holds now is kept aside (Postgres as a branch, Redis as an archive to branch from).`
              : "Every database must be rewindable, by you, to rewind any."}
          </p>
        </div>
      )}
      {going ? (
        <p className={`mt-3 text-[12.5px] ${going.state === "failed" ? "text-danger" : going.state === "done" ? "" : "shimmer text-muted"}`} role="status">
          {going.state === "done" ? `Rolled back with its data: ${going.deployment} is live.` : going.state === "failed" ? `It failed: ${going.error}` : STATE[going.state]}
        </p>
      ) : null}
      <div className="mt-3 flex gap-2">
        {!going && (
          <button type="button" className={primary} disabled={runner.busy !== null} onClick={() => void go()}>
            <RotateCcw className="size-3.5" /> {rewind ? "Roll back with the data" : "Roll back"}
          </button>
        )}
        <button type="button" className={btn} onClick={onClose}>
          {going && !following ? "Close" : going ? "Hide" : "Cancel"}
        </button>
      </div>
    </div>
  );
}

const STATE = { maintenance: "Putting it in maintenance…", rewinding: "Rewinding its databases…", deploying: "Rolling the image back…" } as const;

function DbState({ state }: { state?: "pending" | "rewound" | "failed" }) {
  if (!state || state === "pending") return null;
  return <span className={state === "failed" ? "text-danger" : "text-ok"}>{state}</span>;
}
