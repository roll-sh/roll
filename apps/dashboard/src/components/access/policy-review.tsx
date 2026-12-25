import { useMemo, useState } from "react";
import { policyEdit, type Policy } from "@/lib/access-api";
import { useKept } from "../agents/ui/kept";
import { ShellDialog as Dialog } from "../lazy-dialogs";
import { btn, ErrorNote } from "../ui";
import { useNames, usePeople } from "./names";
import { SimulationResult, useSimulation } from "./what-would-change";

/** A policy edit waiting for its review: the policy as it is, the one proposed, and who's told. */
export interface PendingEdit {
  before: Policy;
  after: Policy;
  /** Somebody saved the policy while this was reviewed: it's shown again, on top of what's there now. */
  moved?: boolean;
  /** Saved (true), or left as it was (false). */
  done: (saved: boolean) => void;
}

/**
 * Every edit to the access policy is reviewed here before it's saved (docs/permissions.md, "A
 * what-if before every policy save"): what it changes, in words, and the what-if of the settings
 * that decide requests (guardrails, agents' asks, the flow guard, unusual behaviour) replayed
 * against the last week's requests. Save waits for that answer: no edit is applied without it.
 * `save` answers whether it was saved: not when the policy moved meanwhile, which is a review again.
 */
export function PolicyReview({ pending, save }: { pending: PendingEdit | null; save: (e: PendingEdit) => Promise<boolean> }) {
  const kept = useKept(pending);
  const shown = kept.value;
  return shown ? <Review key={kept.key} open={kept.open} edit={shown} save={save} onExited={kept.onExited} /> : null;
}

function Review({ open, edit, save, onExited }: { open: boolean; edit: PendingEdit; save: (e: PendingEdit) => Promise<boolean>; onExited: () => void }) {
  const names = useNames(usePeople());
  const { lines, replay } = useMemo(() => policyEdit(edit.before, edit.after, names), [edit, names]);
  const { sim, busy, error, look } = useSimulation(replay, true);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const ready = replay === null || sim !== null;
  const commit = async () => {
    setSaving(true);
    setSaveError(null);
    try {
      if (await save(edit)) edit.done(true);
      // The same what-if, against the policy as it is now.
      else void look();
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };
  return (
    <Dialog
      open={open}
      onClose={() => edit.done(false)}
      onExited={onExited}
      busy={saving}
      title="Save this policy change?"
      lead="What it changes, and what it would have done to the last week's requests."
      className="w-[min(560px,100%)]"
      footer={
        <>
          <button type="button" onClick={() => edit.done(false)} disabled={saving} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button
            type="button"
            onClick={() => void commit()}
            disabled={!ready || saving}
            className="flex h-8 items-center rounded-md bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40"
          >
            {saving ? <span className="shimmer">Saving…</span> : "Save"}
          </button>
        </>
      }
    >
      <div className="space-y-3 text-[12.5px]">
        {edit.moved && (
          <p role="status" className="rounded-lg border border-line bg-fg/[0.03] px-3 py-2 text-fg">
            Somebody changed the policy while this was open, so nothing is saved yet. This is your change to the policy as it is now.
          </p>
        )}
        <ul className="space-y-1.5">
          {lines.map((l) => (
            <li key={l.setting}>
              <span className="text-fg">{l.setting}</span>
              {l.was !== undefined ? (
                <span className="text-muted">
                  : {l.was} → <span className="text-fg">{l.now}</span>
                </span>
              ) : (
                <ul className="mt-0.5 space-y-0.5 text-muted">
                  {l.added?.map((x) => (
                    <li key={`+${x}`}>added: {x}</li>
                  ))}
                  {l.removed?.map((x) => (
                    <li key={`-${x}`}>taken out: {x}</li>
                  ))}
                </ul>
              )}
            </li>
          ))}
        </ul>
        {replay === null ? (
          <p className="text-subtle">It changes nothing about requests that were made, so there&apos;s nothing to compare.</p>
        ) : sim ? (
          <SimulationResult sim={sim} />
        ) : busy ? (
          <p className="shimmer text-muted">Replaying the last week…</p>
        ) : error ? (
          <div className="space-y-2">
            <ErrorNote error={`This can't be saved yet: ${error}`} />
            <button type="button" onClick={() => void look()} className={btn}>
              Try again
            </button>
          </div>
        ) : null}
        <ErrorNote error={saveError} />
      </div>
    </Dialog>
  );
}
