import { ArrowRight } from "lucide-react";
import { useState } from "react";
import { jobsSaid } from "@/lib/ci-ran";
import { codeApi, type RepoActions } from "@/lib/code-api";
import { useMarkActions } from "../mark-state";

const file = (workflow: string) => workflow.split("/").pop();
const price = (nanos: number) => `$${(nanos / 1e9).toFixed(4)}/min`;

/** A repository's jobs: the machine each has and the one it gets, then those here already, then what stays and why. */
export function Jobs({ repo, inset = "" }: { repo: RepoActions; inset?: string }) {
  const { moves, stays, here } = repo;
  const row = `min-h-10 py-2 text-[13px] ${inset}`;
  return (
    <ul aria-label={`Jobs of ${repo.repo}`} className="divide-y divide-line">
      {moves.map((m) => (
        <li key={`${m.workflow} ${m.job}`} title={`${m.workflow}, line ${m.line}`} className={`${row} flex items-center gap-x-4 gap-y-1 max-sm:flex-wrap`}>
          <span className="min-w-24 flex-1 truncate max-sm:basis-full">
            <span className="font-medium">{m.job}</span> <span className="ml-1 text-[12px] text-subtle">{file(m.workflow)}</span>
          </span>
          <span className="flex min-w-0 items-center gap-2 font-mono text-[12px]">
            <span className="truncate text-subtle">{m.from}</span>
            <ArrowRight className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} aria-label="becomes" />
            <span className="shrink-0">{m.to}</span>
          </span>
          <span className="w-[8.75rem] shrink-0 text-right text-[12px] text-muted tabular-nums max-sm:hidden">
            {m.vcpus} vCPU · {price(m.nanos_per_minute)}
          </span>
        </li>
      ))}
      {here > 0 && <li className={`${row} text-muted`}>{jobsSaid(here)} on roll. Results are on GitHub, as before.</li>}
      {stays.map((s) => (
        <li key={`${s.workflow} ${s.job}`} className={`${row} text-muted`}>
          <span className="font-medium text-soft">{s.job ?? file(s.workflow)}</span> stays at GitHub: {s.why}
        </li>
      ))}
    </ul>
  );
}

/** The one button: roll opens the pull request that moves its jobs. */
export function useMove(owner: string | undefined, repo: string, moved: (r: RepoActions) => void) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { play } = useMarkActions();
  const move = async () => {
    if (!owner) return;
    setBusy(true);
    setError(null);
    try {
      moved(await codeApi.moveToRoll(owner, repo));
      play([["deploying", 900], ["success", 1400]]);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  };
  return { move: () => void move(), busy, error };
}
/** Whether there's anything for that button to do. */
export const canMove = (r: RepoActions) => !r.pull && !r.needs && r.here + r.moves.length > 0 && (r.moves.length > 0 || !r.on);
export const moveSaid = (r: RepoActions) => (r.moves.length > 0 ? "Move to roll" : "Turn on");
