import { Pencil, Plus } from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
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
export function EditableBody({
  value,
  canEdit,
  onSave,
  template,
  className = "",
  repo,
}: {
  value: string;
  canEdit: boolean;
  onSave: (body: string) => Promise<unknown>;
  /** What an empty description starts from when it's edited (a pull request's: the repo's template), null for nothing. */
  template?: () => Promise<string | null>;
  className?: string;
  /** Links `#N` in it to the repo's issue or pull request. */
  repo?: string;
}) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(value);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [templated, setTemplated] = useState(false);
  // Which Edit this is, and whether anything was typed in it: a template fills only the session
  // that asked for it, before its first keys (a slow read can't land on a later one, or a save).
  const session = useRef({ n: 0, typed: false, open: false });
  const edit = () => {
    setText(value);
    setError(null);
    setTemplated(false);
    setEditing(true);
    const mine = (session.current = { n: session.current.n + 1, typed: false, open: true });
    if (value.trim() || !template) return;
    void template()
      .catch(() => null)
      .then((t) => {
        if (!t?.trim() || session.current !== mine || mine.typed || !mine.open) return;
        setText(t);
        setTemplated(true);
      });
  };
  const close = () => {
    session.current.open = false;
    setEditing(false);
  };
  if (!editing)
    return (
      <div className="group/body relative">
        {value.trim() ? <Markdown source={value} className={className} repo={repo} /> : <p className="text-[13px] text-subtle">No description.</p>}
        {canEdit && (
          <button type="button" aria-label="Edit the description" title="Edit the description" className={`${editBtn} absolute -top-1 -right-2`} onClick={edit}>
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
        void attempt(() => onSave(text), setBusy, setError).then((ok) => ok && close());
      }}
    >
      <textarea
        autoFocus
        value={text}
        aria-label="Description"
        rows={Math.min(20, Math.max(6, text.split("\n").length + 1))}
        onChange={(e) => {
          session.current.typed = true;
          setText(e.target.value);
        }}
        className="w-full resize-y rounded-lg border border-line-2 bg-bg px-3 py-2 font-mono text-[12.5px] leading-relaxed text-fg outline-none focus:border-accent/60"
      />
      <div className="flex items-center gap-2">
        <button type="submit" disabled={busy || text === value} className={primary}>
          {busy ? "Saving…" : "Save"}
        </button>
        <button type="button" onClick={close} className={btn}>
          Cancel
        </button>
        <span className="text-[11.5px] text-subtle">{templated ? "Markdown · from the repo's template" : "Markdown"}</span>
        {error && <span className="text-[12px] text-danger">{error}</span>}
      </div>
    </form>
  );
}

/**
 * Closing an issue the way it ended (GitHub's close reasons): completed (`done`), not planned
 * (`closed`), or a duplicate of another (`closed`, with a comment that says which, its `#N` a link).
 * A finished one reopens.
 */
export function IssueClose({
  open,
  onState,
  onDuplicate,
}: {
  open: boolean;
  onState: (state: "open" | "done" | "closed") => Promise<unknown>;
  onDuplicate: (number: number) => Promise<unknown>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dup, setDup] = useState<string | null>(null);
  const run = (fn: () => Promise<unknown>) => void attempt(fn, setBusy, setError);
  const note = error && <span className="text-[12px] text-danger">{error}</span>;
  if (!open)
    return (
      <span className="inline-flex items-center gap-2">
        <button type="button" disabled={busy} className={btn} onClick={() => run(() => onState("open"))}>
          {busy ? "…" : "Reopen"}
        </button>
        {note}
      </span>
    );
  if (dup !== null) {
    const n = Number(dup.replace(/^#/, ""));
    const ok = Number.isSafeInteger(n) && n > 0;
    return (
      <form
        className="inline-flex flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (ok) run(async () => (await onDuplicate(n), setDup(null)));
        }}
      >
        <input autoFocus value={dup} onChange={(e) => setDup(e.target.value)} placeholder="#12" aria-label="Duplicate of issue number" inputMode="numeric" className="h-7 w-20 rounded-md border border-line-2 bg-bg px-2 font-mono text-[12.5px] outline-none focus:border-accent/60" />
        <button type="submit" disabled={busy || !ok} className={btn}>
          {busy ? "…" : "Close as duplicate"}
        </button>
        <button type="button" onClick={() => setDup(null)} className={btn}>
          Cancel
        </button>
        {note}
      </form>
    );
  }
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <button type="button" disabled={busy} className={btn} onClick={() => run(() => onState("done"))}>
        {busy ? "…" : "Close as completed"}
      </button>
      <button type="button" disabled={busy} className={btn} onClick={() => run(() => onState("closed"))}>
        Not planned
      </button>
      <button type="button" disabled={busy} className={btn} onClick={() => setDup("")}>
        Duplicate…
      </button>
      {note}
    </span>
  );
}

/** Labels as a person types them: commas or spaces between, each at most 50 characters, 20 at most (the server's bounds). */
export function parseLabels(text: string): string[] {
  return [...new Set(text.split(/[,\s]+/).map((l) => l.trim()).filter(Boolean))].slice(0, 20).map((l) => l.slice(0, 50));
}

/** Labels, set where they're shown (GitHub's side rail): chips, and for its writers an Edit that takes them as text. */
/** `inline`: under a title, with no heading to say what it is: none reads "Add labels" (to a writer). */
export function LabelsField({ labels, canEdit, onSave, inline = false }: { labels: string[]; canEdit: boolean; onSave: (labels: string[]) => Promise<unknown>; inline?: boolean }) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const edit = () => (setText(labels.join(", ")), setError(null), setEditing(true));
  if (!editing && inline && !labels.length)
    return canEdit ? (
      <button type="button" onClick={edit} className="inline-flex min-h-6 items-center gap-1 text-subtle transition-colors hover:text-fg">
        <Plus className="size-3.5" strokeWidth={1.5} /> Add labels
      </button>
    ) : null;
  if (!editing)
    return (
      <span className="flex flex-wrap items-center gap-1.5">
        {labels.length ? (
          labels.map((l) => (
            <span key={l} className="rounded-full border border-line px-2 py-px text-[12px] text-muted">
              {l}
            </span>
          ))
        ) : (
          <span className="text-subtle">None</span>
        )}
        {canEdit && (
          <button type="button" aria-label="Edit the labels" title="Edit the labels" className={editBtn} onClick={edit}>
            <Pencil className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
      </span>
    );
  return (
    <form
      className="space-y-2"
      onSubmit={(e) => {
        e.preventDefault();
        void attempt(() => onSave(parseLabels(text)), setBusy, setError).then((ok) => ok && setEditing(false));
      }}
    >
      <input
        autoFocus
        value={text}
        aria-label="Labels"
        placeholder="bug, auth"
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setEditing(false)}
        className="h-8 w-full rounded-md border border-line-2 bg-panel px-2 text-[12.5px] text-fg outline-none focus:border-accent/60"
      />
      <div className="flex flex-wrap items-center gap-2">
        <button type="submit" disabled={busy} className={primary}>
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

const PRIORITY_CLASS = ["text-danger", "text-fg", "text-muted", "text-subtle"];

/** An issue's priority (P0 first), a picker for its writers. */
export function PriorityField({ priority, canEdit, onSave }: { priority: number; canEdit: boolean; onSave: (priority: number) => Promise<unknown> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const shown = <span className={`font-mono text-[12.5px] ${PRIORITY_CLASS[priority] ?? "text-muted"}`}>P{priority}</span>;
  if (!canEdit) return shown;
  return (
    <span className="flex flex-wrap items-center gap-2">
      <select
        aria-label="Priority"
        value={priority}
        disabled={busy}
        onChange={(e) => void attempt(() => onSave(Number(e.target.value)), setBusy, setError)}
        className={`h-7 rounded-md border border-line-2 bg-panel px-1.5 font-mono text-[12.5px] outline-none focus:border-accent/60 ${PRIORITY_CLASS[priority] ?? "text-muted"}`}
      >
        {[0, 1, 2, 3].map((p) => (
          <option key={p} value={p}>
            P{p}
          </option>
        ))}
      </select>
      {error && <span className="text-[12px] text-danger">{error}</span>}
    </span>
  );
}
