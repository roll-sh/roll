import { CircleCheck, CircleDot, X } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { quiet } from "@/components/owner/follow";
import { codeApi, type WorkRef } from "@/lib/code-api";

/**
 * The issues this one waits on (Linear's "Blocked by"; `…/work/{id}/blockers`): each with its
 * state, done ones struck through. Writers add one by its number and take one off; the whole list
 * is sent, and roll refuses a cycle or more than 30 (said here). A bot's turn on an issue with an
 * open blocker waits for it.
 */
export function BlockedByField({ work, number, repo, canEdit }: { work: string; number: number; repo: string; canEdit: boolean }) {
  const [list, setList] = useState<WorkRef[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [adding, setAdding] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    quiet()
      .then((c) => c.blockers(work))
      .then(
        (r) => live && setList(r.blocked_by),
        () => live && setFailed(true),
      );
    return () => {
      live = false;
    };
  }, [work]);

  const save = async (next: (string | number)[]) => {
    setBusy(true);
    setError(null);
    try {
      setList((await codeApi.setBlockers(work, next)).blocked_by);
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };

  if (failed) return <span className="text-subtle">Couldn&apos;t be read</span>;
  if (!list) return <span className="text-subtle">…</span>;
  const n = Number(adding.replace(/^#/, ""));
  const self = n === number;
  const ok = Number.isInteger(n) && n > 0 && !self && !list.some((b) => b.number === n);
  return (
    <div className="space-y-2">
      {list.length === 0 ? (
        <span className="text-subtle">Nothing</span>
      ) : (
        <ul className="grid gap-1.5">
          {list.map((b) => {
            const done = b.state === "done" || b.state === "closed";
            return (
              <li key={b.id} className="group flex min-w-0 items-start gap-1.5 text-[12.5px] leading-snug">
                {done ? <CircleCheck className="mt-px size-3.5 shrink-0 text-muted" /> : <CircleDot className="mt-px size-3.5 shrink-0 text-accent" />}
                <Link href={`/${repo}/work/${b.number}`} className={`min-w-0 flex-1 hover:underline ${done ? "text-muted line-through" : "text-fg"}`}>
                  {b.title || "Untitled"} <span className="font-mono text-[11.5px] text-subtle no-underline">#{b.number}</span>
                </Link>
                {canEdit && (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void save(list.filter((x) => x.id !== b.id).map((x) => x.id))}
                    aria-label={`It doesn't wait on #${b.number} any more`}
                    className="grid size-6 shrink-0 place-items-center rounded text-subtle opacity-0 transition-opacity group-hover:opacity-100 hover:text-fg focus-visible:opacity-100"
                  >
                    <X className="size-3.5" />
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {canEdit && (
        <form
          className="flex items-center gap-1.5"
          onSubmit={async (e) => {
            e.preventDefault();
            if (ok && !busy && (await save([...list.map((b) => b.id), n]))) setAdding("");
          }}
        >
          <input
            value={adding}
            onChange={(e) => (setAdding(e.target.value), setError(null))}
            aria-invalid={self}
            aria-describedby={self ? `${work}-self` : undefined}
            placeholder="#12"
            inputMode="numeric"
            aria-label="An issue it waits on, by number"
            className="h-7 w-20 rounded-md border border-line bg-panel px-2 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-line-2"
          />
          <button type="submit" disabled={!ok || busy} className="h-7 rounded-md px-2 text-[12px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg disabled:opacity-50">
            {busy ? "Saving…" : "Add"}
          </button>
        </form>
      )}
      {self && (
        <p id={`${work}-self`} className="text-[12px] text-subtle">
          That&apos;s this issue.
        </p>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}
