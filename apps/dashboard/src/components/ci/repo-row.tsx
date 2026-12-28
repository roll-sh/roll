import { ArrowRight, ArrowUpRight, Check, ChevronRight } from "lucide-react";
import { useState } from "react";
import { codeApi, type RepoActions } from "@/lib/code-api";
import { Collapse } from "../agents/animated-height";
import { GitHubMark } from "../code/shared";
import { useMarkActions } from "../mark-state";
import { btn, primary } from "../ui";

const jobs = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "job" : "jobs"}`;
const price = (nanos: number) => `$${(nanos / 1e9).toFixed(4)}`;

/** A GitHub repository: how many of its jobs move, the one button that moves them, and, opened, each job. */
export function RepoRow({ repo, owner, onChange, opened }: { repo: RepoActions; owner: string; onChange: (r: RepoActions) => void; opened: boolean }) {
  const [open, setOpen] = useState(opened);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { play } = useMarkActions();
  const { moves, stays, here, pull } = repo;
  const [account, name] = repo.repo.split("/") as [string, string];

  const move = async () => {
    setBusy(true);
    setError(null);
    try {
      onChange(await codeApi.moveToRoll(owner, repo.repo));
      play([["deploying", 900], ["success", 1400]]);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  };

  const says = pull
    ? "Merge it when its checks pass"
    : repo.needs === "public"
      ? "Public: free on GitHub's own machines"
      : [moves.length > 0 && `${jobs(moves.length)} can move`, here > 0 && `${jobs(here)} on roll`, stays.length > 0 && `${stays.length.toLocaleString("en-US")} ${stays.length === 1 ? "stays" : "stay"} at GitHub`].filter(Boolean).join(" · ");

  return (
    <li>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3 px-4 py-3.5 sm:px-5">
        <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} aria-label={`Jobs of ${repo.repo}`} className="group flex min-w-0 flex-1 basis-52 items-center gap-3 text-left">
          <ChevronRight className={`size-4 shrink-0 text-subtle transition-transform duration-150 group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          <GitHubMark className="size-5 shrink-0" />
          <span className="min-w-0">
            <span className="block truncate text-[15px] leading-6 font-medium tracking-[-0.01em]">
              <span className="font-normal text-subtle">{account}/</span>
              {name}
            </span>
            <span className="block text-[12.5px] text-muted">{says}</span>
          </span>
        </button>
        {pull ? (
          <a href={pull.url} target="_blank" rel="noopener noreferrer" className={primary}>
            Merge #{pull.number} on GitHub <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
          </a>
        ) : repo.needs ? null : moves.length > 0 || !repo.on ? (
          here + moves.length > 0 && (
            <button type="button" className={opened ? primary : `${btn} text-[13px]`} disabled={busy} onClick={() => void move()}>
              {busy ? <span className="shimmer">Opening the pull request…</span> : moves.length > 0 ? "Move to roll" : "Turn on"}
            </button>
          )
        ) : (
          here > 0 && (
            <span className="flex items-center gap-1.5 text-[13px] text-ok">
              <Check className="size-4" strokeWidth={2} /> On roll
            </span>
          )
        )}
      </div>
      {error && (
        <p role="alert" className="px-5 pb-3.5 text-[13px] text-danger">
          {error}
        </p>
      )}
      <Collapse open={open}>
        <ul aria-label={`Jobs of ${repo.repo}`} className="border-t border-line bg-canvas/60 px-4 py-2 sm:px-5">
          {moves.map((m) => (
            <li key={`${m.workflow} ${m.job}`} className="grid min-h-10 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 py-1.5 text-[13px] sm:grid-cols-[minmax(0,1fr)_minmax(0,1.3fr)_7rem_6rem]">
              <span className="truncate" title={`${m.workflow}, line ${m.line}`}>
                <span className="font-medium">{m.job}</span> <span className="ml-1 text-[12px] text-subtle">{m.workflow.split("/").pop()}</span>
              </span>
              <span className="flex min-w-0 items-center gap-2 font-mono text-[12px] max-sm:order-last max-sm:col-span-2">
                <span className="truncate text-subtle">{m.from}</span>
                <ArrowRight className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} aria-label="becomes" />
                <span className="shrink-0 text-fg">{m.to}</span>
              </span>
              <span className="text-right text-muted max-sm:hidden">
                {m.vcpus} vCPU, {m.memory_gb} GB
              </span>
              <span className="text-right text-muted tabular-nums">{price(m.nanos_per_minute)}/min</span>
            </li>
          ))}
          {here > 0 && <li className="py-2 text-[13px] text-muted">{jobs(here)} {here === 1 ? "starts" : "start"} on a fresh machine at roll. Results are on each pull request, as before.</li>}
          {stays.map((s) => (
            <li key={`${s.workflow} ${s.job}`} className="py-2 text-[13px] text-muted">
              <span className="font-medium text-soft">{s.job ?? s.workflow.split("/").pop()}</span> stays: {s.why}
            </li>
          ))}
        </ul>
      </Collapse>
    </li>
  );
}
