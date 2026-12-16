import { Check } from "lucide-react";
import { useCallback, useRef, useState, type ReactNode } from "react";
import { useDismiss, walkArrows } from "../menu-keys";
import { opensPreviews } from "@/lib/preview-mentions";
import { NOTE_PRIORITIES, previewsApi, type NoteAssignment, type NotePriority } from "@/lib/previews-api";
import { useMembers } from "./preview-mentions";
import { errorText } from "./previews-common";

/** A priority as a row or a button says it. */
export const PRIORITY_LABEL: Record<NotePriority, string> = { urgent: "Urgent", high: "High", medium: "Medium", low: "Low" };

/** A note's assignee and priority as quiet tags on a list's row (nothing for neither). The two
 * priorities that ask for attention read stronger; no colour says it. */
export function AssignmentTags({ assignee, priority }: { assignee?: string | null; priority?: NotePriority | null }) {
  return (
    <>
      {priority && (
        <span className={`shrink-0 rounded border border-line-2 px-1 text-[10.5px] ${priority === "urgent" || priority === "high" ? "text-fg" : "text-muted"}`} title={`Priority: ${PRIORITY_LABEL[priority].toLowerCase()}`}>
          {PRIORITY_LABEL[priority].toLowerCase()}
        </span>
      )}
      {assignee && (
        <span className="shrink-0 rounded border border-line-2 px-1 text-[10.5px] text-soft" title={`Assigned to ${assignee}`}>
          @{assignee}
        </span>
      )}
    </>
  );
}

const TRIGGER = "h-6 rounded-md border border-line-2 px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-40";

/** A button and the list that drops from it (`pop`): one pick closes it. `className`: the
 * button's, where it isn't a note's. */
export function Picker({ label, name, disabled = false, className = TRIGGER, children }: { label: ReactNode; name: string; disabled?: boolean; className?: string; children: (close: () => void) => ReactNode }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useDismiss(open, close, root, trigger);
  return (
    <div ref={root} className="relative" onKeyDown={walkArrows}>
      <button ref={trigger} type="button" aria-haspopup="listbox" aria-expanded={open} aria-label={name} disabled={disabled} onClick={() => setOpen(!open)} className={className}>
        {label}
      </button>
      {open && (
        <ul role="listbox" aria-label={name} className="pop pop-in absolute top-[calc(100%+6px)] left-0 z-30 max-h-64 w-52 origin-top-left overflow-y-auto rounded-lg p-1 motion-reduce:animate-none">
          {children(close)}
        </ul>
      )}
    </div>
  );
}

export function Option({ picked, onPick, children, hint }: { picked: boolean; onPick: () => void; children: ReactNode; hint?: string }) {
  return (
    <li role="option" aria-selected={picked}>
      <button type="button" onClick={onPick} className="flex w-full items-center gap-2 rounded-md px-2 py-1 text-left text-[12px] text-soft hover:bg-fg/[0.06] hover:text-fg">
        <span className="min-w-0 flex-1 truncate">{children}</span>
        {hint && <span className="shrink-0 text-[11px] text-subtle">{hint}</span>}
        {picked && <Check className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />}
      </button>
    </li>
  );
}

/**
 * Who a note is assigned to and how much it matters (docs/previews.md, "Notes assigned, with a
 * priority"): two pickers on the note's thread. The assignee is one of the project's members who
 * can open its previews, the people `@` suggests in a note (roll refuses anyone else); picking
 * one mails them once. `value` is what roll last said; each pick is sent on its own and `onChange`
 * takes roll's answer.
 */
export function NoteAssign({ previewId, note, project, value, onChange }: { previewId: string; note: string; project: string | undefined; value: NoteAssignment; onChange: (now: NoteAssignment) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [asked, setAsked] = useState(false);
  // Read once the picker is opened, as the composer reads them once `@` is typed.
  const members = useMembers(project, asked).filter(opensPreviews);
  const set = async (change: Partial<NoteAssignment>) => {
    setBusy(true);
    setError(null);
    try {
      onChange(await previewsApi.assignNote(previewId, note, change));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-1.5">
      <div className="flex flex-wrap items-center gap-1.5" onPointerDown={() => setAsked(true)} onFocus={() => setAsked(true)}>
        <Picker name="Assign the note" disabled={busy} label={value.assignee ? <>Assigned to <span className="font-medium">@{value.assignee}</span></> : "Assign"}>
          {(close) => (
            <>
              {members.map((m) => (
                <Option
                  key={m.user}
                  picked={m.handle.toLowerCase() === value.assignee?.toLowerCase()}
                  hint={m.role}
                  onPick={() => {
                    close();
                    void set({ assignee: m.handle });
                  }}
                >
                  @{m.handle}
                </Option>
              ))}
              {members.length === 0 && <li className="px-2 py-1 text-[12px] text-subtle">No members who can open previews.</li>}
              {value.assignee && (
                <Option
                  picked={false}
                  onPick={() => {
                    close();
                    void set({ assignee: null });
                  }}
                >
                  Nobody
                </Option>
              )}
            </>
          )}
        </Picker>
        <Picker name="Set the note's priority" disabled={busy} label={value.priority ? <>Priority: <span className="font-medium">{PRIORITY_LABEL[value.priority].toLowerCase()}</span></> : "Priority"}>
          {(close) => (
            <>
              {NOTE_PRIORITIES.map((p) => (
                <Option
                  key={p}
                  picked={p === value.priority}
                  onPick={() => {
                    close();
                    void set({ priority: p });
                  }}
                >
                  {PRIORITY_LABEL[p]}
                </Option>
              ))}
              {value.priority && (
                <Option
                  picked={false}
                  onPick={() => {
                    close();
                    void set({ priority: null });
                  }}
                >
                  None
                </Option>
              )}
            </>
          )}
        </Picker>
      </div>
      {error && <p className="mt-1 text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}
