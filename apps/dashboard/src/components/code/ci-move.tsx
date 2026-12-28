import { ArrowRight, ExternalLink, GitPullRequest } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { listHead } from "@/components/repo/list-look";
import { codeApi, type RepoActions } from "@/lib/code-api";
import { canChange, useViewer } from "@/lib/viewer";
import { Problem } from "./connect-host";
import { More } from "./ci-receipt";
import { btn, primary } from "../ui";

/**
 * A repository's GitHub Actions jobs moved to roll (docs/code/ci-actions.md, "Turning it on"): each job
 * with the machine it has and would have, and one button that opens the pull request. What keeps it
 * from working is said in the button's place, with the next step.
 */

const jobs = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "job" : "jobs"}`;
const price = (nanos: number) => `$${(nanos / 1e9).toFixed(4)}`;

/** What the page says of it: undefined while it's asked, null where there's nothing to offer. */
export function useRepoActions(repo: string, wanted: boolean) {
  const viewer = useViewer();
  const may = wanted && canChange(viewer, { owner: repo.split("/")[0]! });
  const [state, setState] = useState<RepoActions | null | undefined>(undefined);
  useEffect(() => {
    if (!may) return;
    let alive = true;
    const read = () =>
      codeApi.repoActions(repo).then(
        (s) => alive && setState(s),
        () => alive && setState((had) => had ?? null),
      );
    void read();
    // Back from GitHub, where something was approved or merged.
    window.addEventListener("focus", read);
    return () => {
      alive = false;
      window.removeEventListener("focus", read);
    };
  }, [repo, may]);
  return [may ? state : null, setState] as const;
}

/** Whether there's something to show: jobs to move, or jobs that are here. Not where GitHub's own machines are free, or roll has none. */
export function offersMove(s: RepoActions | null | undefined): s is RepoActions {
  return !!s && (s.moves.length > 0 || s.here > 0) && s.needs !== "machines" && s.needs !== "github" && s.needs !== "public" && s.needs !== "organisation";
}

export function MoveActions({ repo, state, onChange }: { repo: string; state: RepoActions; onChange: (s: RepoActions) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const open = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      onChange(await codeApi.moveActions(repo));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  }, [repo, onChange]);

  const { moves, stays, here, change } = state;
  const later = moves.filter((m) => !m.tried).length;
  const pull = change?.github_url;
  if (moves.length === 0)
    return (
      <div>
        <h2 className="text-[15px] font-medium">Your GitHub Actions run on roll</h2>
        <p className="mt-2 max-w-2xl text-[13px] text-muted">{jobs(here)} in this repository start on a fresh machine here. Their results are on each pull request, as before.</p>
        <Stays list={stays} />
      </div>
    );
  return (
    <div>
      <h2 className="text-[15px] font-medium">{pull ? "Your pull request is open" : "Run your GitHub Actions on roll"}</h2>
      <p className="mt-2 max-w-2xl text-[13px] text-muted">
        {pull
          ? "Its jobs run on roll now. Merge it when they pass, and every job below runs here from then on."
          : "roll changes one line of each job and opens that as a pull request. Everything else in your workflows stays as it is."}
      </p>
      <div className="mt-4 max-w-3xl">
        <div className={listHead}>
          {jobs(moves.length)} {moves.length === 1 ? "moves" : "move"}
          {here > 0 && <span className="font-normal text-subtle">{here.toLocaleString("en-US")} here already</span>}
        </div>
        <ul className="py-1" aria-label="Jobs that move">
          {moves.map((m) => (
            <li key={`${m.workflow} ${m.job}`} className="flex min-h-11 flex-wrap items-center gap-x-3 px-3 py-1.5 text-[12.5px] text-muted">
              <span className="min-w-0 flex-1 truncate" title={`${m.workflow}, line ${m.line}`}>
                <span className="text-[13.5px] font-medium text-fg">{m.job}</span> <span className="text-subtle">{m.workflow.split("/").pop()}</span>
              </span>
              <span className="flex min-w-0 items-center gap-1.5 font-mono text-[12px]">
                <span className="truncate text-subtle">{m.from}</span>
                <ArrowRight className="size-3 shrink-0 text-subtle" strokeWidth={1.5} aria-label="becomes" />
                <span className="text-fg">{m.to}</span>
              </span>
              <span className="w-28 text-right max-sm:hidden">
                {m.vcpus} vCPU, {m.memory_gb} GB
              </span>
              <span className="w-24 text-right tabular-nums">{price(m.nanos_per_minute)}/min</span>
            </li>
          ))}
        </ul>
        <Stays list={stays} />
      </div>
      <div className="mt-5 flex max-w-3xl flex-wrap items-center gap-x-3 gap-y-2">
        {pull ? (
          <a href={pull} target="_blank" rel="noopener noreferrer" className={primary}>
            Watch it on GitHub <ExternalLink className="size-3.5" strokeWidth={1.5} />
          </a>
        ) : state.needs ? (
          <>
            {state.approve_url && (
              <a href={state.approve_url} target="_blank" rel="noopener noreferrer" className={btn}>
                Approve on GitHub <ExternalLink className="size-3.5" strokeWidth={1.5} />
              </a>
            )}
            <p className="min-w-0 flex-1 text-[12.5px] text-muted first-letter:uppercase">{state.needs_because}.</p>
          </>
        ) : (
          <>
            <button type="button" className={primary} disabled={busy} onClick={() => void open()}>
              <GitPullRequest className="size-3.5" strokeWidth={1.5} /> {busy ? "Opening…" : "Open the pull request"}
            </button>
            <p className="min-w-0 flex-1 text-[12px] text-subtle">
              {later === 0
                ? "They run here on that pull request first, so you see them work before you merge."
                : later === moves.length
                  ? "They start running here once you merge it."
                  : `${jobs(moves.length - later)} run here on that pull request first, the rest once you merge it.`}
              {!state.on && ` This also turns roll on for ${state.account}'s GitHub organisation.`}
            </p>
          </>
        )}
      </div>
      {error && (
        <div className="mt-3 max-w-3xl">
          <Problem>{error}</Problem>
        </div>
      )}
    </div>
  );
}

function Stays({ list }: { list: RepoActions["stays"] }) {
  if (list.length === 0) return null;
  return (
    <div className="px-3 pt-1">
      <More label={`${jobs(list.length)} ${list.length === 1 ? "stays" : "stay"} where ${list.length === 1 ? "it is" : "they are"}`}>
        <ul className="space-y-1 pt-1.5 pl-[18px] text-[12px] text-muted">
          {list.map((s) => (
            <li key={`${s.workflow} ${s.job}`}>
              <span className="text-fg">{s.job ?? s.workflow}</span>
              <span className="text-subtle">: {s.why}</span>
            </li>
          ))}
        </ul>
      </More>
    </div>
  );
}
