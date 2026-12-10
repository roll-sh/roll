import { Pencil } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Markdown } from "./markdown";

/** A failed save says why and keeps what was typed (it never closes the editor). */
async function attempt(save: () => Promise<unknown>, setBusy: (b: boolean) => void, setError: (e: string | null) => void): Promise<boolean> {
  setBusy(true);
  setError(null);
  try {
    await save();
    return true;
  } catch (e) {
    setError(e instanceof Error ? e.message : String(e));
    return false;
  } finally {
    setBusy(false);
  }
}

const btn = "inline-flex h-7 items-center rounded-md border border-line-2 px-2.5 text-[12.5px] text-fg transition-colors hover:bg-fg/[0.04] disabled:opacity-40";
const primary = "inline-flex h-7 items-center rounded-md bg-fg px-2.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40";
const editBtn = "inline-flex size-7 shrink-0 items-center justify-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg";

/**
 * An issue's or a pull request's title, edited where it's shown (GitHub's and Linear's): its
 * writers get an Edit beside it; Enter saves, Escape leaves it as it was.
 */
export function EditableTitle({ value, canEdit, onSave, children }: { value: string; canEdit: boolean; onSave: (title: string) => Promise<unknown>; children: ReactNode }) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(value);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!editing)
    return (
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1">{children}</div>
        {canEdit && (
          <button type="button" aria-label="Edit the title" title="Edit the title" className={editBtn} onClick={() => (setText(value), setError(null), setEditing(true))}>
            <Pencil className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
      </div>
    );
  const save = async () => {
    const t = text.trim();
    if (!t || t === value) return setEditing(false);
    if (await attempt(() => onSave(t), setBusy, setError)) setEditing(false);
  };
  return (
    <form
      className="space-y-2"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <input
        autoFocus
        value={text}
        aria-label="Title"
        maxLength={256}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setEditing(false)}
        className="h-10 w-full rounded-lg border border-line-2 bg-panel px-3 text-[18px] font-semibold tracking-[-0.03em] text-fg outline-none focus:border-accent/60"
      />
      <div className="flex items-center gap-2">
        <button type="submit" disabled={busy || !text.trim()} className={primary}>
          {busy ? "Saving…" : "Save"}
        </button>
        <button type="button" onClick={() => setEditing(false)} className={btn}>
          Cancel
        </button>
        {error && <span className="text-[12px] text-danger">{error}</span>}
      </div>
    </form>
  );
}

/** A description in Markdown, with an Edit for its writers: the text as typed while editing. */
export function EditableBody({ value, canEdit, onSave, className = "" }: { value: string; canEdit: boolean; onSave: (body: string) => Promise<unknown>; className?: string }) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(value);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!editing)
    return (
      <div className="group/body relative">
        {value.trim() ? <Markdown source={value} className={className} /> : <p className="text-[13px] text-subtle">No description.</p>}
        {canEdit && (
          <button type="button" aria-label="Edit the description" title="Edit the description" className={`${editBtn} absolute -top-1 -right-2`} onClick={() => (setText(value), setError(null), setEditing(true))}>
            <Pencil className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
      </div>
    );
  return (
    <form
      className="space-y-2"
      onSubmit={(e) => {
        e.preventDefault();
        void attempt(() => onSave(text), setBusy, setError).then((ok) => ok && setEditing(false));
      }}
    >
      <textarea
        autoFocus
        value={text}
        aria-label="Description"
        rows={Math.min(20, Math.max(6, text.split("\n").length + 1))}
        onChange={(e) => setText(e.target.value)}
        className="w-full resize-y rounded-lg border border-line-2 bg-bg px-3 py-2 font-mono text-[12.5px] leading-relaxed text-fg outline-none focus:border-accent/60"
      />
      <div className="flex items-center gap-2">
        <button type="submit" disabled={busy || text === value} className={primary}>
          {busy ? "Saving…" : "Save"}
        </button>
        <button type="button" onClick={() => setEditing(false)} className={btn}>
          Cancel
        </button>
        <span className="text-[11.5px] text-subtle">Markdown</span>
        {error && <span className="text-[12px] text-danger">{error}</span>}
      </div>
    </form>
  );
}

/** Close or reopen, for its writers: a closed issue or pull request comes back. */
export function OpenClose({ open, onSet }: { open: boolean; onSet: (open: boolean) => Promise<unknown> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <span className="inline-flex items-center gap-2">
      <button type="button" disabled={busy} className={btn} onClick={() => void attempt(() => onSet(!open), setBusy, setError)}>
        {busy ? "…" : open ? "Close" : "Reopen"}
      </button>
      {error && <span className="text-[12px] text-danger">{error}</span>}
    </span>
  );
}
