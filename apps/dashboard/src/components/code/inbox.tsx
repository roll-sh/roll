import { Bell, BellOff, Check, CircleDot, GitPullRequest, Mail, Tag } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { releaseHref } from "@/components/repo/paths";
import { codeApi, type Change, type InboxItem, type WorkItem } from "@/lib/code-api";
import { useReviewAsks } from "@/lib/home-waiting";
import { refreshInboxCount, useInboxLatest } from "@/lib/inbox-count";
import { showNotice } from "@/lib/notice";
import { CodeShell } from "./shell";
import { ago, btn, Connecting, ErrorNote } from "../ui";

const sheet = "rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";

/** How often an open inbox asks whether anything new came in. */
const LIVE_MS = 15_000;

// The comment that wrote the row, when one did: its page lands on it. A release opens its page.
const href = (i: InboxItem) =>
  i.subject.kind === "release" ? releaseHref(i.repo, i.subject.tag ?? "") : `/${i.repo}/${i.subject.kind === "work" ? "work" : "changes"}/${i.subject.number}${i.comment ? `#${i.comment}` : ""}`;

/** A row's subject as it's named: `owner/repo#12`, or a release's `owner/repo v1.0.0`. */
const label = (i: InboxItem) => (i.subject.kind === "release" ? `${i.repo} ${i.subject.tag ?? ""}` : `${i.repo}#${i.subject.number}`);

/** Why it's here, in the words a row reads. */
function why(i: InboxItem) {
  const who = i.actor.kind === "bot" ? `@${i.actor.handle || "a bot"}` : i.actor.name || i.actor.user;
  if (i.reason === "landed") return "Your pull request landed";
  if (i.reason === "closed") return "Your pull request was closed";
  if (i.reason === "failed") return "A check failed on your pull request";
  if (i.reason === "mention") return `${who} mentioned you`;
  if (i.reason === "assigned") return `${who} assigned it to you`;
  if (i.reason === "review_requested") return `${who} asked for your review`;
  if (i.reason === "reviewed") return `${who} reviewed your pull request`;
  if (i.reason === "released") return `${who} published a release you watch`;
  if (i.reason === "subscribed") return i.subject.state === "landed" ? "A pull request you subscribe to landed" : "A pull request you subscribe to was closed";
  return `${who} replied`;
}

/** The list's reason filter: one cause, or a pull request's outcomes together. */
const REASONS = [
  ["", "Any reason"],
  ["mention", "Mentions"],
  ["reply", "Replies"],
  ["assigned", "Assigned"],
  ["review_requested", "Review requests"],
  ["released", "Releases"],
  ["reviewed,landed,closed,failed", "Your pull requests"],
] as const;

/**
 * The signed-in person's inbox (GitHub's Notifications, Linear's Inbox): the pull requests waiting
 * on their review first, then every pull request and issue where they were mentioned, answered or
 * given an issue, newest first. Opening one marks it read; Done takes it away until something new
 * happens there.
 */
export function CodeInbox() {
  const asks = useReviewAsks();
  const [items, setItems] = useState<InboxItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The inbox, its done rows, or your own work across repos (GitHub's Pull requests and Issues pages).
  const [view, setView] = useState<"inbox" | "changes" | "work" | "done">("inbox");
  const done = view === "done";
  const [more, setMore] = useState(false);
  // Filters (GitHub's): only unread rows, and one kind of cause.
  const [unreadOnly, setUnreadOnly] = useState(false);
  const [reason, setReason] = useState("");
  const filters = { unread: unreadOnly && !done ? true : undefined, reason: reason || undefined };
  const PAGE = 50;
  // Read again when the tab comes back (what happened while it was away), as long as only the
  // first page is shown: an older page read further down stays as it is.
  const [fresh, setFresh] = useState(0);
  useEffect(() => {
    const back = () => document.visibilityState === "visible" && setFresh((n) => n + 1);
    document.addEventListener("visibilitychange", back);
    return () => document.removeEventListener("visibilitychange", back);
  }, []);
  // Live while it's open: the count is looked at every 15 s while the tab shows (every minute
  // elsewhere), and when its newest row moved (a new row, or a new reply on one unread already)
  // the list is read again, as coming back does.
  const latest = useInboxLatest();
  const counted = useRef(latest);
  useEffect(() => {
    if (latest > counted.current && counted.current > 0) setFresh((n) => n + 1);
    counted.current = latest;
  }, [latest]);
  useEffect(() => {
    const timer = setInterval(() => document.visibilityState === "visible" && refreshInboxCount(), LIVE_MS);
    return () => clearInterval(timer);
  }, []);

  useEffect(() => {
    // Back in the tab with an older page open: what's shown stays.
    if (fresh > 0 && (items?.length ?? 0) > PAGE) return;
    let live = true;
    if (fresh === 0) setItems(null);
    codeApi.inbox({ done, unread: unreadOnly && !done ? true : undefined, reason: reason || undefined, limit: PAGE }).then(
      (list) => live && (setItems(list), setMore(list.length === PAGE), setError(null)),
      (e) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
    // `fresh` reads again in place (no loading state); `items` is read only to know the page count.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [done, unreadOnly, reason, fresh]);

  const older = async () => {
    const last = items?.[items.length - 1];
    if (!last) return;
    try {
      const list = await codeApi.inbox({ done, ...filters, before: last.cursor, before_id: last.id, limit: PAGE });
      setItems((cur) => [...(cur ?? []), ...list]);
      setMore(list.length === PAGE);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  /** Marks rows as the server will have them, then tells it (and the sidebar's count). */
  const mark = async (kind: "read" | "done", ids?: string[]) => {
    const hit = (i: InboxItem) => !ids || ids.includes(i.id);
    setItems((cur) => cur && (kind === "done" && !done ? cur.filter((i) => !hit(i)) : cur.map((i) => (hit(i) ? { ...i, read: true } : i))));
    try {
      // Without ids: only what this page has shown (its newest row and older, under its filters),
      // never rows that came since or that the filters hide.
      const which = ids ? { ids } : { upto: items?.[0]?.cursor ?? 0, ...filters };
      await (kind === "read" ? codeApi.inboxRead(which) : codeApi.inboxDone(which));
      // Done is undone in one press (Linear's): back in the list, where it was.
      if (kind === "done" && ids && !done) {
        const gone = items?.filter((i) => ids.includes(i.id)) ?? [];
        showNotice({
          text: gone.length === 1 ? `Done: ${label(gone[0])}` : `${ids.length} done`,
          action: {
            label: "Undo",
            run: () =>
              void codeApi.inboxUndone(ids).then(
                () => (setItems((cur) => cur && [...gone, ...cur].sort((a, b) => b.cursor - a.cursor || (a.id < b.id ? 1 : -1))), refreshInboxCount()),
                (e) => setError(e instanceof Error ? e.message : String(e)),
              ),
          },
        });
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    refreshInboxCount();
  };

  /** A read row back to unread (GitHub's Mark as unread): shown at once, then told. */
  const markUnread = async (i: InboxItem) => {
    setItems((cur) => cur && cur.map((x) => (x.id === i.id ? { ...x, read: false } : x)));
    try {
      await codeApi.inboxUnread([i.id]);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    refreshInboxCount();
  };

  // Keyboard triage (GitHub's and Linear's): j/k move, o or Enter opens, e is Done, u flips
  // read and unread, m mutes. Never while typing in a field or with a dialog open.
  // The selected row by its id (a re-read puts new rows above it), none on a new view or filter.
  const [atId, setAtId] = useState<string | null>(null);
  useEffect(() => setAtId(null), [view, unreadOnly, reason]);
  const at = items?.findIndex((i) => i.id === atId) ?? -1;
  useEffect(() => {
    if (!items || (view !== "inbox" && view !== "done")) return;
    const key = (e: KeyboardEvent) => {
      const el = e.target instanceof HTMLElement ? e.target : null;
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.closest("[role=dialog]")))) return;
      const cur = at >= 0 ? items[at] : undefined;
      // Enter belongs to a focused button or link: it opens the selected row only from the page.
      const onControl = !!el?.closest("button, a, summary, [role=button], [role=menuitem], [role=tab]");
      if (e.key === "j" || e.key === "k") {
        e.preventDefault();
        const next = Math.max(0, Math.min(items.length - 1, at + (e.key === "j" ? 1 : -1)));
        setAtId(items[next]?.id ?? null);
        document.querySelector(`[data-inbox-row="${next}"]`)?.scrollIntoView({ block: "nearest" });
      } else if (cur && (e.key === "o" || (e.key === "Enter" && !onControl))) {
        e.preventDefault();
        // Its own link: marked read and opened as a click on it would.
        document.querySelector<HTMLAnchorElement>(`[data-inbox-row="${at}"] a`)?.click();
      } else if (cur && e.key === "e" && !cur.done) {
        void mark("done", [cur.id]);
      } else if (cur && e.key === "u") {
        void (cur.read ? markUnread(cur) : mark("read", [cur.id]));
      } else if (cur && e.key === "m") {
        void mute(cur);
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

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
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const unread = items?.filter((i) => !i.read).length ?? 0;
  return (
    <CodeShell crumb="Inbox">
      <div className="flex flex-wrap items-end justify-between gap-x-4 gap-y-3">
        <div className="min-w-0">
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Inbox</h1>
          <p className="mt-1 text-[13px] text-muted">
            Reviews asked of you, mentions, replies and issues given to you, across your repositories.{" "}
            <span className="text-subtle max-sm:hidden">
              <kbd className="font-mono">j</kbd>/<kbd className="font-mono">k</kbd> move, <kbd className="font-mono">o</kbd> opens, <kbd className="font-mono">e</kbd> done,{" "}
              <kbd className="font-mono">u</kbd> unread, <kbd className="font-mono">m</kbd> mute.
            </span>
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {view === "inbox" && unread > 0 && (
            <button type="button" onClick={() => void mark("read")} className={btn}>
              Mark all read
            </button>
          )}
          <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5" role="group" aria-label="Show">
            {(
              [
                ["Inbox", "inbox"],
                ["Pull requests", "changes"],
                ["Issues", "work"],
                ["Done", "done"],
              ] as const
            ).map(([label, v]) => (
              <button
                key={v}
                type="button"
                aria-pressed={view === v}
                title={v === "changes" ? "Your open pull requests, in every repo" : v === "work" ? "The open issues given to you, in every repo" : undefined}
                onClick={() => setView(v)}
                className={`h-6 rounded-md px-2 text-[11.5px] whitespace-nowrap transition-colors duration-150 ${view === v ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {view === "changes" || view === "work" ? (
        <YourWork kind={view} />
      ) : (
      <>
      <div className="mt-5 flex flex-wrap items-center gap-2 text-[12px]">
        {!done && (
          <button type="button" aria-pressed={unreadOnly} onClick={() => setUnreadOnly((u) => !u)} className={`${btn} ${unreadOnly ? "border-line-2 text-fg" : ""}`}>
            Unread only
          </button>
        )}
        <label className="flex items-center gap-1.5 text-muted">
          <span className="sr-only">Reason</span>
          <select value={reason} onChange={(e) => setReason(e.target.value)} className="h-7 rounded-lg border border-line bg-panel px-2 text-[12px] text-fg outline-none focus:border-line-2">
            {REASONS.map(([v, label]) => (
              <option key={v} value={v}>
                {label}
              </option>
            ))}
          </select>
        </label>
      </div>
      <ErrorNote error={error} />

      {!done && asks.length > 0 && (
        <section aria-label="Waiting on your review" className={`${sheet} mt-6`}>
          <h2 className="px-4 pt-3 pb-1 text-[12px] font-medium text-muted">Waiting on your review</h2>
          <ul>
            {asks.map((a) => (
              <li key={a.change}>
                <Link href={`/${a.repo}/changes/${a.number}`} className="flex items-center gap-3 px-4 py-2 transition-colors hover:bg-fg/[0.03]">
                  <GitPullRequest className="size-4 shrink-0 text-accent" strokeWidth={1.5} />
                  <span className="min-w-0 flex-1 truncate text-[13px] text-fg">
                    <span className="font-mono text-[12px] text-muted">
                      {a.repo}#{a.number}
                    </span>{" "}
                    {a.title}
                  </span>
                  {a.required && <span className="text-[11.5px] text-muted">required</span>}
                  <span className="shrink-0 text-[11.5px] text-subtle">{ago(a.requested_at)}</span>
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}

      {items === null && !error ? (
        <div className="mt-6">
          <Connecting shape="lines" rows={3} label="Loading your inbox…" />
        </div>
      ) : items && items.length === 0 ? (
        <p className="mt-10 text-center text-[13px] text-subtle">
          {unreadOnly || reason ? "Nothing matches these filters." : done ? "Nothing marked done yet." : "Nothing new. Mentions, replies and issues given to you show up here."}
        </p>
      ) : (
        items && (
          <ul className={`${sheet} mt-6 divide-y divide-line`}>
            {items.map((i, n) => {
              const Icon = i.subject.kind === "work" ? CircleDot : i.subject.kind === "release" ? Tag : GitPullRequest;
              return (
                <li key={i.id} data-inbox-row={n} aria-current={n === at || undefined} className={`group flex items-center gap-3 px-4 py-2.5 ${n === at ? "bg-fg/[0.04]" : ""}`}>
                  <i aria-hidden className={`size-1.5 shrink-0 rounded-full ${i.read ? "bg-transparent" : "bg-accent"}`} />
                  <Icon className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
                  <Link href={href(i)} onClick={() => !i.read && void mark("read", [i.id])} className="min-w-0 flex-1">
                    <span className={`block truncate text-[13px] ${i.read ? "text-muted" : "font-medium text-fg"}`}>
                      <span className="font-mono text-[12px] font-normal text-muted">
                        {label(i)}
                      </span>{" "}
                      {i.subject.title}
                    </span>
                    <span className="block truncate text-[12px] text-subtle">
                      {why(i)}
                      {!i.read && <span className="sr-only"> (unread)</span>}
                    </span>
                  </Link>
                  <span className="shrink-0 text-[11.5px] text-subtle">{ago(i.updated_at)}</span>
                  {i.read && (
                    <button
                      type="button"
                      onClick={() => void markUnread(i)}
                      aria-label={`Mark unread: ${label(i)}`}
                      title="Mark unread"
                      className="grid size-6 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg sm:opacity-0 sm:group-hover:opacity-100 sm:focus-visible:opacity-100"
                    >
                      <Mail className="size-3.5" strokeWidth={1.5} />
                    </button>
                  )}
                  {/* GitHub's Unsubscribe: muted, only a mention brings it back (a release has no mute). */}
                  {i.subject.kind === "release" ? (
                    <span aria-hidden className="size-6 shrink-0" />
                  ) : (
                    <button
                      type="button"
                      onClick={() => void mute(i)}
                      aria-pressed={i.muted}
                      aria-label={`${i.muted ? "Unmute" : "Mute"}: ${label(i)}`}
                      title={i.muted ? "Muted: only a mention of you brings it back. Unmute" : "Mute: only a mention of you brings it back"}
                      className={`grid size-6 shrink-0 place-items-center rounded-md transition-colors hover:bg-fg/[0.06] hover:text-fg ${i.muted ? "text-fg" : "text-subtle"}`}
                    >
                      {i.muted ? <BellOff className="size-3.5" strokeWidth={1.5} /> : <Bell className="size-3.5" strokeWidth={1.5} />}
                    </button>
                  )}
                  {!i.done && (
                    <button
                      type="button"
                      onClick={() => void mark("done", [i.id])}
                      aria-label={`Done: ${label(i)}`}
                      title="Done"
                      className="grid size-6 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
                    >
                      <Check className="size-3.5" strokeWidth={1.5} />
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        )
      )}
      {more && items && items.length > 0 && (
        <div className="mt-3 flex justify-center">
          <button type="button" onClick={() => void older()} className={btn}>
            Older
          </button>
        </div>
      )}
      </>
      )}
    </CodeShell>
  );
}

/** Your own open pull requests or issues across the repos you read, the most recently moved first. */
function YourWork({ kind }: { kind: "changes" | "work" }) {
  const [rows, setRows] = useState<(Change | WorkItem)[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setRows(null);
    setError(null);
    (kind === "changes" ? codeApi.myChanges() : codeApi.myWork()).then(
      (r) => live && setRows(r),
      (e) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [kind]);
  const Icon = kind === "work" ? CircleDot : GitPullRequest;
  if (error) return <ErrorNote error={error} />;
  if (rows === null)
    return (
      <div className="mt-6">
        <Connecting shape="lines" rows={3} label={kind === "work" ? "Loading your issues…" : "Loading your pull requests…"} />
      </div>
    );
  if (rows.length === 0)
    return (
      <p className="mt-10 text-center text-[13px] text-subtle">
        {kind === "work" ? "No open issue is assigned to you." : "You have no open pull request. Push a branch, and it's here."}
      </p>
    );
  return (
    <ul className={`${sheet} mt-6 divide-y divide-line`}>
      {rows.map((r) => {
        const state = "draft" in r && r.draft ? "draft" : r.state;
        return (
          <li key={r.id}>
            <Link href={`/${r.repo}/${kind === "work" ? "work" : "changes"}/${r.number}`} className="flex items-center gap-3 px-4 py-2.5 transition-colors hover:bg-fg/[0.03]">
              <Icon className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
              <span className="min-w-0 flex-1 truncate text-[13px] text-fg">
                <span className="font-mono text-[12px] text-muted">
                  {r.repo}#{r.number}
                </span>{" "}
                {r.title}
              </span>
              <span className="shrink-0 text-[11.5px] text-muted">{state}</span>
              <span className="shrink-0 text-[11.5px] text-subtle">{ago(r.updated_at)}</span>
            </Link>
          </li>
        );
      })}
    </ul>
  );
}
