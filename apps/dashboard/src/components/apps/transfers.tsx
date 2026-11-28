import { useEffect, useState } from "react";
import { appsApi, type Transfer, type TransferAccepted } from "@/lib/apps-api";
import { loadWorkspace } from "@/lib/workspace-store";
import { btn, input, Panel } from "../ui";
import { until, type Runner } from "./shared";

/** Offering a service to another owner's project (Heroku's `apps:transfer`): the id of their
 *  project, then the offer waits a week for its admin; a pending one can be cancelled. */
export function TransferOffer({ service, runner }: { service: string; runner: Runner }) {
  const [to, setTo] = useState("");
  const [pending, setPending] = useState<Transfer | null>(null);
  const load = () =>
    appsApi
      .serviceTransfers(service)
      .then((ts) => setPending(ts.find((t) => t.state === "pending") ?? null))
      .catch(() => setPending(null));
  useEffect(() => {
    void load();
  }, [service]);
  if (pending)
    return (
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line p-5">
        <p className="text-[13px] text-muted">
          Offered to <span className="font-mono text-fg">{pending.to_project}</span>, waiting for its admin to accept it (expires {until(pending.expires_at)}).
        </p>
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void runner.run("transfer", () => appsApi.cancelTransfer(pending.id).then(load))}>
          Cancel offer
        </button>
      </div>
    );
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line p-5">
      <p className="text-[13px] text-muted">Transfer it to another owner: their project's admin accepts it; links, roll:// references and logins stay behind.</p>
      <span className="flex gap-2">
        <input value={to} onChange={(e) => setTo(e.target.value.trim())} placeholder="prj_…" aria-label="Their project's id" className={`${input} w-48 font-mono text-[12px]`} />
        <button type="button" className={btn} disabled={!to || runner.busy !== null} onClick={() => void runner.run("transfer", () => appsApi.offerTransfer(service, to).then(load))}>
          Offer
        </button>
      </span>
    </div>
  );
}

/** Services offered to a project by other owners, accepted or declined here. Shown only while
 *  there are some, or right after one was accepted (what it dropped). */
export function TransfersPanel({ project, projectName, runner }: { project: string; projectName: string; runner: Runner }) {
  const [incoming, setIncoming] = useState<Transfer[]>([]);
  const [done, setDone] = useState<TransferAccepted | null>(null);
  const load = () =>
    appsApi
      .projectTransfers(project)
      .then((ts) => setIncoming(ts.filter((t) => t.state === "pending" && t.to_project === project)))
      .catch(() => setIncoming([]));
  useEffect(() => {
    void load();
  }, [project]);
  if (!incoming.length && !done) return null;
  const accept = (t: Transfer) =>
    runner.run(`accept:${t.id}`, async () => {
      setDone(await appsApi.acceptTransfer(t.id));
      // Its card is on this canvas now.
      await Promise.all([load(), loadWorkspace()]);
    });
  return (
    <Panel title="Transfers to it">
      <ul className="divide-y divide-line px-5 py-2">
        {incoming.map((t) => (
          <li key={t.id} className="flex flex-wrap items-center justify-between gap-3 py-3">
            <div className="min-w-0">
              <div className="truncate font-mono text-[13px] text-fg">{t.service_name}</div>
              <div className="text-[12px] text-subtle">
                from <span className="font-mono">{t.from_project}</span>, expires {until(t.expires_at)}
              </div>
            </div>
            <div className="flex gap-2">
              <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void accept(t)}>
                {runner.busy === `accept:${t.id}` ? <span className="shimmer">Moving…</span> : `Accept into ${projectName}`}
              </button>
              <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void runner.run(`decline:${t.id}`, () => appsApi.cancelTransfer(t.id).then(load))}>
                Decline
              </button>
            </div>
          </li>
        ))}
      </ul>
      {done && (
        <div className="space-y-1 border-t border-line px-5 py-4 text-[13px] text-muted">
          <p className="text-fg">{done.id} is {projectName}'s now.</p>
          {done.dropped.map((d) => (
            <p key={d}>Dropped {d}.</p>
          ))}
          {done.left_out.map((d) => (
            <p key={d}>Left out {d}.</p>
          ))}
          {done.domains.length > 0 && <p>Verify again: {done.domains.join(", ")}.</p>}
        </div>
      )}
    </Panel>
  );
}
