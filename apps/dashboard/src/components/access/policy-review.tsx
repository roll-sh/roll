import { useMemo, useState } from "react";
import { policyEdit, type Policy } from "@/lib/access-api";
import { useKept } from "../agents/ui/kept";
import { ShellDialog as Dialog } from "../lazy-dialogs";
import { btn, ErrorNote } from "../ui";
import { SimulationResult, useSimulation } from "./what-would-change";

/** A policy edit waiting for its review: the policy as it is, the one proposed, and who's told. */
export interface PendingEdit {
  before: Policy;
  after: Policy;
  /** Saved (true), or left as it was (false). */
  done: (saved: boolean) => void;
}

/**
 * Every edit to the access policy is reviewed here before it's saved (docs/permissions.md, "A
 * what-if before every policy save"): what it changes, in words, and the what-if of the settings
 * that decide requests (guardrails, agents' asks, the flow guard, unusual behaviour) replayed
 * against the last week's requests. Save waits for that answer: no edit is applied without it.
 */
export function PolicyReview({ pending, save }: { pending: PendingEdit | null; save: (p: Policy) => Promise<void> }) {
  const kept = useKept(pending);
  const shown = kept.value;
  return shown ? <Review key={kept.key} open={kept.open} edit={shown} save={save} onExited={kept.onExited} /> : null;
}

function Review({ open, edit, save, onExited }: { open: boolean; edit: PendingEdit; save: (p: Policy) => Promise<void>; onExited: () => void }) {
  const { lines, replay } = useMemo(() => policyEdit(edit.before, edit.after), [edit]);
  const { sim, busy, error, look } = useSimulation(replay, true);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const ready = replay === null || sim !== null;
  const commit = async () => {
    setSaving(true);
    setSaveError(null);
    try {
      await save(edit.after);
      edit.done(true);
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
                    <li key={`+${x}`}>adds {x}</li>
                  ))}
                  {l.removed?.map((x) => (
                    <li key={`-${x}`}>removes {x}</li>
                  ))}
                </ul>
              )}
            </li>
          ))}
        </ul>
        {replay === null ? (
          <p className="text-subtle">Nothing to replay: the what-if replays guardrails, agents&apos; asks, the flow guard and unusual behaviour, and this change is to none of them.</p>
        ) : sim ? (
          <SimulationResult sim={sim} />
        ) : busy ? (
          <p className="shimmer text-muted">Replaying the last week…</p>
        ) : error ? (
          <div className="space-y-2">
            <ErrorNote error={`The what-if didn't answer, so this can't be saved yet: ${error}`} />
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
