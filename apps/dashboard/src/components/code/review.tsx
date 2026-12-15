import { CircleCheck, CircleDashed, CircleX, Eye, MessageSquare, Pencil, RotateCw, Trash2, UserPlus } from "lucide-react";
import { forwardRef, Suspense, useCallback, useEffect, useState } from "react";
import { useDraft } from "@/lib/drafts";
import { Picker, type PickerOption } from "../agents/ui/picker";
import { BotChip } from "../bots/bot-chip";
import {
  codeApi,
  type Change,
  type Review,
  type ReviewRequest,
  type ReviewStatus,
  type ReviewSummary,
  type Thread,
  type Verdict,
} from "@/lib/code-api";
import {
  approvalNotes,
  canSubmit,
  codeownerRows,
  emptyPending,
  loadPending,
  reviewerName,
  reviewHeadline,
  savePending,
  selectionLabel,
  timeline,
  verdictLabel,
  type DraftComment,
  type LineSelection,
  type PendingReview,
  type Tone,
} from "@/lib/review";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { onDemand } from "../on-demand";
import { stripAiHeader } from "@/lib/ai-review";
import { viewerBots } from "@/lib/bots-api";
import { hostName } from "@/lib/hosts";
import { noteCropUrl } from "@/lib/previews-api";
import { noteWords, replyOf } from "@/lib/preview-replies";
import { btn, input, primary } from "../ui";
import { AiReviewHeader } from "./ai";
import { Markdown } from "./markdown";
import { Ago, ReviewerAvatar, ReviewerName, SuggestionView } from "./thread";

const toneCls: Record<Tone, string> = { ok: "text-ok", danger: "text-danger", accent: "text-accent", muted: "text-muted" };

// A bot's live head (its team's state and its avatar: some 20 KiB), loaded only when a bot is
// among the reviewers waited on: most changes have none.
const LiveBotAvatar = onDemand(() => import("@/components/bots/live-avatar").then((m) => m.LiveBotAvatar));

// ── data ──

/** A change's reviews, threads, review status and requests; `reload` after any change or event. */
export function useChangeReview(change: Pick<Change, "id" | "head" | "revision" | "updated_at"> | null) {
  const [reviews, setReviews] = useState<Review[] | null>(null);
  const [threads, setThreads] = useState<Thread[] | null>(null);
  const [status, setStatus] = useState<ReviewStatus | null>(null);
  const [requests, setRequests] = useState<ReviewRequest[]>([]);
  const [error, setError] = useState<string | null>(null);
  const id = change?.id;

  const reload = useCallback(async () => {
    if (!id) return;
    const [r, t, s, q] = await Promise.allSettled([
      codeApi.reviews(id),
      codeApi.threads(id),
      codeApi.reviewStatus(id),
      codeApi.reviewRequests(id),
    ]);
    if (r.status === "fulfilled") setReviews(r.value);
    if (t.status === "fulfilled") setThreads(t.value);
    if (s.status === "fulfilled") setStatus(s.value);
    if (q.status === "fulfilled") setRequests(q.value);
    const failed = [r, t].find((x) => x.status === "rejected") as PromiseRejectedResult | undefined;
    setError(failed ? (failed.reason instanceof Error ? failed.reason.message : String(failed.reason)) : null);
  }, [id]);

  useEffect(() => {
    reload();
  }, [reload, change?.head, change?.revision, change?.updated_at]);

  return { reviews, threads, status, requests, error, reload };
}

/**
 * The review being written, kept in local storage per change until it's submitted. Compare
 * `pending.revision` with the change's to tell whether its comments were written on an older one.
 */
export function usePendingReview(change: Pick<Change, "id" | "revision"> | null) {
  const [pending, setPendingRaw] = useState<PendingReview>(() => emptyPending(change?.id ?? "", change?.revision ?? 0));
  const id = change?.id;
  const revision = change?.revision ?? 0;

  useEffect(() => {
    if (!id) return;
    setPendingRaw(loadPending(localStorage, id, revision).pending);
    // Only when the change is first known: a new revision keeps what's being written.
  }, [id]); // eslint-disable-line react-hooks/exhaustive-deps

  const setPending = useCallback((next: PendingReview | ((p: PendingReview) => PendingReview)) => {
    setPendingRaw((p) => {
      const v = typeof next === "function" ? next(p) : next;
      savePending(localStorage, v);
      return v;
    });
  }, []);

  const discard = useCallback(() => {
    if (!id) return;
    const empty = emptyPending(id, revision);
    savePending(localStorage, empty);
    setPendingRaw(empty);
  }, [id, revision]);

  return { pending, setPending, discard };
}

// ── status ──

/** State, approvals, code owners and what's owed, for the dashboard card and the public aside. */
export function ReviewStatusView({
  summary,
  status,
  requests = [],
  ended,
  repo,
  onAskAgain,
  asking = null,
}: {
  summary: ReviewSummary | undefined;
  status: ReviewStatus | null;
  requests?: ReviewRequest[];
  /** Writers: ask a reviewer again about the current head (GitHub's re-request). */
  onAskAgain?: (reviewer: string, required: boolean) => void;
  /** The reviewer being asked again. */
  asking?: string | null;
  /** The change's repo: its owner's bots among the reviewers show their face and handle. */
  repo?: string;
  /** The change landed or closed: a review still pending isn't awaited any more. */
  ended?: "landed" | "closed";
}) {
  const s = status ?? summary;
  if (!s) return <p className="text-[12px] text-subtle">No review information.</p>;
  const counted = reviewHeadline({ state: s.state, approvals: status ? status.approvals.filter((a) => a.counted).length : (summary?.approvals ?? 0), required: s.required });
  const head = ended && s.state === "pending" ? { label: ended === "landed" ? "Landed without a review" : "Closed without a review", detail: counted.detail, tone: "muted" as const } : counted;
  const owners = status ? codeownerRows(status) : [];
  const pending = requests.filter((r) => r.current && r.done_at == null);
  // Asked about an older head and not about this one: their review (or its wait) is for code
  // that changed since, as GitHub greys a stale reviewer with a ↻.
  const askedNow = new Set(requests.filter((r) => r.current).map((r) => requestName(r.reviewer)));
  const older = [...new Map(requests.filter((r) => !r.current && !askedNow.has(requestName(r.reviewer))).map((r) => [requestName(r.reviewer), r])).values()];
  return (
    <div className="space-y-3 text-[13px]">
      <div>
        <p className={`flex items-center gap-1.5 ${toneCls[head.tone]}`}>
          {head.tone === "ok" ? (
            <CircleCheck className="size-3.5" />
          ) : head.tone === "danger" ? (
            <CircleX className="size-3.5" />
          ) : (
            <CircleDashed className="size-3.5" />
          )}
          {head.label}
        </p>
        <p className="mt-0.5 text-[12px] text-subtle">{head.detail}</p>
        {s.required > 0 && (
          <div className="mt-2 flex gap-1" aria-hidden>
            {Array.from({ length: Math.min(s.required, 10) }, (_, i) => (
              <span
                key={i}
                className={`h-1 flex-1 rounded-full ${i < (status ? status.approvals.filter((a) => a.counted).length : (summary?.approvals ?? 0)) ? "bg-ok" : "bg-line"}`}
              />
            ))}
          </div>
        )}
      </div>
      {status?.auto_approved && (
        <p className="text-[12px] text-muted">
          Auto-approved by <span className="font-mono text-fg">{status.auto_approved.rule}</span>
        </p>
      )}
      {owners.length > 0 && (
        <div>
          <p className="text-[11px] text-subtle">Code owners</p>
          <ul className="mt-1 space-y-1">
            {owners.map((o) => (
              <li key={o.pattern} className="flex items-start gap-2 text-[12px]">
                {o.satisfied ? (
                  <CircleCheck className="mt-0.5 size-3.5 shrink-0 text-ok" />
                ) : (
                  <CircleDashed className="mt-0.5 size-3.5 shrink-0 text-subtle" />
                )}
                <span className="min-w-0">
                  <span className="font-mono">{o.pattern}</span>{" "}
                  <span className="text-subtle">
                    {o.owners} · {o.files} file{o.files === 1 ? "" : "s"}
                  </span>
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {status && status.changes_requested.length > 0 && (
        <p className="text-[12px] text-danger">
          Changes requested by {status.changes_requested.map((r) => reviewerName(r)).join(", ")}
        </p>
      )}
      {status && status.unresolved_threads > 0 && status.rules.require_resolved_threads && (
        <p className="text-[12px] text-muted">
          {status.unresolved_threads} unresolved thread{status.unresolved_threads === 1 ? "" : "s"}
        </p>
      )}
      {(pending.length > 0 || (status?.pending.length ?? 0) > 0) && (
        <div>
          <p className="text-[11px] text-subtle">Waiting on</p>
          <ul className="mt-1 space-y-1">
            {(pending.length
              ? pending.map((r) => ({ name: requestName(r.reviewer), required: r.required, bot: botOf(r.reviewer, status) }))
              : status!.pending.map((r) => ({ name: reviewerName(r), required: true, bot: r.bot ?? null }))
            ).map((r) =>
              r.bot && repo ? (
                <li key={r.name} className="flex items-center gap-2 text-[12px]">
                  <Suspense fallback={<span className="size-4 shrink-0" />}>
                    <LiveBotAvatar owner={repo.split("/")[0]} handle={r.bot.handle} size={16} />
                  </Suspense>
                  <span className="font-medium">@{r.bot.handle}</span>
                  <BotChip />
                  {r.required && <span className="text-[10px] text-subtle">required</span>}
                </li>
              ) : (
                <li key={r.name} className="flex items-center gap-2 text-[12px]">
                  <CircleDashed className="size-3.5 shrink-0 animate-pulse text-accent motion-reduce:animate-none" />
                  <span className="font-mono">{r.name}</span>
                  {r.required && <span className="text-[10px] text-subtle">required</span>}
                </li>
              ),
            )}
          </ul>
        </div>
      )}
      {!ended && older.length > 0 && (
        <div>
          <p className="text-[11px] text-subtle">Asked about an older revision</p>
          <ul className="mt-1 space-y-1">
            {older.map((r) => {
              const name = requestName(r.reviewer);
              return (
                <li key={name} className="flex items-center gap-2 text-[12px]">
                  <CircleDashed className="size-3.5 shrink-0 text-subtle" />
                  <span className="min-w-0 flex-1 truncate font-mono text-muted">{name}</span>
                  {r.done_at != null && <span className="text-[10px] text-subtle">reviewed</span>}
                  {onAskAgain && (
                    <button
                      type="button"
                      disabled={asking !== null}
                      onClick={() => onAskAgain(name, r.required)}
                      aria-label={`Ask ${name} again about this revision`}
                      title="Ask again about the current revision"
                      className="grid size-6 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50"
                    >
                      <RotateCw className={`size-3.5 ${asking === name ? "motion-safe:animate-spin" : ""}`} />
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </div>
  );
}

/** A requested reviewer that's one of the repo owner's bots: the status names it (`Reviewer.bot`). */
function botOf(r: ReviewRequest["reviewer"], status: ReviewStatus | null): { id: string; handle: string } | null {
  if (typeof r !== "string" && r.bot) return r.bot;
  const name = typeof r === "string" ? r.replace(/^agent:/, "") : r.kind === "agent" ? r.name : null;
  if (!name) return null;
  return status?.pending.find((p) => p.bot && (p.name === name || p.bot.handle === name))?.bot ?? null;
}

const requestName = (r: ReviewRequest["reviewer"]) =>
  typeof r === "string" ? r : r.kind === "roll" ? "roll" : r.kind === "user" ? `@${reviewerName(r)}` : `${r.kind}:${reviewerName(r)}`;

/** Ask someone (or roll, or an app, or an agent) for a review. Writers only. */
export function RequestReview({ change, busy, run }: { change: Change; busy: string | null; run: (key: string, fn: () => Promise<unknown>) => Promise<unknown> }) {
  const [who, setWho] = useState<string | null>(null);
  const [required, setRequired] = useState(false);
  const reviewers = useReviewers(change.repo.split("/")[0]);
  const valid = /^(@[\w.-]+|agent:[\w.-]+|app:[\w.-]+|roll)$/.test(who?.trim() ?? "");
  return (
    <form
      className="space-y-2"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!valid) return;
        const ok = await run("request-review", () => codeApi.requestReview(change.id, who!.trim(), required));
        if (ok !== undefined) setWho(null);
      }}
    >
      <div className="flex gap-2">
        <Picker label="Reviewer" value={who} onChange={setWho} options={reviewers} custom clearable placeholder="roll, an agent, an app or @name" searchPlaceholder="Search or type @name…" className="min-w-0 flex-1" />
        <button type="submit" disabled={!valid || busy !== null} className={btn} title="Request a review">
          <UserPlus className="size-3.5" />
        </button>
      </div>
      <label className="flex items-center gap-2 text-[11px] text-subtle">
        <input type="checkbox" checked={required} onChange={(e) => setRequired(e.target.checked)} className="accent-[var(--accent)]" />
        required — blocks landing until they review this head
      </label>
    </form>
  );
}

// ── timeline ──

const verdictIcon = (v: Verdict, dim: boolean) =>
  v === "approve" ? (
    <CircleCheck className={`size-3.5 ${dim ? "text-subtle" : "text-ok"}`} />
  ) : v === "request_changes" ? (
    <CircleX className={`size-3.5 ${dim ? "text-subtle" : "text-danger"}`} />
  ) : (
    <MessageSquare className="size-3.5 text-subtle" />
  );

/** Every review, oldest first: who, what verdict, stale or dismissed, and what they wrote. */
/** The element a note on the preview's page is about, as the preview's screenshot run cropped it,
 * or the picture its reviewer took of their own tab (nothing until there's one, or for a viewer
 * who can't see the preview). */
function NoteCrop({ previewId, note }: { previewId: string; note: string }) {
  const [crop, setCrop] = useState<{ url: string; own: boolean } | null>(null);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    noteCropUrl(previewId, note).then(
      (c) => {
        url = c?.url ?? null;
        if (live) setCrop(c);
        else if (url) URL.revokeObjectURL(url);
      },
      () => {},
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [previewId, note]);
  if (!crop) return null;
  return (
    <figure className="mt-2">
      <img src={crop.url} alt={crop.own ? "Their screen when they left the note" : "The part of the preview's page the note is about"} className="max-h-56 max-w-full rounded-md border border-line" />
      {crop.own && <figcaption className="mt-0.5 text-[11px] text-subtle">Their own screen, from their browser</figcaption>}
    </figure>
  );
}

export function ReviewTimeline({
  reviews,
  status,
  threads = [],
  canDismiss,
  onDismiss,
  busy = null,
  previewId,
}: {
  reviews: Review[];
  status: ReviewStatus | null;
  threads?: Thread[];
  /** The change's preview: a note left with its page's Feedback button shows its element's picture. */
  previewId?: string;
  /** Whether the viewer may dismiss a review (writers). */
  canDismiss?: boolean;
  /** Resolves to `undefined` when it failed. */
  onDismiss?: (review: Review, reason: string) => Promise<unknown>;
  busy?: string | null;
}) {
  const [dismissing, setDismissing] = useState<string | null>(null);
  const [reason, setReason] = useState("");
  const notes = approvalNotes(status);
  const list = timeline(reviews);
  if (!list.length) return <p className="text-[12px] text-subtle">No reviews yet.</p>;
  return (
    <ol className="space-y-4">
      {list.map((r) => {
        const note = notes.get(r.id);
        const dim = r.dismissed || r.stale;
        const opened = threads.filter((t) => t.review === r.id).length;
        // A reply to a preview's note names the note by its words, linked, not by its review id.
        const reply = replyOf(r.body);
        const to = reply && noteWords(reviews.find((x) => x.id === reply.note)?.body ?? "");
        return (
          <li key={r.id} id={`review-${r.id}`} className="rise flex scroll-mt-20 gap-3">
            <ReviewerAvatar reviewer={r.reviewer} size={24} />
            <div className="min-w-0 flex-1 space-y-1.5">
              <p className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <ReviewerName reviewer={r.reviewer} source={r.source} />
                <span className="inline-flex items-center gap-1 text-[12px] text-muted">
                  {verdictIcon(r.verdict, dim)} {verdictLabel(r.verdict)}
                </span>
                <span className="font-mono text-[11px] text-subtle">rev {r.revision}</span>
                {r.stale && <span className="rounded-full border border-line px-1.5 py-px text-[10px] text-subtle">stale</span>}
                {r.dismissed && (
                  <span className="rounded-full border border-line px-1.5 py-px text-[10px] text-subtle" title={r.dismiss_reason ?? undefined}>
                    dismissed{r.dismissed_by ? ` by ${r.dismissed_by}` : ""}
                  </span>
                )}
                <Ago ts={r.created_at} />
                {r.url && (
                  <a href={r.url} target="_blank" rel="noreferrer" className="min-h-6 text-[11px] text-subtle hover:text-fg">
                    on {r.source === "roll" ? "GitHub" : hostName(r.source)}
                  </a>
                )}
              </p>
              {r.decides === false && r.verdict !== "comment" ? (
                <p className="text-[11px] text-subtle">Shown for information: reviews on {hostName(r.source)} don&apos;t count toward landing here. Approve or request changes in roll.</p>
              ) : (
                r.verdict === "approve" && note && !note.counted && !r.dismissed && <p className="text-[11px] text-subtle">Doesn&apos;t count{note.reason ? `: ${note.reason}` : ""}</p>
              )}
              {r.ai && <AiReviewHeader ai={r.ai} />}
              {reply ? (
                <>
                  <p className="text-[12px] text-muted">
                    Reply on the preview to{" "}
                    {to ? (
                      <a href={`#review-${reply.note}`} className="text-accent hover:underline">
                        &ldquo;{to}&rdquo;
                      </a>
                    ) : (
                      "a note"
                    )}
                  </p>
                  <Markdown source={reply.text} />
                </>
              ) : (
                r.body.trim() && <Markdown source={r.ai ? stripAiHeader(r.body) : r.body} />
              )}
              {previewId && r.body.startsWith("**Feedback on the preview** · ") && <NoteCrop previewId={previewId} note={r.id} />}
              {opened > 0 && (
                <p className="text-[11px] text-subtle">
                  {opened} comment{opened === 1 ? "" : "s"} in the diff
                </p>
              )}
              {r.dismissed && r.dismiss_reason && <p className="text-[11px] text-subtle">Dismissed: {r.dismiss_reason}</p>}
              {canDismiss && onDismiss && !r.dismissed && r.verdict !== "comment" &&
                (dismissing === r.id ? (
                  <form
                    className="rise flex flex-wrap items-center gap-2"
                    onSubmit={async (e) => {
                      e.preventDefault();
                      if ((await onDismiss(r, reason.trim())) === undefined) return;
                      setDismissing(null);
                      setReason("");
                    }}
                  >
                    <input
                      autoFocus
                      value={reason}
                      onChange={(e) => setReason(e.target.value)}
                      placeholder="Why (optional)"
                      className={`${input} min-w-0 flex-1 text-[12px]`}
                    />
                    <button type="submit" disabled={busy !== null} className={btn}>
                      {busy === `dismiss-${r.id}` ? <span className="shimmer">Dismissing…</span> : "Dismiss"}
                    </button>
                    <button type="button" onClick={() => setDismissing(null)} className="text-[11px] text-subtle hover:text-fg">
                      Cancel
                    </button>
                  </form>
                ) : (
                  <button type="button" onClick={() => setDismissing(r.id)} disabled={busy !== null} className="text-[11px] text-subtle transition hover:text-fg">
                    Dismiss review
                  </button>
                ))}
            </div>
          </li>
        );
      })}
    </ol>
  );
}

// ── writing ──

/** Write or preview markdown. */
function MarkdownField({
  value,
  onChange,
  placeholder,
  rows = 4,
  autoFocus,
  onSubmitKey,
  onEscape,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder: string;
  rows?: number;
  autoFocus?: boolean;
  onSubmitKey?: () => void;
  onEscape?: () => void;
}) {
  const [preview, setPreview] = useState(false);
  return (
    <div className="overflow-hidden rounded-lg border border-line bg-panel font-sans focus-within:border-line-2">
      <div className="flex items-center gap-1 border-b border-line px-1.5 py-1">
        {(["write", "preview"] as const).map((t) => (
          <button
            key={t}
            type="button"
            onClick={() => setPreview(t === "preview")}
            className={`min-h-6 inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] transition ${
              (t === "preview") === preview ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"
            }`}
          >
            {t === "write" ? <Pencil className="size-3.5" /> : <Eye className="size-3.5" />}
            {t}
          </button>
        ))}
        <span className="ml-auto pr-1 text-[10px] text-subtle">markdown</span>
      </div>
      {preview ? (
        <div className="min-h-20 px-3 py-2">
          {value.trim() ? <Markdown source={value} /> : <p className="text-[12px] text-subtle">Nothing to preview.</p>}
        </div>
      ) : (
        <textarea
          value={value}
          onChange={(e) => onChange(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && onSubmitKey) {
              e.preventDefault();
              onSubmitKey();
            } else if (e.key === "Escape" && onEscape) onEscape();
          }}
          rows={rows}
          autoFocus={autoFocus}
          placeholder={placeholder}
          className="block w-full resize-y bg-transparent px-3 py-2 text-[13px] outline-none placeholder:text-subtle"
        />
      )}
    </div>
  );
}

/**
 * The composer under a selected line or range: add the comment to the pending review, or post it
 * on its own right away. `Suggest` drops the selected lines into a ```suggestion block.
 */
export function LineComposer({
  selection,
  original,
  busy,
  hasPending,
  onAdd,
  onPostNow,
  onCancel,
}: {
  selection: LineSelection;
  original: string[] | null;
  busy: string | null;
  hasPending: boolean;
  onAdd: (body: string) => void;
  onPostNow: (body: string) => Promise<boolean>;
  onCancel: () => void;
}) {
  // What's written outlives the composer's row (context expanded, whitespace hidden, the layout
  // switched, a range extended): the tab keeps it for this page's file; adding, posting or
  // cancelling empties it.
  // By the selection's side and first line (a range extends from it): another line's comment starts empty.
  const [body, setBody] = useDraft(`line-comment:${typeof window === "undefined" ? "" : window.location.pathname}:${selection.path}:${selection.side}:${selection.start}`, () => "");
  const add = (text: string) => {
    setBody("");
    onAdd(text);
  };
  const cancel = () => {
    setBody("");
    onCancel();
  };
  const suggest = () => {
    if (!original) return;
    const block = `\`\`\`suggestion\n${original.join("\n")}\n\`\`\``;
    setBody((b) => (b.trim() ? `${b.replace(/\s+$/, "")}\n\n${block}` : block));
  };
  return (
    <div className="rise space-y-2 rounded-lg border border-line bg-panel p-3 font-sans">
      <p className="text-[11px] text-subtle">
        Comment on <span className="font-mono text-muted">{selection.path}</span> ·{" "}
        <span className="font-mono text-muted">
          {selectionLabel(selection)}
          {selection.side === "old" && " (removed)"}
        </span>
      </p>
      <MarkdownField
        value={body}
        onChange={setBody}
        placeholder="Leave a comment… (⌘↵ adds it to your review)"
        autoFocus
        onSubmitKey={() => body.trim() && add(body)}
        onEscape={cancel}
      />
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" onClick={() => add(body)} disabled={!body.trim()} className={primary}>
          {hasPending ? "Add to review" : "Start a review"}
        </button>
        <button
          type="button"
          onClick={async () => {
            if (await onPostNow(body)) setBody("");
          }}
          disabled={!body.trim() || busy !== null}
          className={btn}
        >
          {busy === "thread" ? <span className="shimmer">Posting…</span> : "Comment now"}
        </button>
        {original && selection.side === "new" && (
          <button type="button" onClick={suggest} className={btn} title="Propose replacement lines">
            Suggest
          </button>
        )}
        <button type="button" onClick={cancel} className="ml-auto text-[12px] text-subtle hover:text-fg">
          Cancel
        </button>
      </div>
    </div>
  );
}

/** A comment waiting in the pending review: edit or remove it before submitting. */
export function DraftCard({
  draft,
  original,
  onEdit,
  onRemove,
}: {
  draft: DraftComment;
  original: string[] | null;
  onEdit: (body: string) => void;
  onRemove: () => void;
}) {
  const [editing, setEditing] = useState(false);
  const [body, setBody] = useState(draft.body);
  const suggestion = /```suggestion\n([\s\S]*?)\n?```/.exec(draft.body)?.[1] ?? null;
  return (
    <div className="space-y-2 rounded-lg border border-dashed border-line-2 bg-panel p-3 font-sans">
      <p className="flex items-center gap-2 text-[11px] text-subtle">
        <span className="rounded-full border border-accent/40 px-1.5 py-px text-accent">pending</span>
        <span className="font-mono">{selectionLabel({ start: draft.start_line ?? draft.line, end: draft.line })}</span>
        <span className="ml-auto flex items-center gap-1">
          <button type="button" onClick={() => setEditing((e) => !e)} className="min-h-6 min-w-6 p-1 hover:text-fg" aria-label="Edit pending comment">
            <Pencil className="size-3.5" />
          </button>
          <button type="button" onClick={onRemove} className="min-h-6 min-w-6 p-1 hover:text-fg" aria-label="Remove pending comment">
            <Trash2 className="size-3.5" />
          </button>
        </span>
      </p>
      {editing ? (
        <div className="space-y-2">
          <MarkdownField value={body} onChange={setBody} placeholder="Comment" onSubmitKey={() => (onEdit(body), setEditing(false))} />
          <button
            type="button"
            onClick={() => {
              onEdit(body);
              setEditing(false);
            }}
            disabled={!body.trim()}
            className={btn}
          >
            Save
          </button>
        </div>
      ) : (
        <>
          <Markdown source={suggestion != null ? draft.body.replace(/```suggestion\n[\s\S]*?\n?```/, "").trim() : draft.body} />
          {suggestion != null && <SuggestionView original={original} suggestion={suggestion} />}
        </>
      )}
    </div>
  );
}

const VERDICTS: { value: Verdict; label: string; writer: boolean }[] = [
  { value: "comment", label: "Comment", writer: false },
  { value: "approve", label: "Approve", writer: true },
  { value: "request_changes", label: "Request changes", writer: true },
];

/** The review being written: verdict, summary, the pending line comments, submit or discard. */
export const ReviewComposer = forwardRef<
  HTMLButtonElement,
  {
    change: Change;
    pending: PendingReview;
    stale: boolean;
    writer: boolean;
    verdict: Verdict;
    onVerdict: (v: Verdict) => void;
    onBody: (body: string) => void;
    onJump: (draft: DraftComment) => void;
    onSubmit: () => void;
    onDiscard: () => void;
    busy: string | null;
  }
>(function ReviewComposer({ change, pending, stale, writer, verdict, onVerdict, onBody, onJump, onSubmit, onDiscard, busy }, submitRef) {
  const n = pending.comments.length;
  const ok = canSubmit(verdict, pending.body, n) && (writer || verdict === "comment");
  const label = verdict === "approve" ? `Approve rev ${change.revision}` : verdict === "request_changes" ? "Request changes" : "Submit review";
  return (
    <div id="review-composer" className="scroll-mt-36 space-y-3">
      <div className="flex rounded-lg border border-line bg-panel p-0.5" role="radiogroup" aria-label="Verdict">
        {VERDICTS.map((v) => (
          <button
            key={v.value}
            type="button"
            role="radio"
            aria-checked={v.value === verdict}
            disabled={v.writer && !writer}
            onClick={() => onVerdict(v.value)}
            title={v.writer && !writer ? "Needs write access" : undefined}
            className={`flex-1 rounded-md px-2.5 py-1 text-[12px] transition disabled:opacity-40 ${
              v.value === verdict
                ? v.value === "approve"
                  ? "bg-panel-2 text-ok"
                  : v.value === "request_changes"
                    ? "bg-panel-2 text-danger"
                    : "bg-panel-2 text-fg"
                : "text-subtle hover:text-fg"
            }`}
          >
            {v.label}
          </button>
        ))}
      </div>
      <MarkdownField
        value={pending.body}
        onChange={onBody}
        placeholder={verdict === "approve" ? "Optional: why it's good to land" : "Summary of your review (markdown)"}
        rows={4}
        onSubmitKey={() => ok && onSubmit()}
      />
      {n > 0 && (
        <div>
          <p className="text-[11px] text-subtle">
            {n} pending comment{n === 1 ? "" : "s"}
            {stale && <span className="text-accent"> · written on rev {pending.revision}; lines may have moved</span>}
          </p>
          <ul className="mt-1 space-y-0.5">
            {pending.comments.map((d) => (
              <li key={d.id}>
                <button type="button" onClick={() => onJump(d)} className="flex w-full min-w-0 items-center gap-2 text-left text-[12px] text-muted hover:text-fg">
                  <span className="shrink-0 font-mono text-[11px] text-subtle">
                    {d.path}:{selectionLabel({ start: d.start_line ?? d.line, end: d.line })}
                  </span>
                  <span className="truncate">{d.body.split("\n")[0]}</span>
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <button ref={submitRef} type="button" onClick={onSubmit} disabled={!ok || busy !== null} className={primary}>
          {busy === "review" ? <span className="shimmer">Submitting…</span> : label}
        </button>
        {(n > 0 || pending.body.trim()) && (
          <button type="button" onClick={onDiscard} disabled={busy !== null} className="text-[12px] text-subtle transition hover:text-fg">
            Discard pending review
          </button>
        )}
        <span className="ml-auto text-[11px] text-subtle">a approve · n / p threads · r reply</span>
      </div>
    </div>
  );
});

/**
 * Who a review can be asked of without typing: roll, the owner's bots, its other agents (its
 * `agent:` tokens) and its review apps. Only what the caller may list shows (a writer who doesn't manage the owner sees
 * roll and types the rest).
 */
function useReviewers(owner: string): PickerOption[] {
  const [rows, setRows] = useState<PickerOption[]>([{ id: "roll", label: "roll", hint: "roll's own review", icon: "agent" }]);
  useEffect(() => {
    let live = true;
    const roll: PickerOption = { id: "roll", label: "roll", hint: "roll's own review", icon: "agent" };
    Promise.allSettled([codeApi.tokens(owner), codeApi.reviewApps(owner), viewerBots.bots(owner)]).then(([tokens, apps, bots]) => {
      if (!live) return;
      // `agent:<handle>` naming one of the owner's bots asks the bot: it reads as a bot, face and all
      // (members list them; tokens only the owner's managers). A lead writes no code, so it reviews none.
      const allBots = (bots.status === "fulfilled" ? bots.value : null) ?? [];
      const isBot = new Set(allBots.map((b) => `agent:${b.handle}`));
      const asBots = allBots.filter((b) => !b.can_lead).map((b): PickerOption => ({ id: `agent:${b.handle}`, label: `@${b.handle}`, hint: "bot", icon: <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={16} />, group: "Bots" }));
      const agents = tokens.status === "fulfilled" ? tokens.value.filter((t) => t.name.startsWith("agent:") && !isBot.has(t.name)).map((t): PickerOption => ({ id: t.name, label: t.name.slice("agent:".length), hint: "agent", icon: "agent", group: "Agents" })) : [];
      const reviewApps = apps.status === "fulfilled" ? apps.value.map((a): PickerOption => ({ id: `app:${a.name}`, label: a.name, hint: "review app", icon: "workflow", group: "Review apps" })) : [];
      setRows([roll, ...asBots, ...agents, ...reviewApps]);
    });
    return () => {
      live = false;
    };
  }, [owner]);
  return rows;
}
