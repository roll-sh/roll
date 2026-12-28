import { ArrowUpRight, Check, ChevronRight, Plus } from "lucide-react";
import { useState } from "react";
import { jobsSaid } from "@/lib/ci-ran";
import type { RepoActions } from "@/lib/code-api";
import { Collapse } from "../agents/animated-height";
import { GitHubMark } from "../code/shared";
import { btn, primary } from "../ui";
import { canMove, Jobs, moveSaid, useMove } from "./jobs";

/** A GitHub repository: how many of its jobs move, the one button that moves them, and, opened, each job. `add`: puts its card on the project's canvas, where it isn't on one. */
export function RepoRow({ repo, owner, onChange, opened, add }: { repo: RepoActions; owner: string; onChange: (r: RepoActions) => void; opened: boolean; add?: () => void }) {
  const [open, setOpen] = useState(opened);
  const { move, busy, error } = useMove(owner, repo.repo, onChange);
  const { moves, stays, here, pull } = repo;
  const [account, name] = repo.repo.split("/") as [string, string];
  const says = pull
    ? "Merge it when its checks pass"
    : repo.needs === "public"
      ? "Public: free on GitHub's own machines"
      : [moves.length > 0 && `${jobsSaid(moves.length)} can move`, here > 0 && `${jobsSaid(here)} on roll`, stays.length > 0 && `${stays.length.toLocaleString("en-US")} ${stays.length === 1 ? "stays" : "stay"} at GitHub`].filter(Boolean).join(" · ");
  const settled = !pull && !repo.needs && !canMove(repo) && here > 0;

  return (
    <li>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2.5 px-4 py-3">
        <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} aria-label={`Jobs of ${repo.repo}`} className="group flex min-w-0 flex-1 basis-52 cursor-pointer items-center gap-2.5 text-left">
          <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-150 group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          <GitHubMark className="size-[18px] shrink-0" />
          <span className="min-w-0">
            <span className="block truncate text-[14px] leading-5 font-medium tracking-[-0.01em]">
              <span className="font-normal text-subtle">{account}/</span>
              {name}
            </span>
            <span className="block text-[12px] text-muted">{says}</span>
          </span>
        </button>
        {settled && (
          <span className="flex items-center gap-1.5 text-[13px] text-ok">
            <Check className="size-4" strokeWidth={2} /> On roll
          </span>
        )}
        {add && (pull || settled) && (
          <button type="button" className={btn} onClick={add}>
            <Plus className="size-3.5" strokeWidth={1.5} /> Add its card
          </button>
        )}
        {pull ? (
          <a href={pull.url} target="_blank" rel="noopener noreferrer" className={primary}>
            Merge #{pull.number} on GitHub <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
          </a>
        ) : (
          canMove(repo) && (
            <button type="button" className={opened ? primary : `${btn} text-[13px]`} disabled={busy} onClick={move}>
              {busy ? <span className="shimmer">Opening the pull request…</span> : moveSaid(repo)}
            </button>
          )
        )}
      </div>
      {error && (
        <p role="alert" className="px-4 pb-3 text-[13px] text-danger">
          {error}
        </p>
      )}
      <Collapse open={open}>
        <div className="border-t border-line bg-canvas/60">
          <Jobs repo={repo} inset="px-4" />
        </div>
      </Collapse>
    </li>
  );
}
