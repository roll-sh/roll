import { useEffect, useState } from "react";
import { appsApi, isOperatorOnly, refused, type Source, type Transfer, type TransferAccepted } from "@/lib/apps-api";
import { loadWorkspace } from "@/lib/workspace-store";
import { btn, input, LoadError, Panel } from "../ui";
import { message, until, type Runner } from "./shared";

/** Where a service's code comes from, in a few words. */
function sourceText(s: Source): string {
  if (s.kind === "image") return `the image ${s.image}`;
  if (s.kind === "git") return `the Git repository ${s.url}`;
  if (s.kind === "repo") return "a roll code repo of its owner's (it stays behind: deploy it with roll up)";
  return "uploads (roll up)";
}

/** Offering a service to another owner's project (Heroku's `apps:transfer`): the id of their
 *  project, then the offer waits a week for its admin; a pending one can be cancelled. */
export function TransferOffer({ service, runner }: { service: string; runner: Runner }) {
  const [to, setTo] = useState("");
  const [pending, setPending] = useState<Transfer | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    appsApi.serviceTransfers(service).then(
      (ts) => {
        setPending(ts.find((t) => t.state === "pending") ?? null);
        setError(null);
      },
      (e: unknown) => setError(message(e)),
    );
  useEffect(() => {
    void load();
  }, [service]);
  // Unknown whether an offer is out: never the form that would make a second one.
  if (error && !pending) return <LoadError what="its transfers" error={error} onRetry={() => void load()} className="border-b border-line p-5" />;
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
      <p className="text-[13px] text-muted">
        Transfer it to another owner: their project's admin accepts it. Links, roll:// references, logins and every token of its own stay behind, and it arrives stopped.
      </p>
      <span className="flex gap-2">
        <input value={to} onChange={(e) => setTo(e.target.value.trim())} placeholder="prj_…" aria-label="Their project's id" className={`${input} w-48 font-mono text-[12px]`} />
        <button type="button" className={btn} disabled={!to || runner.busy !== null} onClick={() => void runner.run("transfer", () => appsApi.offerTransfer(service, to).then(load))}>
          Offer
        </button>
      </span>
    </div>
  );
}

/** Services offered to a project by other owners, accepted or declined here: each says who
 *  offers it, what code it is and what it would get from this project. Shown only while there
 *  are some, or right after one was accepted (what it dropped, and that it's stopped). */
export function TransfersPanel({ project, projectName, runner }: { project: string; projectName: string; runner: Runner }) {
  const [incoming, setIncoming] = useState<Transfer[]>([]);
  const [done, setDone] = useState<TransferAccepted | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    appsApi.projectTransfers(project).then(
      (ts) => {
        setIncoming(ts.filter((t) => t.state === "pending" && t.to_project === project));
        setError(null);
      },
      // Somebody who can't be offered one is told nothing about it.
      (e: unknown) => setError(isOperatorOnly(e) ? null : message(e)),
    );
  useEffect(() => {
    void load();
  }, [project]);
  if (error && !incoming.length && !done)
    return (
      <Panel title="Transfers to it">
        <LoadError what="transfers offered to it" error={error} onRetry={() => void load()} />
      </Panel>
    );
  if (!incoming.length && !done) return null;
  const accept = (t: Transfer) =>
    runner.run(`accept:${t.id}`, async () => {
      setDone(
        await appsApi.acceptTransfer(t.id).catch((e: unknown) => {
          // Cancelled, expired or accepted elsewhere since it was listed: its card goes.
          if (refused(e, "stale")) void load();
          throw e;
        }),
      );
      // Its card is on this canvas now.
      await Promise.all([load(), loadWorkspace()]);
    });
  return (
    <Panel title="Transfers to it">
      <ul className="divide-y divide-line px-5 py-2">
        {incoming.map((t) => (
          <li key={t.id} className="flex flex-wrap items-center justify-between gap-3 py-3">
            <div className="min-w-0">
              <div title={t.service_name} className="truncate font-mono text-[13px] text-fg">{t.service_name}</div>
              <div className="text-[12px] text-subtle">
                offered by <span className="font-mono">{t.by ?? "its owner"}</span> from <span className="font-mono">{t.from_project}</span>, expires {until(t.expires_at)}
              </div>
              {t.offered && (
                <p className="mt-1 max-w-prose text-[12px] text-muted">
                  It runs {sourceText(t.offered.source)}: code you didn't write. Accepting moves it here stopped. Once you resume{" "}
                  {t.offered.environments.length ? <span className="font-mono">{t.offered.environments.join(", ")}</span> : "an environment"}, that code gets {projectName}'s secrets for
                  the environment, runs on its network and is billed to it.
                </p>
              )}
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
          <p className="text-fg">
            {done.id} is {projectName}'s now, stopped{done.paused.length > 0 && <> ({done.paused.join(", ")} paused)</>}. It deploys from {sourceText(done.source)}
            {done.source.kind === "git" && ", following no branch (nothing pushed there deploys until an environment is given one)"}. Resume an environment once you trust what it runs: it
            starts with {projectName}'s secrets.
          </p>
          {done.dropped.map((d) => (
            <p key={d}>Dropped {d}.</p>
          ))}
          {done.left_out.map((d) => (
            <p key={d}>Left out {d}.</p>
          ))}
          {done.domains.length > 0 && <p>Prove again with their new TXT records: {done.domains.join(", ")}.</p>}
        </div>
      )}
    </Panel>
  );
}
