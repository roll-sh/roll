import { Check, ChevronDown } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { codeApi, type ChangeRevision, type Compare } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { pickLabel, pickRevision, revisionSpan, type RevisionPick } from "@/lib/revisions";
import { useDismiss, walkArrows } from "../menu-keys";
import { ago } from "../ui";

/**
 * A pull request's revisions (GitHub's commits menu, GitLab's versions): one shows what that push
 * changed, shift-click a second for the range between them. Newest first, as they're read.
 */
export function RevisionMenu({ revisions, pick, onPick }: { revisions: ChangeRevision[]; pick: RevisionPick | null; onPick: (p: RevisionPick) => void }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), box, trigger);
  // Only revisions whose previous one is read (the oldest of a long list's first page isn't).
  const rows = revisions.filter((r) => revisionSpan(revisions, { from: r.revision, to: r.revision }));
  const label = pick ? pickLabel(pick) : "revisions";
  return (
    <div ref={box} className="relative" onKeyDown={walkArrows}>
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => setOpen((o) => !o)}
        className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 transition ${pick ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"}`}
      >
        {label[0].toUpperCase() + label.slice(1)}
        <ChevronDown className="size-3.5" strokeWidth={1.5} />
      </button>
      {open && (
        <div role="menu" aria-label="Revisions" className="pop pop-in absolute top-[calc(100%+6px)] left-0 z-30 w-80 max-w-[calc(100vw-2rem)] origin-top-left overflow-hidden rounded-xl py-1">
          <p className="px-3 py-1.5 text-[11px] text-subtle">What each push changed; shift-click for a range</p>
          <ul className="max-h-72 overflow-y-auto overscroll-contain">
            {rows.map((r) => {
              const on = !!pick && r.revision >= pick.from && r.revision <= pick.to;
              return (
                <li key={r.revision}>
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={on}
                    onClick={(e) => {
                      onPick(pickRevision(pick, r.revision, e.shiftKey));
                      if (!e.shiftKey) setOpen(false);
                    }}
                    className={`flex w-full items-center gap-2 px-3 py-1.5 text-left text-[12.5px] hover:bg-fg/[0.06] ${on ? "text-fg" : "text-muted"}`}
                  >
                    <span className="grid w-3.5 place-items-center">{on && <Check className="size-3.5 text-accent" strokeWidth={1.5} />}</span>
                    <span className="min-w-0 flex-1 truncate">
                      Revision {r.revision}
                      {r.revision === revisions[0]?.revision && <span className="text-subtle"> · latest</span>}
                    </span>
                    <span className="font-mono text-[11px] text-subtle">{shortId(r.head)}</span>
                    <span className="w-14 text-right text-[11px] text-subtle tabular-nums">{ago(r.created_at)}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </div>
  );
}

/** A change's revisions, read when it has more than one (unread: none, and the menu doesn't show). */
export function useRevisions(changeId: string | undefined, revision: number): ChangeRevision[] {
  const [revisions, setRevisions] = useState<ChangeRevision[]>([]);
  useEffect(() => {
    if (!changeId || revision < 2) return setRevisions([]);
    let alive = true;
    codeApi.revisions(changeId).then(
      (r) => alive && setRevisions(r),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [changeId, revision]);
  return revisions;
}

/**
 * Part of a pull request's diff: what differs between two trees (since a review, or revisions
 * picked), read when both are given. By name and ids, never objects: a diff read again redraws.
 */
export function usePart(repo: string | undefined, from: string | undefined, to: string | undefined) {
  const [diff, setDiff] = useState<Compare | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setDiff(null);
    setError(null);
    if (!repo || !from || !to) return;
    let alive = true;
    codeApi.compareTrees(repo, from, to).then(
      (d) => alive && setDiff(d),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo, from, to]);
  return { diff, error };
}

/**
 * Above a pull request's diff: All changes, Since your review (when there's a newer head than the
 * one it read) and the revisions menu, and when the picked revisions sit on different bases, that
 * the diff holds what the base changed too.
 */
export function DiffParts({
  revisions,
  pick,
  onPick,
  since,
  baseMoved,
  defaultBranch,
}: {
  revisions: ChangeRevision[];
  pick: RevisionPick | null;
  onPick: (p: RevisionPick | null) => void;
  since?: { label: string; on: boolean; set: (on: boolean) => void };
  baseMoved: boolean;
  defaultBranch?: string;
}) {
  const menu = revisions.length > 1;
  if (!since && !menu) return null;
  const tab = (on: boolean) => `rounded-md px-2.5 py-1 transition ${on ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"}`;
  const choose = (on: boolean) => {
    onPick(null);
    since?.set(on);
  };
  const all = !pick && !since?.on;
  return (
    <>
      <div className="mb-3 flex w-fit scroll-mt-24 flex-wrap items-center rounded-lg border border-line bg-panel p-0.5 text-[12px]" role="group" aria-label="Which changes">
        <button type="button" aria-pressed={all} onClick={() => choose(false)} className={tab(all)}>
          All changes
        </button>
        {since && (
          <button type="button" aria-pressed={!pick && since.on} onClick={() => choose(true)} className={tab(!pick && since.on)}>
            {since.label}
          </button>
        )}
        {menu && (
          <RevisionMenu
            revisions={revisions}
            pick={pick}
            onPick={(p) => {
              since?.set(false);
              onPick(p);
            }}
          />
        )}
      </div>
      {baseMoved && (
        <p className="mb-3 text-[12px] text-subtle">The base moved between these revisions: this diff holds what {defaultBranch ?? "the default branch"} changed in between too.</p>
      )}
    </>
  );
}

/** A push's "Show its changes" (the conversation's): that revision picked, and the diff brought up to it. */
export function showRevision(onPick: (p: RevisionPick) => void, revision: number) {
  onPick({ from: revision, to: revision });
  requestAnimationFrame(() => document.querySelector('[aria-label="Which changes"]')?.scrollIntoView({ block: "start", behavior: "smooth" }));
}
