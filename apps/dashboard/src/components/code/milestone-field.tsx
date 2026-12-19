import { Milestone as MilestoneIcon, Settings2 } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { Connecting } from "@/components/loading";
import { Dropdown } from "@/components/repo/dropdown";
import { milestoneHref, milestonesHref } from "@/components/repo/paths";
import { codeApi, type Milestone, type MilestoneRef } from "@/lib/code-api";

/** The milestone an issue or a pull request is in (GitHub's sidebar part): a link to it, and for
 *  its writers a picker of the repo's open milestones (and "No milestone"). The pick shows at once
 *  and goes back if the API says no. */
export function MilestoneField({ repo, current, writer, onPick }: { repo: string; current: MilestoneRef | undefined; writer: boolean; onPick: (number: number | null) => Promise<unknown> }) {
  // The one just picked (undefined: none picked), until the item says so.
  const [picked, setPicked] = useState<MilestoneRef | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const shown = picked === undefined ? (current ?? null) : picked;
  const pick = async (m: MilestoneRef | null) => {
    setError(null);
    setPicked(m);
    try {
      await onPick(m ? m.number : null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPicked(undefined);
    }
  };
  return (
    <div className="min-w-0 text-[13px]">
      <div className="flex min-h-7 min-w-0 items-center gap-2">
        {shown ? (
          <Link href={milestoneHref(repo, shown.number)} className="inline-flex min-w-0 items-center gap-1.5 text-fg/90 hover:underline">
            <MilestoneIcon className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
            <span className="truncate">{shown.title}</span>
          </Link>
        ) : (
          <span className="text-subtle">No milestone</span>
        )}
        {writer && (
          <span className="ml-auto shrink-0">
            <Dropdown
              className="grid size-6 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
              panelClassName="w-64 !p-2"
              label={
                <>
                  <Settings2 className="size-3.5" strokeWidth={1.5} />
                  <span className="sr-only">Choose a milestone</span>
                </>
              }
            >
              {(close, open) => open && <Choices repo={repo} current={shown?.number ?? null} onPick={(m) => (close(), void pick(m))} />}
            </Dropdown>
          </span>
        )}
      </div>
      {error && (
        <p role="alert" className="mt-1 text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

/** The repo's open milestones, read each time the picker opens. */
function Choices({ repo, current, onPick }: { repo: string; current: number | null; onPick: (m: MilestoneRef | null) => void }) {
  const [list, setList] = useState<Milestone[] | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    codeApi.milestones(repo).then(
      (ms) => live && setList(ms),
      () => live && setFailed(true),
    );
    return () => {
      live = false;
    };
  }, [repo]);
  const row = "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors hover:bg-fg/[0.06]";
  return (
    <div role="menu" aria-label="Milestones" className="space-y-0.5">
      {failed ? (
        <p className="px-2 py-1.5 text-[12.5px] text-danger">The milestones didn't load.</p>
      ) : list === null ? (
        <div className="px-2 py-1.5">
          <Connecting shape="lines" rows={2} label="Loading milestones…" />
        </div>
      ) : (
        list.map((m) => (
          <button key={m.number} type="button" role="menuitemradio" aria-checked={m.number === current} onClick={() => onPick(m)} className={`${row} ${m.number === current ? "bg-fg/[0.06]" : ""}`}>
            <span className="min-w-0 flex-1 truncate text-fg">{m.title}</span>
            {m.due_on && <span className="shrink-0 font-mono text-[11px] text-subtle">{m.due_on}</span>}
          </button>
        ))
      )}
      {list?.length === 0 && <p className="px-2 py-1.5 text-[12.5px] text-subtle">No open milestones.</p>}
      {current !== null && (
        <button type="button" role="menuitemradio" aria-checked={false} onClick={() => onPick(null)} className={`${row} text-muted`}>
          No milestone
        </button>
      )}
      <div className="mt-1 border-t border-line pt-1">
        <Link href={milestonesHref(repo)} className={`${row} text-muted`}>
          Manage milestones
        </Link>
      </div>
    </div>
  );
}
