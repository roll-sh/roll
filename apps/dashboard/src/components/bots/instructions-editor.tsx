import { ChevronDown, RotateCcw } from "lucide-react";
import { Collapse } from "@/components/agents/animated-height";
import { useEffect, useMemo, useState } from "react";
import { useDraft, useLeaveGuard } from "@/lib/drafts";
import { ApiError } from "@/lib/code-call";
import { diffLines, type Line } from "@/lib/diff";
import { viewerBots, type Instructions, type InstructionsRevision } from "@/lib/bots-api";
import { ago } from "@/lib/time";
import { Failed, field, ghost, Rows, SavedNote, sheet, solid, Tag, useLoad } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { useNow } from "./clock";

/**
 * A bot's job description, its instructions in the API (docs/code/bots.md §7.8): the text, edited in place across the whole width
 * and saved as a new version (a save that raced someone else's says so and keeps both). Its
 * versions fold under the line that says which one this is; picking one shows what changed between
 * it and the one before, line by line, and can put it back in the editor to save again.
 */
export function InstructionsEditor({ owner, handle, onSaved }: { owner: string; handle: string; onSaved: (rev: number) => void }) {
  const cur = useLoad(() => viewerBots.instructions(owner, handle), [owner, handle]);
  if (cur.status === "loading") return <Rows n={3} />;
  if (cur.status === "absent") return <p className="text-[13px] text-muted">Its job description isn&apos;t readable on this roll yet.</p>;
  if (cur.status === "error") return <Failed what="its job description" error={cur.error} onRetry={() => void cur.reload()} />;
  return (
    <Editor
      key={cur.data.rev}
      owner={owner}
      handle={handle}
      current={cur.data}
      onSaved={(i) => {
        cur.set(i);
        onSaved(i.rev);
      }}
    />
  );
}

function Editor({ owner, handle, current, onSaved }: { owner: string; handle: string; current: Instructions; onSaved: (i: Instructions) => void }) {
  // Typed and not saved, it outlives the sheet and the tab switch (a save makes a new revision: a fresh draft).
  const [text, setText] = useDraft(`bot-instructions:${owner}/${handle}:${current.rev}`, () => current.text);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<number | null>(null);
  const [picked, setPicked] = useState<number | null>(null);
  const [versions, setVersions] = useState(false);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  const dirty = text !== current.text;
  useLeaveGuard(dirty);
  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      const i = await viewerBots.setInstructions(owner, handle, text, current.rev);
      setSavedAt(Date.now());
      onSaved(i);
    } catch (e) {
      setError(e instanceof ApiError && e.status === 409 ? "Someone saved a newer version while you were editing. Your text is still here: compare it with theirs in Versions, then save again." : errorText(e));
    } finally {
      setSaving(false);
    }
  };
  return (
    <div className="space-y-3">
      <form
        className="min-w-0 space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (dirty) void save();
        }}
      >
        <div className="flex items-center justify-between gap-3">
          <button
            type="button"
            aria-expanded={versions}
            onClick={() => setVersions((v) => !v)}
            disabled={current.revisions.length < 2}
            className="-ml-1 inline-flex min-w-0 items-center gap-1 rounded-md px-1 text-[12.5px] text-muted transition-colors duration-150 hover:text-fg disabled:hover:text-muted outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
          >
            <span className="truncate">
              Version {current.rev} · by @{current.edited_by} · {ago(current.created_at, now)}
            </span>
            {current.revisions.length > 1 && <ChevronDown aria-hidden className={`size-3.5 shrink-0 transition-transform duration-200 motion-reduce:transition-none ${versions ? "rotate-180" : ""}`} />}
          </button>
          <SavedNote at={savedAt} />
        </div>
        <Collapse open={versions}>
          <ol className={`${sheet} mb-1 divide-y divide-line overflow-hidden`} aria-label="Versions">
            {current.revisions.map((r) => (
              <li key={r.rev}>
                <button
                  type="button"
                  aria-pressed={picked === r.rev}
                  onClick={() => setPicked(picked === r.rev ? null : r.rev)}
                  className={`flex w-full items-center gap-2.5 px-3 py-2 text-left transition-colors duration-150 ${picked === r.rev ? "bg-fg/[0.05]" : "hover:bg-fg/[0.025]"}`}
                >
                  <span className="w-6 shrink-0 font-mono text-[12px] text-subtle tabular-nums">v{r.rev}</span>
                  <span className="min-w-0 flex-1 truncate text-[12.5px]">@{r.edited_by}</span>
                  {r.rev === current.rev && <Tag>Current</Tag>}
                  <span className="shrink-0 text-[11.5px] text-subtle">{ago(r.created_at, now)}</span>
                </button>
              </li>
            ))}
          </ol>
          {picked !== null && <VersionDiff key={picked} owner={owner} handle={handle} rev={picked} onRestore={(t) => setText(t)} />}
        </Collapse>
        <textarea
          aria-label="Job description"
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "s" && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              if (dirty) void save();
            }
          }}
          rows={18}
          className={`${field} min-h-[320px] w-full resize-y font-mono text-[12.5px] leading-[1.7]`}
        />
        <div className="flex flex-wrap items-center justify-between gap-3">
          <span className={`text-[12px] ${error ? "text-danger" : "text-subtle"}`}>{error ?? (dirty ? "Unsaved. The next turn reads the saved version." : "Every turn reads this version. ⌘S saves.")}</span>
          <span className="flex gap-2">
            {dirty && (
              <button type="button" onClick={() => setText(current.text)} className={ghost}>
                Discard
              </button>
            )}
            <button type="submit" disabled={!dirty || saving} className={solid}>
              {saving ? <span className="shimmer">Saving…</span> : `Save as version ${current.rev + 1}`}
            </button>
          </span>
        </div>
      </form>
    </div>
  );
}

/** What version `rev` changed from the one before, as added and removed lines. */
function VersionDiff({ owner, handle, rev, onRestore }: { owner: string; handle: string; rev: number; onRestore: (text: string) => void }) {
  const [pair, setPair] = useState<[InstructionsRevision | null, InstructionsRevision] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let on = true;
    Promise.all([rev > 1 ? viewerBots.revision(owner, handle, rev - 1) : Promise.resolve(null), viewerBots.revision(owner, handle, rev)]).then(
      ([a, b]) => on && setPair([a, b]),
      (e) => on && setError(errorText(e)),
    );
    return () => {
      on = false;
    };
  }, [owner, handle, rev]);
  // Against nothing (the first version), every line is new: "" would read as one unchanged blank line.
  const lines = useMemo((): Line[] => (!pair ? [] : pair[0]?.text ? diffLines(pair[0].text, pair[1].text) : pair[1].text.split("\n").map((text, j) => ({ kind: "add", text, old: null, new: j + 1 }))), [pair]);
  const added = lines.filter((l) => l.kind === "add").length;
  const removed = lines.filter((l) => l.kind === "del").length;
  return (
    <section className={`${sheet} bot-arrive mb-1 overflow-hidden`}>
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-2.5">
        <p className="text-[13px] font-medium">
          {rev > 1 ? `What version ${rev} changed` : "Version 1"}
          {pair && (
            <span className="ml-2 font-mono text-[12px] font-normal">
              <span className="text-ok">+{added}</span> <span className="text-danger">−{removed}</span>
            </span>
          )}
        </p>
        {pair && (
          <button type="button" onClick={() => onRestore(pair[1].text)} className={ghost}>
            <RotateCcw className="size-3.5" />
            Put version {rev} in the editor
          </button>
        )}
      </div>
      {error ? (
        <p className="px-4 py-3 text-[12.5px] text-danger">{error}</p>
      ) : !pair ? (
        <Rows n={2} className="p-4" />
      ) : (
        <div className="scroll-fade-x overflow-x-auto py-2">
          <table className="w-full border-collapse font-mono text-[12px] leading-[1.7]">
            <tbody>
              {lines.map((l, i) => (
                <tr key={i} className={l.kind === "add" ? "bg-ok/[0.08]" : l.kind === "del" ? "bg-danger/[0.08]" : ""}>
                  <td className="w-10 pr-2 text-right align-top text-subtle/70 select-none tabular-nums">{l.old ?? ""}</td>
                  <td className="w-10 pr-2 text-right align-top text-subtle/70 select-none tabular-nums">{l.new ?? ""}</td>
                  <td className={`w-4 align-top select-none ${l.kind === "add" ? "text-ok" : l.kind === "del" ? "text-danger" : "text-subtle/50"}`}>{l.kind === "add" ? "+" : l.kind === "del" ? "−" : ""}</td>
                  <td className={`pr-4 whitespace-pre-wrap ${l.kind === "ctx" ? "text-muted" : "text-fg/90"}`}>{l.text || " "}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
