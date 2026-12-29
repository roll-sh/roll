import { ChevronDown, CircleCheck, CircleDot, GitPullRequest, Inbox, KeyRound, ListFilter, Mail, type LucideIcon } from "lucide-react";
import { useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { cn } from "@/components/agents/ui/cn";
import { AppShell } from "@/components/app-shell";
import { Loaded, LoadFailed, Skeleton } from "@/components/loading";
import { btn, ErrorNote } from "@/components/ui";
import { Link } from "@/components/link";
import { codeApi, type Change, type InboxItem, type WorkItem } from "@/lib/code-api";
import { useReviewAsks, useSecretAsks, type ReviewAsk } from "@/lib/home-waiting";
import { refreshInboxCount, useInboxCount, useInboxLatest } from "@/lib/inbox-count";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useSession } from "@/lib/accounts-session";
import { land } from "@/lib/desk-switch";
import { deskName, PageOf, showOn, useDesk, useSpace, type Of } from "@/lib/desks";
import { rowHref, rowsOf, useHere, useRepoOwner, useSpaceUnread } from "@/lib/on-space";
import { useOrgs, whoseProject, type Whose as WhoseIs } from "@/lib/org-scope";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { DeskIcon } from "../desks/desk-icon";
import { Showing } from "../desks/showing";
import { OwnerMark } from "../workspace/owner-mark";
import { label, NotificationRow, ReviewRow, WorkRow } from "./inbox-rows";
import { InboxActions, InboxViews, type InboxView } from "./inbox-bar";
import { InvitationsStrip } from "./invitations";
import { useNow } from "./shared";

/** How many ids one mark names, at most (the server's). */
const IDS = 200;
/** A space's own can stand far down the list of everything: so many pages are looked through by themselves. */
const LOOK = 4;
const LIVE_MS = 15_000;
const PAGE = 50;
const heading = "flex min-h-8 items-center gap-1.5 border-b border-line bg-sheet px-4 text-[12px] font-medium tracking-[-0.01em] text-muted sm:px-5";
const list = "divide-y divide-line";
const message = (e: unknown) => e instanceof Error ? e.message : String(e);

/** The server pages by time. Only the displayed order changes: a pending review absorbs its
 * notification and keeps its unread state, actions and link. The keyboard follows this order. */
function arrange(items: InboxItem[], asks: ReviewAsk[], folded: boolean, now: number) {
  const waiting = new Set(asks.map((a) => a.change));
  const matches = new Map<string, InboxItem>();
  const days = new Map<string, InboxItem[]>();
  const midnight = new Date(now * 1000);
  const today = midnight.setHours(0, 0, 0, 0) / 1000;
  const yesterday = midnight.setDate(midnight.getDate() - 1) / 1000;
  for (const i of items) {
    if (i.subject.kind === "change" && waiting.has(i.subject.id)) {
      matches.set(i.subject.id, i);
      continue;
    }
    const day = i.updated_at >= today ? "Today" : i.updated_at >= yesterday ? "Yesterday" : "Earlier";
    const rows = days.get(day) ?? [];
    rows.push(i);
    days.set(day, rows);
  }
  const visible = folded ? [] : asks.flatMap((a) => matches.get(a.change) ?? []);
  for (const rows of days.values()) visible.push(...rows);
  return { matches, days, visible };
}

function Empty({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children: ReactNode }) {
  return (
    <div className="flex min-h-full flex-col items-center justify-center gap-1.5 px-6 pt-10 pb-20 text-center">
      <Icon aria-hidden strokeWidth={1.25} className="mb-2.5 size-9 text-subtle" />
      <h2 className="text-[16px] font-semibold tracking-[-0.03em]">{title}</h2>
      <div className="max-w-sm text-[13px] text-balance text-muted">{children}</div>
    </div>
  );
}

function LoadingRows() {
  return (
    <>
      <div className={heading}><Skeleton className="h-2.5 w-16" /></div>
      <div className={list}>
        {[58, 42, 51, 35].map((width) => (
          <div key={width} className="flex h-[60px] items-center gap-3.5 pr-5 pl-8">
            <Skeleton className="size-4 shrink-0" />
            <div className="min-w-0 flex-1 space-y-2">
              <Skeleton className="h-3" style={{ width: `${width}%` }} />
              <Skeleton className="h-2.5 w-1/4" />
            </div>
            <Skeleton className="hidden h-2.5 w-32 @2xl:block" />
            <Skeleton className="h-2.5 w-10" />
          </div>
        ))}
      </div>
    </>
  );
}

/** `here`: only the rows of the space, of all the server has. */
function useInboxPage(done: boolean, unread: boolean | undefined, reason: string | undefined, here: ((repo: string) => boolean) | null, hereUnread: number) {
  const [items, setItems] = useState<InboxItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  const total = useInboxCount();
  const count = here ? hereUnread : total;
  // Refresh only the first page in place. A filter change always starts a new list, even if a
  // previous visit loaded older pages or an "Older" request is still in flight.
  const [fresh, setFresh] = useState(0);
  const [loadingMore, setLoadingMore] = useState(false);
  const paged = useRef(false);
  const looked = useRef(0);
  const request = useRef(0);
  useEffect(() => {
    const back = () => document.visibilityState === "visible" && setFresh((n) => n + 1);
    const timer = setInterval(() => document.visibilityState === "visible" && refreshInboxCount(), LIVE_MS);
    document.addEventListener("visibilitychange", back);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, []);
  const latest = useInboxLatest();
  const counted = useRef(latest);
  useEffect(() => {
    if (latest > counted.current && (counted.current > 0 || items?.length === 0)) setFresh((n) => n + 1);
    counted.current = latest;
  }, [latest, items]);

  useEffect(() => {
    paged.current = false;
    looked.current = 0;
    setLoadingMore(false);
    setItems(null);
    setError(null);
    setMore(false);
  }, [done, unread, reason]);

  useEffect(() => {
    if (paged.current) return;
    const id = ++request.current;
    codeApi.inbox({ done, unread, reason, limit: PAGE }).then(
      (list) => {
        if (id !== request.current) return;
        setItems(list);
        setMore(list.length === PAGE);
        setError(null);
      },
      (e) => id === request.current && setError(message(e)),
    );
  }, [done, unread, reason, fresh]);

  const older = async () => {
    const last = items?.at(-1);
    if (!last || loadingMore) return;
    const id = ++request.current;
    paged.current = true;
    setLoadingMore(true);
    try {
      const list = await codeApi.inbox({ done, unread, reason, before: last.cursor, before_id: last.id, limit: PAGE });
      if (id !== request.current) return;
      setItems((cur) => [...(cur ?? []), ...list]);
      setMore(list.length === PAGE);
      setError(null);
    } catch (e) {
      if (id === request.current) setError(message(e));
    } finally {
      if (id === request.current) setLoadingMore(false);
    }
  };

  // Keep the original page boundaries even when the last visible row is read or marked done.
  // Undo can then change just that row, without inserting a copy into a different filter.
  const shown = items?.filter((i) => i.done === done && (!unread || !i.read) && (!here || here(i.repo))) ?? [];
  useEffect(() => {
    if (!here || !more || loadingMore || error || shown.length >= 8 || looked.current >= LOOK) return;
    looked.current++;
    void older();
  });
  const totalUnread = items && !done && !reason && !more ? shown.filter((i) => !i.read).length : count;
  const undo = async (item: InboxItem, page: number) => {
    try {
      await codeApi.inboxUndone([item.id]);
    } catch (e) {
      noticeFailed("Couldn’t restore the notification", e);
      return;
    }
    // Done marks read too. Undo must put an unread row back under the Unread filter.
    let read = item.read;
    if (!read) {
      try {
        await codeApi.inboxUnread([item.id]);
      } catch (e) {
        read = true;
        noticeFailed("Restored to Inbox but couldn’t mark unread", e);
      }
    }
    setItems((cur) => cur && cur.map((i) => i.id === item.id && i.done ? { ...i, done: false, read } : i));
    // A refresh while the notice was open may have dropped the row from the page.
    if (page !== request.current) setFresh((n) => n + 1);
    refreshInboxCount(true);
  };

  const mark = async (kind: "read" | "unread" | "done", item?: InboxItem) => {
    const page = request.current;
    const before = new Map((item ? [item] : shown).map((i) => [i.id, i]));
    const allUnread = !item && unread;
    setItems((cur) => cur && cur.map((i) => before.has(i.id) ? { ...i, read: kind !== "unread", done: kind === "done" || i.done } : i));
    if (allUnread && !here) setMore(false);
    try {
      if (!item) {
        // Of one space's: those alone, never what isn't shown.
        const ids = here && shown.filter((i) => !i.read).map((i) => i.id);
        for (let n = 0; ids && n < ids.length; n += IDS) await codeApi.inboxRead({ ids: ids.slice(n, n + IDS) });
        // Mark all stops at the newest cursor the server sent, even when a review moved above it.
        if (!ids) await codeApi.inboxRead({ upto: items?.[0]?.cursor ?? 0, unread, reason });
      } else if (kind === "done") {
        await codeApi.inboxDone({ ids: [item.id] });
        showNotice({ text: `Done: ${label(item)}`, action: { label: "Undo", run: () => void undo(item, page) } });
      } else if (kind === "read") {
        await codeApi.inboxRead({ ids: [item.id] });
      } else {
        await codeApi.inboxUnread([item.id]);
      }
    } catch (e) {
      setItems((cur) => cur && cur.map((i) => {
        const old = before.get(i.id);
        return old?.cursor === i.cursor ? { ...i, read: old.read, done: old.done } : i;
      }));
      if (allUnread && page === request.current) setMore(more);
      noticeFailed("Couldn’t update your inbox", e);
    }
    refreshInboxCount(true);
  };
  const toggleRead = (i: InboxItem) => mark(i.read ? "unread" : "read", i);

  /** Mute or unmute a row's pull request or issue: shown at once, said if it failed. */
  const mute = async (i: InboxItem) => {
    // A release isn't muted: its repo's releases are unwatched on their page.
    if (i.subject.kind === "release") return;
    const kind = i.subject.kind;
    const on = !i.muted;
    const flip = (to: boolean) => setItems((cur) => cur && cur.map((x) => (x.id === i.id ? { ...x, muted: to } : x)));
    flip(on);
    try {
      await codeApi.setMuted(kind, i.subject.id, on);
    } catch (e) {
      flip(!on);
      noticeFailed("Couldn’t update notifications", e);
    }
  };

  const retry = () => {
    setError(null);
    setFresh((n) => n + 1);
  };
  return { shown, ready: items !== null, error, retry, more, loadingMore, older, totalUnread, mark, mute, toggleRead };
}

export const CodeInbox = () => (
  <Showing page="inbox">
    <TheInbox />
  </Showing>
);

function TheInbox() {
  const space = useHere();
  const desk = useSpace();
  const of = useContext(PageOf)!.of;
  const rows = rowsOf(desk, "inbox", useOrgs());
  /** Another's in place of this one, or on to it where it has a row already. */
  const show = (to: Of) => {
    const next = rows.includes(to) ? rows : rows.map((x) => (x === of ? to : x));
    showOn(desk.id, "inbox", next);
    land(desk.id, rowHref("inbox", next, to));
  };
  const only = !space.whole;
  const repoOwner = useRepoOwner();
  // Whose each is, wherever several owners' stand in the list.
  const several = space.mixed;
  const whose = (repo: string) => (several ? repoOwner(repo) : undefined);
  const spaceUnread = useSpaceUnread();
  const [allAsks, allSecrets] = [useReviewAsks(), useSecretAsks()];
  const asks = only ? allAsks.filter((a) => space.repo(a.repo)) : allAsks;
  const secrets = only ? allSecrets.filter((s) => space.project(s.project)) : allSecrets;
  // One change can both ask for a review and have a notification: it's one thing waiting.
  const others = allSecrets.length - secrets.length + allAsks.filter((a) => !asks.includes(a) && !spaceUnread?.changes.has(a.change)).length + (spaceUnread?.elsewhere ?? 0);
  const [view, setView] = useState<InboxView>("inbox");
  const [folded, setFolded] = useState(false);
  const [reason, setReason] = useState("");
  const done = view === "done";
  const notifications = view !== "changes" && view !== "work";
  const unread = view === "unread";
  const filtered = unread || !!reason;
  const reviews = view === "inbox" && !reason ? asks : [];
  const yours = view === "inbox" && !reason ? secrets : [];
  const { shown, ready, error, retry, more, loadingMore, older, totalUnread, mark, mute, toggleRead } = useInboxPage(done, unread || undefined, reason || undefined, only ? space.repo : null, spaceUnread?.here ?? 0);
  const now = useNow(60_000);
  const { matches, days, visible } = arrange(shown, reviews, folded, now);

  // Keyboard triage (GitHub's and Linear's): j/k move, o or Enter opens, e is Done, u flips
  // read and unread, m mutes. Never while typing in a field or with a dialog open.
  // The selected row by its id (a re-read puts new rows above it), none on a new view or filter.
  const [atId, setAtId] = useState<string | null>(null);
  useEffect(() => setAtId(null), [view, reason]);
  const at = visible.findIndex((i) => i.id === atId);
  useEffect(() => {
    if (!notifications || !visible.length) return;
    const key = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.isComposing) return;
      const el = e.target instanceof HTMLElement ? e.target : null;
      if (el?.isContentEditable || el?.closest("input, textarea, select, [role=dialog], [role=menu], [role=listbox]")) return;
      // The trigger can still have focus while its popup is opening.
      if (document.querySelector("[data-popup-open]")) return;
      const cur = visible[at];
      // Enter belongs to a focused button or link: it opens the selected row only from the page.
      const onControl = !!el?.closest("button, a, summary, [role=button], [role=menuitem], [role=tab]");
      if (e.key === "j" || e.key === "k") {
        e.preventDefault();
        const next = Math.max(0, Math.min(visible.length - 1, at + (e.key === "j" ? 1 : -1)));
        setAtId(visible[next]?.id ?? null);
        document.querySelector(`[data-inbox-row="${next}"]`)?.scrollIntoView({ block: "nearest" });
      } else if (cur && (e.key === "o" || (e.key === "Enter" && !onControl))) {
        e.preventDefault();
        // Its own link: marked read and opened as a click on it would.
        document.querySelector<HTMLAnchorElement>(`[data-inbox-row="${at}"] a`)?.click();
      } else if (cur && e.key === "e" && !cur.done) {
        void mark("done", cur);
      } else if (cur && e.key === "u") {
        void toggleRead(cur);
      } else if (cur && e.key === "m") {
        void mute(cur);
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

  const positions = new Map(visible.map((i, index) => [i.id, index]));
  const row = (i: InboxItem, required = false) => (
    <NotificationRow
      key={i.id}
      item={i}
      index={positions.get(i.id)!}
      selected={atId === i.id}
      required={required}
      whose={whose(i.repo)}
      onRead={() => void toggleRead(i)}
      onMute={() => void mute(i)}
      onDone={() => void mark("done", i)}
    />
  );
  return (
    <AppShell
      bleed
      crumbOnPhone
      crumb={<InboxViews view={view} unread={totalUnread} onChange={setView} />}
      actions={notifications && (
        <InboxActions
          reason={reason}
          onReason={setReason}
          markAll={!done && shown.some((i) => !i.read) ? () => void mark("read") : undefined}
          shortcuts={visible.length > 0}
        />
      )}
    >
      <div key={`${view}/${reason}`} className="@container flex h-full flex-col overflow-y-auto overscroll-contain">
        <h1 className="sr-only">Inbox</h1>
        {(only || of !== "own") && <Whose only={only} others={others} onChange={(all) => show(all ? "all" : "own")} />}
        {view === "changes" || view === "work" ? (
          <YourWork kind={view} here={only ? space.repo : null} whose={whose} />
        ) : (
          <>
            <InvitationsStrip />
            {yours.length > 0 && (
              <section aria-label="Waiting for your yes" className={reviews.length > 0 ? "border-b border-line" : undefined}>
                <h2 className={heading}>Waiting for your yes</h2>
                <ul className={list}>
                  {yours.map((s) => (
                    <li key={s.key} className="transition-colors duration-150 hover:bg-fg/[0.035] motion-reduce:transition-none">
                      <Link href={s.href} className="flex min-h-14 items-center gap-2.5 py-3 pr-5 pl-6 text-[13.5px] leading-5 font-[550] tracking-[-0.013em] -outline-offset-2 @2xl:gap-3.5 @2xl:pl-8">
                        <KeyRound aria-hidden className="size-4 shrink-0 text-muted" />
                        <span className="min-w-0 flex-1">{s.text}</span>
                        {several && <ProjectOwner project={s.project} />}
                      </Link>
                    </li>
                  ))}
                </ul>
              </section>
            )}
            {reviews.length > 0 && (
              <section aria-label="Waiting on your review">
                <h2>
                  <button type="button" aria-expanded={!folded} onClick={() => setFolded((f) => !f)} className={cn(heading, "w-full hover:bg-panel hover:text-fg pointer-coarse:min-h-10")}>
                    <ChevronDown className={cn("size-3.5 transition-transform duration-150 motion-reduce:transition-none", folded && "-rotate-90")} />
                    Review requests
                    <span className="font-mono text-[11px] font-normal text-subtle">{reviews.length}</span>
                  </button>
                </h2>
                {!folded && (
                  <ul className={list}>
                    {reviews.map((a) => {
                      const match = matches.get(a.change);
                      return match ? row(match, a.required) : <ReviewRow key={a.change} ask={a} whose={whose(a.repo)} />;
                    })}
                  </ul>
                )}
              </section>
            )}
            <Loaded className="flex-1" ready={ready || error !== null} skeleton={<LoadingRows />}>
              {error && !ready ? (
                <LoadFailed className="m-5" what="Inbox" error={error} onRetry={retry} />
              ) : (
                <>
                  {error && <div className="mx-5"><ErrorNote error={error} /></div>}
                  {[...days].map(([day, rows], index) => (
                    <section key={day} className={reviews.length > 0 || yours.length > 0 || index > 0 ? "border-t border-line" : undefined}>
                      <h2 className={heading}>{day}</h2>
                      <ul className={list}>{rows.map((i) => row(i))}</ul>
                    </section>
                  ))}
                  {!shown.length && !reviews.length && !yours.length && !more && (filtered ? (
                    <Empty icon={reason ? ListFilter : Mail} title={reason ? "No matching notifications" : "No unread notifications"}>
                      <button type="button" className={cn(btn, "mt-2")} onClick={() => { if (unread) setView("inbox"); setReason(""); }}>Clear filters</button>
                    </Empty>
                  ) : done ? (
                    <Empty icon={CircleCheck} title="Nothing marked done">Notifications you mark done will appear here.</Empty>
                  ) : (
                    <Empty icon={Inbox} title="You’re all caught up">Mentions, replies and review requests will appear here.</Empty>
                  ))}
                  {more && (
                    <div className="flex justify-center border-t border-line py-4">
                      <button type="button" onClick={() => void older()} disabled={loadingMore} className={btn}>
                        {loadingMore ? "Loading…" : "Older"} <ChevronDown className="size-3.5" />
                      </button>
                    </div>
                  )}
                </>
              )}
            </Loaded>
          </>
        )}
      </div>
    </AppShell>
  );
}

/** Whose this is: the space's things alone, or everybody's of them all, with a press from one to the other. */
function Whose({ only, others, onChange }: { only: boolean; others: number; onChange: (all: boolean) => void }) {
  const desk = useDesk();
  const space = useSpace();
  const { orgs } = useOrgs();
  const name = deskName(only ? desk : space, orgs);
  return (
    <p className="flex min-h-9 shrink-0 items-center gap-2 border-b border-line px-4 py-1 text-[12.5px] text-muted sm:px-5">
      <span className="flex min-w-0 items-center gap-2">
        {only && <DeskIcon desk={desk} size={14} />}
        <span className="truncate">{only ? `Only what’s in ${name}` : "From all your spaces"}</span>
      </span>
      <button type="button" onClick={() => onChange(only)} className="-mr-1.5 ml-auto flex h-7 shrink-0 items-center gap-1.5 rounded-md px-1.5 font-medium text-soft transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg motion-reduce:transition-none pointer-coarse:h-9">
        {only ? (others ? `${others > 99 ? "99+" : others} more in your other spaces` : "Show all spaces") : `Only ${name}`}
      </button>
    </p>
  );
}

function ProjectOwner({ project }: { project: WorkspaceProject }) {
  const orgs = useOrgs();
  const session = useSession();
  const whose = whoseProject(project, { orgs: orgs.orgs, scope: null }, session.status === "signed_in" ? session.user : null);
  return whose && (
    <span className="flex shrink-0 items-center gap-1.5 text-[12px] font-normal text-subtle">
      <OwnerMark whose={whose} size={14} /> {whose.label}
    </span>
  );
}

/** Your own open pull requests or issues across repos, the most recently moved first. */
function YourWork({ kind, here, whose }: { kind: "changes" | "work"; here: ((repo: string) => boolean) | null; whose: (repo: string) => WhoseIs | undefined }) {
  const [read, setRows] = useState<(Change | WorkItem)[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let live = true;
    (kind === "changes" ? codeApi.myChanges() : codeApi.myWork()).then(
      (r) => live && setRows(r),
      (e) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [kind, retry]);
  const issues = kind === "work";
  const rows = here && read ? read.filter((r) => here(r.repo)) : read;
  return (
    <Loaded className="flex-1" ready={!!rows || !!error} skeleton={<LoadingRows />}>
      {error ? (
        <LoadFailed className="m-5" what={issues ? "Issues" : "Pull requests"} error={error} onRetry={() => { setError(null); setRetry((n) => n + 1); }} />
      ) : rows?.length ? (
        <section>
          <h2 className={heading}>{issues ? "Assigned to you" : "Opened by you"}</h2>
          <ul className={list}>
            {rows.map((r) => <WorkRow key={r.id} row={r} kind={kind} whose={whose(r.repo)} />)}
          </ul>
        </section>
      ) : issues ? (
        <Empty icon={CircleDot} title="No open issues">Open issues assigned to you will appear here.</Empty>
      ) : (
        <Empty icon={GitPullRequest} title="No open pull requests">Pull requests you open across your repositories will appear here.</Empty>
      )}
    </Loaded>
  );
}
