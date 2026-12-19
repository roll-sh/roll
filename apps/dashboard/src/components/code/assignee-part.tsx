import { X } from "lucide-react";
import { useState } from "react";
import { Picker } from "@/components/bots/delegate-field";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { codeApi, type Change } from "@/lib/code-api";
import { Part } from "./shared";

const iconBtn = "grid size-6 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40";

/** A pull request's assignee (GitHub's): writers give it to someone who reads the repo, or to
 *  themselves, and take it off again; everyone else reads who has it. */
export function AssigneePart({ change: c, repo, writer, me, onChanged }: { change: Change; repo: string; writer: boolean; me: string | null; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The one just picked shows at once (undefined: none picked), until the pull request says so.
  const [picked, setPicked] = useState<string | null | undefined>(undefined);
  const shown = picked === undefined ? (c.assignee?.name ?? null) : picked;
  const assign = async (person: string | null) => {
    setBusy(true);
    setError(null);
    setPicked(person);
    try {
      await codeApi.updateChange(c.id, { assignee: person });
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPicked(undefined);
      setBusy(false);
    }
  };
  const open = c.state !== "landed" && c.state !== "closed";
  return (
    <Part title="Assignee">
      <div className="mt-2 flex min-h-7 min-w-0 items-center gap-2 text-[13px]">
        {shown ? (
          <>
            <Portrait name={shown} size={20} />
            <Link href={`/${encodeURIComponent(shown)}`} className="truncate text-fg/90 hover:underline">
              {shown}
            </Link>
            {writer && open && (
              <span className="ml-auto flex shrink-0 items-center">
                <Picker kind="person" repo={repo} onPick={(o) => assign(o.name)} disabled={busy} skip={shown} reassign />
                <button type="button" disabled={busy} onClick={() => assign(null)} aria-label={`Unassign ${shown}`} title="Unassign" className={iconBtn}>
                  <X className="size-3.5" />
                </button>
              </span>
            )}
          </>
        ) : writer && open ? (
          <span className="flex min-w-0 flex-wrap items-center gap-x-1 gap-y-0.5">
            <Picker kind="person" repo={repo} onPick={(o) => assign(o.name)} disabled={busy} />
            {me && (
              <button type="button" disabled={busy} onClick={() => assign(me)} className="min-h-7 rounded-md px-1 text-[12.5px] text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40">
                Assign to me
              </button>
            )}
          </span>
        ) : (
          <span className="text-subtle">No one</span>
        )}
      </div>
      {error && (
        <p role="alert" className="mt-1 text-[12px] text-danger">
          {error}
        </p>
      )}
    </Part>
  );
}
