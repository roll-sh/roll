import { Check, ChevronDown } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { useCallback, useEffect, useRef, useState } from "react";
import { codeApi, type ChangeHistoryEvent, type ChangeRevision, type Compare } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { pickLabel, pickRevision, rebased, revisionSpan, type RevisionPick } from "@/lib/revisions";
import { useDismiss, walkArrows } from "../menu-keys";
import { ago } from "../ui";

/**
 * A pull request's revisions (GitHub's commits menu, GitLab's versions): one shows what that push
 * changed, shift-click a second for the range between them. Newest first, as they're read.
 */
export function RevisionMenu({
  revisions,
  pick,
  onPick,
  more,
}: {
  revisions: ChangeRevision[];
  pick: RevisionPick | null;
  onPick: (p: RevisionPick) => void;
  /** Reads the next hundred older revisions, while there are more. */
  more?: (() => void) | null;
}) {
  const [open, setOpen] = useState(false);
  // A range without Shift (a touch screen): each click extends the pick, the menu stays open.
  const [range, setRange] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), box, trigger);
  // Ranging is one opening's: closed, the next click picks one again.
  useEffect(() => {
    if (!open) setRange(false);
  }, [open]);
  // Only revisions whose previous one is read (the oldest of a long list's first page isn't).
  const rows = revisions.filter((r) => revisionSpan(revisions, { from: r.revision, to: r.revision }));
  const label = pick ? pickLabel(pick) : "revisions";
  return (
    <div
      ref={box}
      className="relative"
      onKeyDown={(e) => {
        // Tab leaves the menu: it closes behind it.
        if (e.key === "Tab" && open) setOpen(false);
        walkArrows(e);
      }}
    >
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
          <div className="flex items-center justify-between gap-2 px-3 py-1">
            <p className="text-[11px] text-subtle">What each push changed; shift-click for a range</p>
            <button
              type="button"
              role="menuitemcheckbox"
              aria-checked={range}
              onClick={() => setRange((r) => !r)}
              className={`inline-flex min-h-6 shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] hover:bg-fg/[0.06] ${range ? "text-accent" : "text-subtle"}`}
            >
              {range && <Check className="size-3.5" strokeWidth={1.5} />}
              Range
            </button>
          </div>
          <ul role="none" className="max-h-72 overflow-y-auto overscroll-contain">
            {rows.map((r) => {
              const on = !!pick && r.revision >= pick.from && r.revision <= pick.to;
              return (
                <li key={r.revision} role="none">
                  {/* A checkbox item: a range checks several. */}
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={on}
                    onClick={(e) => {
                      const extend = e.shiftKey || range;
                      onPick(pickRevision(pick, r.revision, extend));
                      if (extend) return;
                      setOpen(false);
                      // The item goes with the menu: the keyboard goes back to the button.
                      trigger.current?.focus();
                    }}
                    className={`flex w-full items-start gap-2 px-3 py-1.5 text-left text-[12.5px] hover:bg-fg/[0.06] ${on ? "text-fg" : "text-muted"}`}
                  >
                    <span className="mt-0.5 grid w-3.5 place-items-center">{on && <Check className="size-3.5 text-accent" strokeWidth={1.5} />}</span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate">
                        Revision {r.revision}
                        {r.revision === revisions[0]?.revision && <span className="text-subtle"> · latest</span>}
                        {/* On another base than the one before it: its diff holds what that base changed. */}
                        {rebased(revisions, r) && <span className="text-subtle" title="Its base moved: what the default branch changed is in this revision's diff"> · rebased</span>}
                      </span>
                      {/* Its head's message (GitHub's commits list). */}
                      {(r.summary || r.by) && (
                        <span className="block truncate text-[11.5px] text-subtle">
                          {r.by && `${r.by.agent ? `${r.by.name}'s agent` : r.by.name}${r.summary ? ": " : ""}`}
                          {r.summary}
                        </span>
                      )}
                    </span>
                    <span className="font-mono text-[11px] text-subtle">{shortId(r.head)}</span>
                    <span className="w-14 text-right text-[11px] text-subtle tabular-nums">{ago(r.created_at)}</span>
                  </button>
                </li>
              );
            })}
            {more && (
              <li role="none">
                <button type="button" role="menuitem" onClick={more} className="w-full px-3 py-1.5 text-left text-[12px] text-accent hover:bg-fg/[0.06]">
                  Load older revisions
                </button>
              </li>
            )}
          </ul>
        </div>
      )}
    </div>
  );
}

/** The route's page size: a full page means there may be older ones. */
const PAGE = 100;

/**
 * A change's revisions, newest first, read when it has more than one (unread: none, and the menu
 * doesn't show), and `more` to read the next hundred older while a page came back full. Another
 * change starts from none: a list is only ever its own change's.
 */
export function useRevisions(changeId: string | undefined, revision: number): { revisions: ChangeRevision[]; more: (() => void) | null } {
  const [read, setRead] = useState<{ id: string; list: ChangeRevision[]; full: boolean } | null>(null);
  useEffect(() => {
    if (!changeId || revision < 2) return setRead(null);
    let alive = true;
    codeApi.revisions(changeId).then(
      (r) => alive && setRead({ id: changeId, list: r, full: r.length >= PAGE }),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [changeId, revision]);
  const mine = read && read.id === changeId ? read : null;
  const oldest = mine?.list.at(-1)?.revision;
  // One page at a time: a second press while one is read adds nothing twice.
  const reading = useRef(false);
  const more =
    mine?.full && oldest && oldest > 1
      ? () => {
          if (reading.current) return;
          reading.current = true;
          codeApi
            .revisions(mine.id, oldest)
            .then(
              (r) =>
                setRead((cur) => {
                  if (!cur || cur.id !== mine.id) return cur;
                  const last = cur.list.at(-1)?.revision ?? Infinity;
                  return { id: cur.id, list: [...cur.list, ...r.filter((x) => x.revision < last)], full: r.length >= PAGE };
                }),
              () => {},
            )
            .finally(() => (reading.current = false));
        }
      : null;
  return { revisions: mine?.list ?? [], more };
}

/**
 * Part of a pull request's diff: what differs between two trees (since a review, or revisions
 * picked), read when both are given. By name and ids, never objects: a diff read again redraws.
 */
export function usePart(repo: string | undefined, from: string | undefined, to: string | undefined) {
  // Kept with the trees it's for: the render after a new pick never shows the last pick's.
  const key = repo && from && to ? `${repo}\0${from}..${to}` : null;
  const [read, setRead] = useState<{ key: string; diff: Compare | null; error: string | null } | null>(null);
  useEffect(() => {
    if (!key || !repo || !from || !to) return;
    let alive = true;
    codeApi.compareTrees(repo, from, to).then(
      (d) => alive && setRead({ key, diff: d, error: null }),
      (e) => alive && setRead({ key, diff: null, error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      alive = false;
    };
  }, [key, repo, from, to]);
  const mine = read && read.key === key ? read : null;
  return { diff: mine?.diff ?? null, error: mine?.error ?? null };
}

/**
 * Above a pull request's diff: All changes, Since your review (when there's a newer head than the
 * one it read) and the revisions menu, and when the picked revisions sit on different bases, that
 * the diff holds what the base changed too.
 */
export function DiffParts({
  revisions,
  more,
  pick,
  onPick,
  since,
  baseMoved,
  defaultBranch,
}: {
  revisions: ChangeRevision[];
  more?: (() => void) | null;
  pick: RevisionPick | null;
  onPick: (p: RevisionPick | null) => void;
  since?: { label: string; on: boolean; set: (on: boolean) => void };
  baseMoved: boolean;
  defaultBranch?: string;
}) {
  const menu = revisions.length > 1;
  // A pick the revisions read can't show: older ones are read first (a long list's first page),
  // and one that still can't be (`?revisions=99`) goes back to every change.
  useEffect(() => {
    if (!pick || !revisions.length || revisionSpan(revisions, pick)) return;
    const oldest = revisions.at(-1)!.revision;
    if (more && pick.from <= oldest) more();
    else onPick(null);
  }, [pick, revisions, onPick, more]);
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
            more={more}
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

/** A diff cut at the files a compare holds (the whole diff's or a part's), said under it. */
export function Truncated({ diff }: { diff: Compare | null }) {
  if (!diff?.files_truncated) return null;
  return (
    <p className="mt-3 text-[12px] text-subtle">
      {(diff.files_total - diff.files.length).toLocaleString("en-US")} more changed files aren&apos;t shown: a diff here holds the first{" "}
      {diff.files.length.toLocaleString("en-US")}. Check the change out to read them all.
    </p>
  );
}

/** The address's word for the revisions picked: `?revisions=3` or `?revisions=2-3`. */
const PARAM = "revisions";

/** The revisions an address picks, if any (a malformed or zero value picks none). */
export function readPick(search: string): RevisionPick | null {
  const m = /^(\d+)(?:-(\d+))?$/.exec(new URLSearchParams(search).get(PARAM) ?? "");
  if (!m) return null;
  const a = Number(m[1]);
  const b = m[2] ? Number(m[2]) : a;
  return a < 1 || b < 1 ? null : { from: Math.min(a, b), to: Math.max(a, b) };
}

/**
 * The revisions picked, kept in the address (`?revisions=2-3`): a view to share, kept on reload.
 * Read again for each pull request (`key`, its id) and as the address moves: a link to another
 * revision of this one shows it.
 */
export function usePick(key: string | undefined, revision?: number): [RevisionPick | null, (p: RevisionPick | null) => void, boolean] {
  const [pick, setState] = useState<RevisionPick | null>(null);
  // An address's pick until it's applied (the first render has no window on the server): the
  // whole diff shown meanwhile doesn't follow the address's line link, which is the pick's.
  const [waiting, setWaiting] = useState(() => typeof window !== "undefined" && readPick(window.location.search) !== null);
  // Read again whenever the address's query moves (a link to another revision of this same pull
  // request, Back): the router's location, which its history keeps up to date.
  const search = useLocation({ select: (l) => l.searchStr });
  useEffect(() => {
    if (!key) return;
    setState(readPick(window.location.search));
    setWaiting(false);
  }, [key, search]);
  // `keepLine`: the address's line link stays (a pick dropped as impossible, not another view chosen).
  const write = useCallback((p: RevisionPick | null, keepLine: boolean) => {
    setState(p);
    const u = new URL(window.location.href);
    if (p) u.searchParams.set(PARAM, p.from === p.to ? `${p.from}` : `${p.from}-${p.to}`);
    else u.searchParams.delete(PARAM);
    // A line link was the view it was made in: another view doesn't take it.
    if (!keepLine && u.search !== window.location.search && u.hash.startsWith("#diff-")) u.hash = "";
    // Only a new address: the same one again is a reload to the router.
    if (u.href !== window.location.href) window.history.replaceState(window.history.state, "", `${u.pathname}${u.search}${u.hash}`);
  }, []);
  const setPick = useCallback((p: RevisionPick | null) => write(p, false), [write]);
  // One revision has no other to pick (no menu reads them): an address's pick is dropped, and the
  // line link it held follows the whole diff.
  useEffect(() => {
    if (pick && revision !== undefined && revision < 2) write(null, true);
  }, [pick, revision, write]);
  return [pick, setPick, waiting];
}

/**
 * What happened to a change besides its pushes and comments (its timeline's labels, title, draft,
 * queue, closing and reopening), read again as it's updated (`updated`, its `updated_at`).
 * Unread: none (the timeline still has its pushes and reviews).
 */
export function useChangeHistory(changeId: string | undefined, updated: number | undefined): ChangeHistoryEvent[] {
  const [read, setRead] = useState<{ id: string; list: ChangeHistoryEvent[] } | null>(null);
  useEffect(() => {
    if (!changeId) return;
    let alive = true;
    // Every page of it, oldest first (a page is 200; a long-lived pull request has more).
    (async () => {
      const list: ChangeHistoryEvent[] = [];
      for (let page = 0; page < HISTORY_PAGES; page++) {
        const more = await codeApi.changeEvents(changeId, list.at(-1)?.seq);
        list.push(...more);
        if (more.length < HISTORY_PAGE) break;
      }
      return list;
    })().then(
      (list) => alive && setRead({ id: changeId, list }),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [changeId, updated]);
  return read && read.id === changeId ? read.list : NONE;
}
const NONE: ChangeHistoryEvent[] = [];
/** The API's page of a change's events, and the pages read at most (2,000 lines). */
const HISTORY_PAGE = 200;
const HISTORY_PAGES = 10;
