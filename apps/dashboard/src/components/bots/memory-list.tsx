import { Check, Globe, Lock, Pencil, Plus, ShieldAlert, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { Markdown } from "@/components/code/markdown";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { viewerBots, type MemoryEntry } from "@/lib/bots-api";
import { ago } from "@/lib/time";
import { DotLine, Failed, field, ghost, Rows, sheet, solid, Tag, useLoad } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { sessionHref } from "@/lib/bots-panel";
import { useNow } from "./clock";

const UNDO_MS = 6000;

/**
 * A bot's memory (docs/code/bots.md §7.8): what it keeps between sessions, by repository, each
 * entry saying where it came from (a session it learned it in, or the person who wrote it). An
 * entry is edited in place; forgetting one takes it out at once and gives six seconds to undo
 * before it's gone for good. One a turn kept while it read outsiders' words is unconfirmed: turns
 * read it as data until an admin confirms it, here or for every repository.
 */
export function MemoryList({ owner, handle }: { owner: string; handle: string }) {
  const mem = useLoad(() => viewerBots.memory(owner, handle), [owner, handle]);
  const [items, setItems] = useState<MemoryEntry[] | null>(null);
  const [repo, setRepo] = useState<string>("all");
  const [pending, setPending] = useState<{ entry: MemoryEntry; timer: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  useEffect(() => {
    if (mem.status === "ready") setItems(mem.data);
  }, [mem.status, mem.data]);
  // A forget still waiting when the page goes: it happens then.
  const pendingRef = useRef(pending);
  pendingRef.current = pending;
  useEffect(
    () => () => {
      const p = pendingRef.current;
      if (p) {
        window.clearTimeout(p.timer);
        void viewerBots.forget(owner, handle, p.entry.id).catch(() => null);
      }
    },
    [owner, handle],
  );
  const repos = useMemo(() => [...new Set((items ?? []).map((m) => m.repo ?? ""))].sort(), [items]);

  if (mem.status === "loading") return <Rows n={4} />;
  if (mem.status === "absent") return <p className="text-[13px] text-muted">Memory isn&apos;t readable on this roll yet.</p>;
  if (mem.status === "error") return <Failed what="its memory" error={mem.error} onRetry={() => void mem.reload()} />;
  const list = (items ?? []).filter((m) => repo === "all" || (m.repo ?? "") === repo);

  const forget = (m: MemoryEntry) => {
    // One undo at a time: an earlier one goes through now.
    if (pending) {
      window.clearTimeout(pending.timer);
      void viewerBots.forget(owner, handle, pending.entry.id).catch((e) => setError(errorText(e)));
    }
    setItems((xs) => (xs ?? []).filter((x) => x.id !== m.id));
    const timer = window.setTimeout(() => {
      setPending(null);
      viewerBots.forget(owner, handle, m.id).catch((e) => {
        setError(errorText(e));
        setItems((xs) => [m, ...(xs ?? [])]);
      });
    }, UNDO_MS);
    setPending({ entry: m, timer });
  };
  const undo = () => {
    if (!pending) return;
    window.clearTimeout(pending.timer);
    setItems((xs) => [...(xs ?? []), pending.entry].sort((a, b) => b.updated_at - a.updated_at));
    setPending(null);
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="scroll-fade-x -mx-1 flex gap-1 overflow-x-auto px-1 [scrollbar-width:none]">
          {["all", ...repos].map((r) => (
            <button
              key={r}
              type="button"
              aria-pressed={repo === r}
              onClick={() => setRepo(r)}
              className={`h-7 max-sm:h-9 shrink-0 rounded-lg border px-2.5 text-[12px] transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${repo === r ? "border-line-3 bg-fg/[0.05] text-fg" : "border-line text-muted hover:text-fg"} ${r && r !== "all" ? "font-mono" : ""}`}
            >
              {r === "all" ? `All · ${items?.length ?? 0}` : r || "Every repository"}
            </button>
          ))}
        </div>
        <AddMemory owner={owner} handle={handle} repos={repos.filter(Boolean)} repo={repo === "all" ? null : repo || null} onAdded={(m) => setItems((xs) => [m, ...(xs ?? [])])} />
      </div>
      <p className="text-[12.5px] text-muted">What it keeps between sessions. It reads the entries for the repository it&apos;s working in, and the ones for every repository, at the start of each turn.</p>
      {error && <p className="text-[12px] text-danger">{error}</p>}
      {list.length === 0 ? (
        <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>Nothing remembered{repo !== "all" ? " for this repository" : ""} yet.</div>
      ) : (
        <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
          {list.map((m) => (
            <Entry key={m.id} entry={m} owner={owner} handle={handle} now={now} onForget={() => forget(m)} onEdited={(n) => setItems((xs) => (xs ?? []).map((x) => (x.id === n.id ? n : x)))} />
          ))}
        </ul>
      )}
      <Collapse open={!!pending}>
        <div role="status" className="flex items-center justify-between gap-3 rounded-xl border border-line-2 bg-panel px-4 py-2.5 text-[13px]">
          <span className="min-w-0 truncate">
            Forgot “<span className="text-muted">{pending?.entry.text}</span>”
          </span>
          <button type="button" onClick={undo} className={ghost}>
            Undo
          </button>
        </div>
      </Collapse>
    </div>
  );
}

function Entry({ entry: m, owner, handle, now, onForget, onEdited }: { entry: MemoryEntry; owner: string; handle: string; now: number; onForget: () => void; onEdited: (m: MemoryEntry) => void }) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(m.text);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const confirmNote = async (ownerWide: boolean) => {
    // Every repository's turns read it from then on, a private repo's too: asked first.
    if (ownerWide && !(await confirmAction("Confirm this note for every repository? Every turn of this bot reads it as its own note, in private repositories too.", { action: "Confirm for every repository" }))) return;
    setBusy(true);
    setError(null);
    try {
      onEdited(await viewerBots.confirmMemory(owner, handle, m.id, ownerWide));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      onEdited(await viewerBots.editMemory(owner, handle, m.id, text.trim()));
      setEditing(false);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <li className="group bot-arrive px-4 py-3">
      {editing ? (
        <form
          className="space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (text.trim() && text.trim() !== m.text) void save();
          }}
        >
          <textarea
            autoFocus
            aria-label="What it remembers"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") setEditing(false);
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                if (text.trim()) void save();
              }
            }}
            rows={2}
            className={`${field} resize-y`}
          />
          <div className="flex items-center gap-2">
            <button type="submit" disabled={busy || !text.trim() || text.trim() === m.text} className={solid}>
              {busy ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
            <button type="button" onClick={() => (setEditing(false), setText(m.text))} className={ghost}>
              Cancel
            </button>
            {error && <span className="text-[12px] text-danger">{error}</span>}
          </div>
        </form>
      ) : (
        <div className="flex items-start gap-3">
          <div className="min-w-0 flex-1">
            <Markdown source={m.text} className="text-[13.5px] text-fg/90" />
            <div className="mt-1 flex items-center gap-2 text-[12px] text-subtle">
              <DotLine className="min-w-0">
                {m.repo ? <span className="font-mono text-[11.5px]">{m.repo}</span> : <span>Every repository</span>}
                {m.source.kind === "turn" ? (
                  <Link href={sessionHref(owner, handle, m.source.session)} className="hover:text-fg">
                    Learned in a session
                  </Link>
                ) : (
                  <span>Added by @{m.source.user}</span>
                )}
                {m.edited_by && <span>edited by @{m.edited_by}</span>}
                <span>{ago(m.updated_at, now)}</span>
              </DotLine>
              {m.private && (
                <Tag className="gap-1">
                  <Lock className="size-3.5" aria-hidden />
                  Private
                </Tag>
              )}
              {m.untrusted && (
                <span title="Kept while it read outsiders' words: turns read it as data until an admin confirms it">
                  <Tag className="gap-1">
                    <ShieldAlert className="size-3.5" aria-hidden />
                    Unconfirmed
                  </Tag>
                </span>
              )}
            </div>
            {error && <p className="mt-1 text-[12px] text-danger">{error}</p>}
          </div>
          <span className="flex shrink-0 gap-0.5 opacity-100 transition-opacity duration-150 sm:opacity-0 sm:group-focus-within:opacity-100 sm:group-hover:opacity-100">
            {m.untrusted && (
              <button type="button" disabled={busy} onClick={() => void confirmNote(false)} aria-label="Confirm" title="Confirm: turns read it as its own note" className="grid size-7 max-sm:size-9 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                <Check className="size-3.5" />
              </button>
            )}
            {m.repo && (
              <button type="button" disabled={busy} onClick={() => void confirmNote(true)} aria-label="Confirm for every repository" title="Confirm for every repository" className="grid size-7 max-sm:size-9 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                <Globe className="size-3.5" />
              </button>
            )}
            <button type="button" onClick={() => setEditing(true)} aria-label="Edit" title="Edit" className="grid size-7 max-sm:size-9 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
              <Pencil className="size-3.5" />
            </button>
            <button type="button" onClick={onForget} aria-label="Forget" title="Forget" className="grid size-7 max-sm:size-9 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-danger">
              <Trash2 className="size-3.5" />
            </button>
          </span>
        </div>
      )}
    </li>
  );
}

function AddMemory({ owner, handle, repos, repo, onAdded }: { owner: string; handle: string; repos: string[]; repo: string | null; onAdded: (m: MemoryEntry) => void }) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [where, setWhere] = useState<string>(repo ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setWhere(repo ?? ""), [repo]);
  if (!open)
    return (
      <button type="button" onClick={() => setOpen(true)} className={ghost}>
        <Plus className="size-3.5" />
        Remember something
      </button>
    );
  return (
    <form
      className="bot-arrive flex w-full flex-wrap items-center gap-2"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!text.trim()) return;
        setBusy(true);
        setError(null);
        try {
          onAdded(await viewerBots.remember(owner, handle, text.trim(), where || null));
          setText("");
          setOpen(false);
        } catch (err) {
          setError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <input autoFocus value={text} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setOpen(false)} aria-label="What it should remember" placeholder="Run `pnpm test` before pushing." className={`${field} min-w-56 flex-1`} />
      <select value={where} onChange={(e) => setWhere(e.target.value)} aria-label="For which repository" className={`${field} !w-auto font-mono text-[12px]`}>
        <option value="">Every repository</option>
        {repos.map((r) => (
          <option key={r} value={r}>
            {r}
          </option>
        ))}
      </select>
      <button type="submit" disabled={busy || !text.trim()} className={solid}>
        {busy ? <span className="shimmer">Adding…</span> : "Add"}
      </button>
      <button type="button" onClick={() => setOpen(false)} className={ghost}>
        Cancel
      </button>
      {error && <span className="w-full text-[12px] text-danger">{error}</span>}
    </form>
  );
}
