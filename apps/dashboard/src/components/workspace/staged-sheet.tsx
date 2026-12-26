import { DIALECT_LABEL } from "@/lib/nosql-databases";
import { KIND_BLURB, KIND_LABEL } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import { Face } from "../resource/face";
import { Exact } from "./exact";
import { MakeButton, MakeHead } from "./pick-row";
import { Label } from "./sheet-rows";
import { trouble } from "./trouble";

/** A resource that isn't made yet: its name, then Create. Closed, its card stays on the canvas for later. */
export function StagedSheet({
  staged,
  linked,
  onClose,
  onRename,
  onRemove,
  onCreate,
}: {
  staged: Staged;
  /** The service it's linked to once made (it was asked for from that card). */
  linked?: string;
  onClose: () => void;
  onRename: (name: string) => void;
  onRemove: () => void;
  onCreate: () => void;
}) {
  const busy = staged.phase === "creating";
  /** Its product has it already: what's left is to put it in the project. */
  const made = !!staged.ref;
  const said = staged.error !== undefined ? trouble(staged.error, `roll couldn't ${made ? "put it here" : "make it"} just now.`) : undefined;
  return (
    <>
      <MakeHead mark={<Face kind={staged.kind} size={24} />} title={made ? staged.name : `New ${KIND_LABEL[staged.kind]}`} sub={staged.like?.pg_version ? `Version ${staged.like.pg_version}` : staged.like?.dialect ? `Works like ${DIALECT_LABEL[staged.like.dialect]}` : KIND_BLURB[staged.kind]} onClose={onClose} />
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-2 pb-4">
        {said && (
          <div role="alert" className="mb-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[12px] text-danger">
            {said.says}
            <Exact text={said.exact} />
          </div>
        )}
        {!made && (
          <>
            <Label>Name</Label>
            <input
              // Named for them; typing replaces it, Enter makes it.
              autoFocus
              onFocus={(e) => e.currentTarget.select()}
              onKeyDown={(e) => e.key === "Enter" && !busy && staged.name && (e.preventDefault(), onCreate())}
              value={staged.name}
              disabled={busy}
              onChange={(e) => onRename(e.target.value.toLowerCase())}
              aria-label="Name"
              spellCheck={false}
              className="h-9 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12.5px] outline-none focus:border-accent/60"
            />
          </>
        )}
        <p className="mt-2 text-[12px] leading-relaxed text-pretty text-muted">
          {made ? "It's made, but it isn't in this project yet, so its members can't open it. " : linked ? `Linked to ${linked} as soon as it's made. ` : ""}You pay for what it uses. When nobody uses it, it goes to sleep.
        </p>
      </div>
      <div className="flex shrink-0 items-center justify-between border-t border-line py-2.5 pr-3 pl-2">
        <button type="button" onClick={onRemove} disabled={busy} className="h-8 rounded-lg px-2 text-[12.5px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50">
          {made ? "Leave it out" : "Remove"}
        </button>
        <MakeButton busy={busy} disabled={!staged.name} onClick={onCreate}>
          {made ? (busy ? "Putting it here…" : "Put it here") : busy ? "Creating…" : "Create"}
        </MakeButton>
      </div>
    </>
  );
}
