import { cardHref } from "@/components/resource/address";
import { openHref } from "@/components/resource/address";
import { HorizonMark } from "@roll/brand";
import { ArrowLeft, Database, ExternalLink, GitMergeConflict, ListOrdered, MemoryStick, MessageSquare, Trash2, X } from "lucide-react";
import { usePollLoop } from "@/lib/use-poll-loop";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { changeHref } from "@/components/repo/paths";
import { Link } from "@/components/link";
import { confirmAction } from "@/components/confirm-dialog";
import { useWorkspace } from "@/lib/workspace-store";
import { codeApi, type Blocker, type Change, type ChangeState, type Compare, type Lane, type LandMethod, type LandResult, type Repo, type Status, type Verdict } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { checkRows } from "@/lib/ci";
import { ChangeChecks } from "./ci-runs";
import { canWrite, isAdmin, landSummary, landVerb } from "@/lib/queue";
import { canManageRepo } from "@/lib/code-perms";
import { CARRY_MAX_BYTES, carryDrafts, type Read, type RevisionAt } from "@/lib/draft-carry";
import { addDraft, draftFor, emptyPending, removeDraft, reviewHeadline, reviewPayload, updateDraft, type LineSelection } from "@/lib/review";
import { CodeShell } from "./shell";
import { MuteToggle } from "./mute-toggle";
import { AcceptVisual, PreviewEnvironmentView, TeardownFailed } from "./preview-environment";
import { ChangeAgent } from "./change-agent";
import { StoreInRoll } from "./store-in-roll";
import { RotateLeaked } from "./rotate-leaked";
import { ago, btn, Confirm, Connecting, EmptyPanel, ErrorNote, primary } from "../ui";
import { DiffViewer, type DiffReview, type ViewedSync } from "./diff";
import { DiffParts, showRevision, Truncated, useChangeHistory, usePart, usePick, useRevisions } from "./revisions";
import { timelineItems } from "./timeline";
import { changeEvents } from "@/lib/change-timeline";
import { pickLabel, revisionSpan } from "@/lib/revisions";
import { AiProgress, RunAiReview, useAiJobs } from "./ai";
import { CodeSearch } from "./search";
import { RequestReview } from "./request-review";
import { DraftCard, LineComposer, ReviewComposer, ReviewStatusView, ReviewTimeline, useChangeReview, usePendingReview } from "./review";
import type { ThreadActions } from "./thread";
import { repoCrumb, RepoGate, useRepo } from "./frame";
import {
  BlockerList,
  ChangeAuthor,
  ChangeStateBadge,
  ChangeStateIcon,
  CheckIcon,
  ChecksSummary,
  changeOrigin,
  OriginBadge,
  OriginLink,
  Part,
  POLL_MS,
  QueuePill,
  Segmented,
  Sheet,
  sheet,
  sortChanges,
  useAction,
  useRepoEvents,
} from "./shared";
import { RepoConversation } from "@/components/bots/comments";
import { MentionTextarea } from "@/components/bots/mention-list";
import { ReviewTextBox, type ReviewTextProps } from "./review-text";
import { usePictures } from "./use-pictures";
import { AssigneePart } from "./assignee-part";
import { ChangeCommits } from "./change-commits";
import { MilestoneField } from "./milestone-field";
import { uploading } from "@/lib/comment-pictures";
import { LinkedIssue } from "./linked-issue";
import { useReactions } from "@/components/bots/reactions";
import { EditableBody, EditableTitle, LabelsField } from "./edit-in-place";

/** A review comment's box on this page: mentions (people only: a thread's mention tells a person
 *  and summons no bot) and pictures pasted or dropped in, as the conversation's box takes them. */
function ReviewBox({ repo, inputRef, ...p }: ReviewTextProps & { repo: string }) {
  const own = useRef<HTMLTextAreaElement>(null);
  const ref = inputRef ?? own;
  const pictures = usePictures(repo, p.value, p.onValue, ref);
  return (
    <>
      <MentionTextarea {...p} inputRef={ref} repo={repo} peopleOnly onPaste={pictures.onPaste} onDrop={pictures.onDrop} onDragOver={pictures.onDragOver} />
      {(pictures.note || uploading(p.value)) && (
        <p role={pictures.note ? "alert" : "status"} className={`mt-1 text-[12px] ${pictures.note ? "text-danger" : "text-subtle"}`}>
          {pictures.note ?? "Uploading…"}
        </p>
      )}
    </>
  );
}

/** `o` without `k`. */
const omit = (o: Record<string, string>, k: string) => Object.fromEntries(Object.entries(o).filter(([key]) => key !== k));

type Filter = "active" | ChangeState | "all";

const FILTERS: { label: string; value: Filter }[] = [
  { label: "active", value: "active" },
  { label: "conflict", value: "conflict" },
  { label: "landed", value: "landed" },
  { label: "closed", value: "closed" },
  { label: "all", value: "all" },
];

export function ChangesTab({ repo, tick }: { repo: Repo; tick: number }) {
  const [changes, setChanges] = useState<Change[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState<Filter>("active");

  // Each filter asks the server for its own states: the newest 200 of every state, filtered here,
  // left an older open one out of "active".
  useEffect(() => {
    let alive = true;
    const state = filter === "all" ? undefined : filter === "active" ? "open,queued,conflict" : filter;
    codeApi.changes(repo.full_name, state).then(
      (list) => alive && (setChanges(list), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick, filter]);

  const shown = sortChanges(
    (changes ?? []).filter((c) =>
      filter === "all" ? true : filter === "active" ? ["open", "queued", "conflict"].includes(c.state) : c.state === filter,
    ),
  );

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="w-full max-w-md">
          <Segmented value={filter} options={FILTERS} onChange={setFilter} />
        </div>
        <p className="text-[12px] text-subtle">
          Push any branch but <span className="font-mono">{repo.default_branch}</span> (<span className="font-mono">roll push</span> or <span className="font-mono">git push</span>), or open a PR on GitHub.
        </p>
      </div>
      {error && <p className="text-[13px] text-danger">{error}</p>}
      {changes === null ? (
        <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading pull requests…" /></div>
      ) : shown.length === 0 ? (
        <p className={`${sheet} px-5 py-6 text-[13px] text-subtle`}>
          {filter === "active" ? "Nothing in flight — every pull request has landed or closed." : `No ${filter === "all" ? "" : `${filter} `}pull requests.`}
        </p>
      ) : (
        <ul className={`${sheet} overflow-hidden`}>
          {shown.map((c) => (
            <li key={c.id} className="rise border-b border-line last:border-0">
              <Link
                href={`/${repo.full_name}/changes/${c.number}`}
                className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 px-5 py-3 transition-colors duration-150 hover:bg-fg/[0.04] md:grid-cols-[auto_minmax(0,1fr)_auto_auto]"
              >
                <ChangeStateIcon state={c.state} />
                <div className="min-w-0">
                  <p className="flex items-center gap-2 truncate text-[13px]">
                    <span title={c.title} className="truncate">{c.title}</span>
                    {changeOrigin(c) && <OriginBadge origin={changeOrigin(c)!} />}
                  </p>
                  <p className="truncate font-mono text-[11px] text-subtle">
                    #{c.number} · <ChangeAuthor change={c} /> · {shortId(c.head)} · rev {c.revision}
                    {c.draft && " · draft"}
                    {c.state === "queued" && c.queue?.position != null && <span className="text-accent"> · queue #{c.queue.position}</span>}
                    {c.review && c.state !== "landed" && c.state !== "closed" && c.review.state !== "pending" && (
                      <span className={c.review.state === "changes_requested" ? "text-danger" : "text-ok"}> · {reviewHeadline(c.review).label.toLowerCase()}</span>
                    )}
                    {c.state === "open" && c.queue?.state === "ejected" && <span className="text-danger"> · ejected from the queue</span>}
                    {c.conflict && <span className="text-danger"> · {c.conflict.paths.length} conflicting</span>}
                  </p>
                </div>
                <span className="hidden md:block">
                  <ChecksSummary checks={c.checks} />
                </span>
                <span className="flex items-center gap-3 text-[11px] text-subtle">
                  {c.preview?.url && c.preview.state === "running" && (
                    <span className="inline-block size-1.5 rounded-full bg-ok" title="preview running" />
                  )}
                  {ago(c.updated_at)}
                </span>
              </Link>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

// --- Change detail -------------------------------------------------------------------------------

/** A change by per-repo number (or `chg_…` id, which landed events and work items carry). */
export function CodeChange({ fullName, id }: { fullName: string; id: string }) {
  const ws = useWorkspace();
  const { repo, info, offline, missing, refresh: refreshRepo } = useRepo(fullName);
  const [change, setChange] = useState<Change | null>(null);
  const [notFound, setNotFound] = useState(false);
  const [diff, setDiff] = useState<Compare | null>(null);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [landed, setLanded] = useState<LandResult | null>(null);
  const [bypassing, setBypassing] = useState(false);
  // Squash and land (GitHub's "Squash and merge"), as the writer picks it here; else as it was kept.
  const [squashPick, setSquashPick] = useState<boolean | null>(null);
  const review = useChangeReview(change);
  const ai = useAiJobs(change?.id ?? null, review.reload);
  const { pending, setPending, discard } = usePendingReview(change);
  const [selection, setSelection] = useState<LineSelection | null>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const [replying, setReplying] = useState<string | null>(null);
  // Suggestions picked to apply as one revision: thread → comment.
  const [batch, setBatch] = useState<Record<string, string>>({});
  const [verdict, setVerdict] = useState<Verdict>("comment");
  const submitRef = useRef<HTMLButtonElement>(null);
  const writer = !!repo && canWrite(info, repo);
  const reviewable = !!change && (change.state === "open" || change.state === "queued" || change.state === "conflict");

  const load = useCallback(async () => {
    try {
      setChange(await codeApi.change(fullName, id));
      setNotFound(false);
    } catch {
      setNotFound(true);
    }
  }, [fullName, id]);

  // Every POLL_MS while the tab is shown, at once when it's shown again.
  usePollLoop(load, POLL_MS);

  // Events for this repo (reviews and threads included) refetch right away instead of waiting for the poll.
  const reloadReview = review.reload;
  const reloadAi = ai.reload;
  const onEvent = useCallback(() => {
    load();
    reloadReview();
    reloadAi();
  }, [load, reloadReview, reloadAi]);
  useRepoEvents(repo?.full_name ?? null, { onOther: onEvent, rate: false });

  const refresh = useCallback(async () => {
    await Promise.all([load(), refreshRepo(), reloadReview(), reloadAi()]);
  }, [load, refreshRepo, reloadReview, reloadAi]);
  const { busy, error, run } = useAction(refresh);
  const navigate = useNavigate();

  /** `a` jumps to the composer with Approve chosen; the submit button is the confirmation. */
  const startApprove = useCallback(() => {
    setVerdict("approve");
    document.getElementById("review-composer")?.scrollIntoView({ block: "center" });
    requestAnimationFrame(() => submitRef.current?.focus());
  }, []);

  // `r` replies to the thread `n`/`p` landed on; `a` approves (writers, open changes).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      if (e.key === "r" && focused) {
        e.preventDefault();
        setReplying(focused);
      } else if (e.key === "a" && writer && reviewable) {
        e.preventDefault();
        startApprove();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [focused, writer, reviewable, startApprove]);

  const base = change?.base;
  const head = change?.head;
  // "Since your review" (GitHub's "changes since your last review"): the head this person's latest
  // review read, when the change has moved on, and what differs between it and the head now.
  const me = info?.auth.caller.kind === "owner" ? info.auth.caller.owner : null;
  const reviewed = useMemo(() => {
    const mine = (review.reviews ?? []).filter((x) => x.reviewer.kind === "user" && x.reviewer.name === me).sort((a, b) => b.revision - a.revision)[0];
    return mine && mine.head !== head ? mine : null;
  }, [review.reviews, me, head]);
  const [since, setSince] = useState(false);
  // Reactions on the threads' comments (the conversation reads its own).
  const lineReactions = useReactions("change", change?.id ?? "", info?.auth.caller.kind === "owner");
  // A revision picked (what that push changed), or a range of them: the menu beside the switch.
  const [pick, setPick, pickWaiting] = usePick(change?.id, change?.revision);
  const { revisions, more } = useRevisions(change?.id, change?.revision ?? 0);
  // A pending review written on an older revision: its line comments move to where their lines
  // are now (or are kept as outdated), as threads do, once both heads' files can be read.
  const draftsTo = change?.revision;
  const draftsRepo = repo?.full_name;
  useEffect(() => {
    if (!draftsRepo || draftsTo == null) return;
    if (!pending.comments.some((d) => !d.outdated && (d.revision ?? pending.revision) < draftsTo)) return;
    let alive = true;
    const was = pending;
    const at: RevisionAt = (n) => {
      const r = revisions.find((x) => x.revision === n);
      return r ? { head: r.head, base: r.base } : null;
    };
    // Sized before it's read (a comment on a huge file never downloads it); an error that isn't
    // "not there" stops the pass, marking nothing.
    const read: Read = async (rev, path, text) => {
      const head = await codeApi.blobHead(draftsRepo, rev, path);
      if (!head) return null;
      if (!text) return "";
      if (head.size > CARRY_MAX_BYTES) return "big";
      const b = await codeApi.blob(draftsRepo, rev, path);
      return b ? new TextDecoder().decode(b.bytes) : null;
    };
    carryDrafts(was, draftsTo, at, read).then(
      ({ pending: next, done }) => {
        if (!alive) return;
        // Comments written meanwhile wait for the next pass (this one read the drafts as they were).
        setPending((p) => (p.comments === was.comments ? { ...next, body: p.body } : p));
        // A revision the list hasn't read yet: its older page, then another pass; none left to
        // read, the comments it holds can't be placed (outdated, never sent at stale lines).
        if (!done && more) more();
        else if (!done)
          setPending((p) => ({ ...p, revision: draftsTo, comments: p.comments.map((d) => (!d.outdated && (d.revision ?? p.revision) < draftsTo && !at(d.revision ?? p.revision) ? { ...d, outdated: true } : d)) }));
      },
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [draftsRepo, draftsTo, revisions, pending.comments]); // eslint-disable-line react-hooks/exhaustive-deps
  // Another pull request (the same page, a link followed) starts on all its changes.
  const changeKey = change?.id;
  useEffect(() => setSince(false), [changeKey]);
  // By name and ids, never the objects: the repo is read again every few seconds and the reviews on
  // every event, and a diff fetched again redraws (its scroll, folds and find gone).
  const repoName = repo?.full_name;
  // Review comments mention people as the conversation's comments do (a thread's mention tells a
  // person and summons no bot: people only).
  const mentionBox = useMemo(() => (repoName ? (p: ReviewTextProps) => <ReviewBox {...p} repo={repoName} /> : null), [repoName]);
  const reviewedHead = reviewed?.head;
  // Nothing newer to compare with (reviewed again, at this head): the whole diff, and so after the next push too.
  useEffect(() => {
    if (!reviewedHead) setSince(false);
  }, [reviewedHead]);
  // The two trees a part of the diff compares: since this person's review, or the revisions picked.
  // Since your review: the base moved when the revision it read sits on another (known once read).
  const reviewedBase = reviewed ? revisions.find((r) => r.revision === reviewed.revision)?.base : undefined;
  const span = pick ? revisionSpan(revisions, pick) : since && reviewedHead && head ? { from: reviewedHead, to: head, baseMoved: !!reviewedBase && reviewedBase !== base } : null;
  const { diff: partDiff, error: partError } = usePart(repoName, span?.from, span?.to);
  // The conversation's pushes, reviews and ending, by the fields they read (the change is read again often).
  const [state, landedAs, updatedAt, endedAt, endedBy] = [change?.state, change?.landed_as ?? null, change?.updated_at ?? 0, change?.ended_at, change?.ended_by];
  const history = useChangeHistory(change?.id, change?.updated_at);
  // A signed-in person's Viewed marks on the whole diff are kept with roll (another browser has them).
  const viewedId = info?.auth.caller.kind === "owner" ? change?.id : undefined;
  const viewedSync = useMemo<ViewedSync | undefined>(
    () => (viewedId ? { read: () => codeApi.viewed(viewedId), mark: (path, print) => (print ? codeApi.markViewed(viewedId, path, print) : codeApi.unmarkViewed(viewedId, path)) } : undefined),
    [viewedId],
  );
  const events = useMemo(
    () => (state ? timelineItems(changeEvents({ state, landed_as: landedAs, updated_at: updatedAt, ended_at: endedAt, ended_by: endedBy }, revisions, review.reviews, history), repoName ?? "", (n) => showRevision(setPick, n)) : undefined),
    [state, landedAs, updatedAt, endedAt, endedBy, revisions, review.reviews, repoName, history],
  );
  // A part's threads, when it ends at the head: its files' new side only (their lines are the
  // head's), kept the same array while nothing changes (the diff re-reads what it's handed).
  const partThreads = useMemo(() => {
    const paths = new Set((partDiff?.files ?? []).map((f) => f.path));
    return (review.threads ?? []).filter((t) => t.side === "new" && paths.has(t.path));
  }, [review.threads, partDiff]);
  useEffect(() => {
    if (!repoName || !base || !head) return;
    let alive = true;
    codeApi.compare(repoName, base, head).then(
      (d) => alive && (setDiff(d), setDiffError(null)),
      (e) => alive && setDiffError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repoName, base, head]);

  const crumb = repoCrumb(fullName, <span className="font-mono">{change ? `#${change.number}` : id}</span>);

  return (
    <RepoGate id={fullName} crumb={crumb} offline={offline} missing={missing} ready={!!repo && (!!change || notFound)}>
      {() => {
        const r = repo!;
        if (!change) {
          return (
            <CodeShell crumb={crumb}>
              <EmptyPanel>
                <HorizonMark state="sleep" size={40} />
                <h2 className="text-[15px] font-medium">No pull request {id}</h2>
                <p className="max-w-md text-[13px] text-muted">It may belong to another repository, or the link is wrong.</p>
                <Link href={`/${r.full_name}/changes`} className={btn}>
                  <ArrowLeft className="size-3.5" /> All pull requests
                </Link>
              </EmptyPanel>
            </CodeShell>
          );
        }
        const c = change;
        const origin = changeOrigin(c);
        const queuePolicy = r.land_policy !== "post_merge";
        const admin = isAdmin(info);
        const signedIn = !!info && (!info.auth.required || info.auth.caller.kind === "admin" || info.auth.caller.kind === "owner");
        const actions: ThreadActions = {
          writer,
          open: reviewable,
          busy,
          reply: (t, body) => run(`reply-${t}`, () => codeApi.reply(t, body)),
          setResolved: (t, resolved) => run(`resolve-${t}`, () => (resolved ? codeApi.resolveThread(t) : codeApi.unresolveThread(t))),
          apply: (t, comment, seen) => run(`apply-${comment}`, () => codeApi.applySuggestion(t, comment, seen)),
          // One suggestion per thread: picking another of the same thread replaces it.
          batch: { picked: batch, toggle: (t, comment) => setBatch((b) => (b[t] === comment ? omit(b, t) : { ...b, [t]: comment })) },
          replying,
          onReplyDone: () => setReplying(null),
          // Their author edits and deletes their own; the repo's admins delete anyone's. roll's own
          // comments only: a host's are changed on the host.
          may: (cm) => {
            // A comment on the host too (mirrored) is changed there.
            const ours = cm.source === "roll" && !cm.mirrored;
            const own = ours && cm.author.kind === "user" && !!me && cm.author.name === me;
            return { edit: own, remove: ours && (own || canManageRepo(info, r)) };
          },
          reactions: lineReactions,
          edit: (t, cm, body) => run(`edit-${cm}`, () => codeApi.editThreadComment(t, cm, body)),
          remove: (t, cm) => run(`delete-${cm}`, () => codeApi.deleteThreadComment(t, cm)),
        };
        const diffReview: DiffReview = {
          threads: review.threads ?? [],
          actions: signedIn ? actions : undefined,
          focused,
          onFocus: setFocused,
          compose:
            signedIn && reviewable
              ? {
                  selection,
                  onSelect: setSelection,
                  pending,
                  renderComposer: (sel, original) => (
                    <LineComposer
                      selection={sel}
                      original={original}
                      busy={busy}
                      hasPending={pending.comments.length > 0}
                      onCancel={() => setSelection(null)}
                      onAdd={(body) => {
                        setPending((p) => addDraft(p.comments.length || p.body.trim() ? p : emptyPending(c.id, c.revision), { ...draftFor(sel, body), revision: c.revision }));
                        setSelection(null);
                      }}
                      onPostNow={async (body) => {
                        const out = await run("thread", () => codeApi.createThread(c.id, draftFor(sel, body)));
                        if (out === undefined) return false;
                        setSelection(null);
                        return true;
                      }}
                    />
                  ),
                  renderDraft: (d, original) => (
                    <DraftCard
                      draft={d}
                      original={original}
                      onEdit={(body) => setPending((p) => updateDraft(p, d.id, body))}
                      onRemove={() => setPending((p) => removeDraft(p, d.id))}
                    />
                  ),
                }
              : undefined,
        };
        const submitReview = async () => {
          const out = await run("review", () => codeApi.submitReview(c.id, reviewPayload(pending, verdict)));
          if (out !== undefined) {
            discard();
            setVerdict("comment");
          }
        };
        const blockers = c.blockers ?? [];
        // A secrets blocker or notice links to its key in the project that has this repo on its canvas.
        const project = ws.projects.find((p) => p.resources.some((x) => x.kind === "repo" && x.ref === r.full_name));
        const fixIn = (b: Blocker) =>
          project && b.key && b.rotate?.length ? (
            // roll can rotate it: here, as the person looking (their rights decide).
            <div className="mt-1 flex flex-wrap gap-1">
              {b.rotate.map((at) => (
                <RotateLeaked key={`${at.environment}:${at.folder}`} project={project.id} k={b.key as string} at={at} />
              ))}
            </div>
          ) : project && b.key ? (
            <Link href={cardHref(project.id, "secrets", { env: b.environments?.[0], item: `/${b.key}` })} className="mt-1 inline-block text-[12px] text-accent hover:underline">
              {b.kind === "secret_leak" ? `Rotate ${b.key} in roll secrets` : `Add ${b.key} in roll secrets`}
            </Link>
          ) : project && b.validity?.result === "live" && b.validity.rotator ? (
            // A live credential roll can rotate: where its rotation is set up (no new rotation here).
            <Link href={cardHref(project.id, "secrets", { place: "sources", item: b.validity.rotator === "aws-iam" ? "new-aws-user" : "new-github-app" })} className="mt-1 inline-block text-[12px] text-accent hover:underline">
              {b.validity.rotator === "aws-iam" ? "Rotate it: let roll secrets manage this IAM user's keys" : "Rotate it: use a GitHub App's short-lived tokens instead"}
            </Link>
          ) : null;
        // A credential roll secrets doesn't hold: a writer stores it from the change itself, never
        // from an outsider's (a fork's pull request), whose credential isn't the repo's.
        const storeIn = (b: Blocker) =>
          writer && c.trusted !== false && b.kind === "secret_unstored" && b.fingerprint ? <StoreInRoll change={c.id} notice={{ ...b, fingerprint: b.fingerprint }} onStored={() => void load()} /> : null;
        const fixes = (b: Blocker) => {
          const store = storeIn(b);
          return store ? <div className="mt-2">{store}</div> : fixIn(b);
        };
        // One into another branch than the default one is its host's to merge: roll has no land for it.
        const canLand = (c.state === "open" || c.state === "conflict") && !c.draft && !c.base_branch;
        const conflict = landed?.status === "conflict" ? landed : c.conflict;
        /** Land (post-merge), queue (merge queue) or bypass: one path, so every outcome reads the same. */
        const land = async (key: string, fn: () => Promise<LandResult>) => {
          setLanded(null);
          const out: { res: LandResult | null } = { res: null };
          await run(key, async () => {
            out.res = await fn();
            // A blocker is an answer, not a failure, but the marks should still say it didn't land. A
            // conflict has its own note below (with what to do): not said twice.
            if (out.res.status === "blocked") throw new Error(landSummary(out.res).text);
            return out.res;
          });
          setLanded(out.res);
          if (out.res?.status === "conflict" || out.res?.status === "blocked") load();
        };
        const squash = squashPick ?? c.land_method === "squash";
        // Sent only once picked here: an untouched toggle keeps what the pull request had.
        const method: LandMethod | undefined = squashPick === null ? undefined : squash ? "squash" : "rebase";
        const enqueue = (lane?: Lane) => land(lane === "urgent" ? "enqueue-urgent" : "land", () => (method ? codeApi.enqueue(c.id, lane, method) : codeApi.enqueue(c.id, lane)));

        return (
          <ReviewTextBox.Provider value={mentionBox}>
          <CodeShell
            crumb={crumb}
            actions={
              <span className="flex items-center gap-2">
                {signedIn && reviewable && (
                  <button
                    onClick={() => document.getElementById("review-composer")?.scrollIntoView({ block: "center", behavior: "smooth" })}
                    className={btn}
                    title="Go to your review"
                  >
                    <MessageSquare className="size-3.5" /> Review
                    {pending.comments.length > 0 && <span className="font-mono text-[11px] text-accent">{pending.comments.length}</span>}
                  </button>
                )}
                {/* A landed one undone by a new pull request (GitHub's Revert), opened for review. */}
                {c.state === "landed" && writer && (
                  <button
                    onClick={async () => {
                      const made = await run("revert", () => codeApi.revertChange(c.id));
                      if (made) void navigate({ href: changeHref(r.full_name, made.number) });
                    }}
                    disabled={busy !== null}
                    title="Open a pull request that undoes this one"
                    className={btn}
                  >
                    {busy === "revert" ? <span className="shimmer">Reverting…</span> : "Revert"}
                  </button>
                )}
                {c.state === "queued" && writer && (
                  <button onClick={() => run("dequeue", () => codeApi.dequeue(c.id))} disabled={busy !== null} className={btn}>
                    {busy === "dequeue" ? <span className="shimmer">Removing…</span> : "Remove from queue"}
                  </button>
                )}
                {canLand && queuePolicy && writer && (
                  <button
                    onClick={() => enqueue("urgent")}
                    disabled={busy !== null || blockers.length > 0 || c.state === "conflict"}
                    className={btn}
                    title={c.state === "conflict" ? "It conflicts: rebase it first" : "Queue it ahead of the normal lane"}
                  >
                    {busy === "enqueue-urgent" ? <span className="shimmer">Queueing…</span> : "Urgent"}
                  </button>
                )}
                {/* A writer's (the API refuses anyone else's land or queue). */}
                {/* Only where the repo allows both ways (its merge methods). */}
                {canLand && writer && (r.land_methods?.length ?? 2) > 1 && (
                  <button
                    type="button"
                    aria-pressed={squash}
                    onClick={() => setSquashPick(!squash)}
                    disabled={busy !== null}
                    title="Land it as one commit, its title and number the message"
                    className={squash ? `${btn} border-accent/50 text-fg` : btn}
                  >
                    Squash
                  </button>
                )}
                {canLand && writer && (
                  <button
                    onClick={() => (queuePolicy ? enqueue() : land("land", () => (method ? codeApi.landChange(c.id, { method }) : codeApi.landChange(c.id))))}
                    // Landing again conflicts again until a new revision is on top of the branch.
                    disabled={busy !== null || (queuePolicy && blockers.length > 0) || c.state === "conflict"}
                    title={c.state === "conflict" ? "It conflicts: rebase it first" : undefined}
                    className={primary}
                  >
                    {busy === "land" ? (
                      <span className="shimmer">{queuePolicy ? "Queueing…" : "Landing…"}</span>
                    ) : squash && !queuePolicy ? (
                      "Squash and land"
                    ) : (
                      landVerb(r.land_policy)
                    )}
                  </button>
                )}
              </span>
            }
          >
            <header className="min-w-0">
              <EditableTitle value={c.title} canEdit={writer && c.state !== "landed"} onSave={(title) => codeApi.updateChange(c.id, { title }).then(() => load())}>
                <h1 className="text-[22px] leading-tight font-semibold tracking-[-0.035em]">
                  {c.title} <span className="font-normal text-subtle">#{c.number}</span>
                </h1>
              </EditableTitle>
              {((c.labels?.length ?? 0) > 0 || (writer && c.state !== "landed")) && (
                <div className="mt-2 text-[12.5px]">
                  <LabelsField inline labels={c.labels ?? []} canEdit={writer && c.state !== "landed"} onSave={(labels) => codeApi.updateChange(c.id, { labels }).then(() => load())} />
                </div>
              )}
              <p className="mt-2.5 flex flex-wrap items-center gap-x-2 gap-y-1.5 text-[12.5px] text-muted">
                <ChangeStateBadge state={c.state} />
                {c.queue && (c.state === "queued" || c.queue.state === "ejected") && <QueuePill queue={c.queue} />}
                {c.draft && <span className="rounded-full border border-line px-2 py-0.5 text-[12px] text-subtle">draft</span>}
                <span>
                  <ChangeAuthor change={c} className="font-medium text-fg" />{" "}
                  {c.state === "landed" ? (c.bot ? "wrote this, landed on" : "landed this on") : c.state === "closed" ? "wanted to land this on" : "wants to land this on"}{" "}
                  <span className="rounded-md border border-line-2 bg-raised px-1.5 py-0.5 font-mono text-[11.5px] text-fg">{c.base_branch ?? r.default_branch}</span>
                  {c.branch && (
                    <>
                      {" "}
                      {/* A person's bot here is "@ana's bot": its branch's name isn't shown either. */}
                      from <span className="rounded-md border border-line-2 bg-raised px-1.5 py-0.5 font-mono text-[11.5px] text-fg">{c.bot?.via ? `@${c.bot.via}'s bot's branch` : c.branch}</span>
                    </>
                  )}
                </span>
                <span className="text-subtle">·</span>
                <span>opened {ago(c.created_at)}</span>
                {origin && (
                  <>
                    <span className="text-subtle">·</span>
                    <OriginLink origin={origin} />
                  </>
                )}
              </p>
            </header>

            <ErrorNote error={error} />

            {c.state === "landed" && c.landed_as && (
              <p className={`rise mt-4 px-4 py-2.5 text-[13px] text-muted ${sheet}`}>
                Landed on <span className="font-mono text-fg">{r.default_branch}</span> as{" "}
                <Link href={`/${r.full_name}/changeset/${encodeURIComponent(c.landed_as)}`} className="font-mono text-fg hover:text-accent">
                  {shortId(c.landed_as)}
                </Link>
                .
              </p>
            )}
            {landed?.status === "queued" && c.state === "queued" && (
              <p className={`rise mt-4 flex items-center gap-2 px-4 py-2.5 text-[13px] text-muted ${sheet}`}>
                <ListOrdered className="size-4 text-accent" /> {landSummary(landed).text}. It lands once its batch passes the
                queue&apos;s checks.
              </p>
            )}
            {c.state === "open" && c.queue?.state === "ejected" && c.queue.error && <EjectedNote reason={c.queue.error} output={c.queue.output ?? null} />}
            {conflict && c.state !== "landed" && <ConflictNote paths={conflict.paths} head={conflict.head} branch={r.default_branch} />}
            {!conflict && c.state === "open" && diff && (
              <BehindNote
                repo={r.full_name}
                head={c.head}
                branch={r.default_branch}
                diff={diff}
                // A writer brings it up to date here (a host's pull request on the host).
                update={writer && !c.github_pr && !c.origin ? { run: () => run("update", () => codeApi.updateBranch(c.id)), busy: busy === "update", disabled: busy !== null } : undefined}
              />
            )}
            <ChangeAgent repo={r.full_name} number={c.number} conflict={!!conflict && c.state !== "landed" && c.state !== "closed"} />

            {/* The diff and the talk about it take the room; everything that decides whether it lands is one rail. */}
            <div className="mt-6 grid items-start gap-5 lg:grid-cols-[minmax(0,1fr)_20rem] 2xl:grid-cols-[minmax(0,1fr)_23rem]">
              <div className="min-w-0 space-y-5">
                {(c.body.trim() || writer) && (
                  <section className={`${sheet} px-5 py-4`}>
                    <EditableBody
                      repo={r.full_name}
                      value={c.body}
                      canEdit={writer && c.state !== "landed"}
                      onSave={(body) => codeApi.updateChange(c.id, { body }).then(() => load())}
                      template={() => import("@/lib/repo-templates").then((m) => m.loadPullRequestTemplate(r.full_name, r.default_branch))}
                      className="text-[13.5px]"
                    />
                  </section>
                )}
                <RepoConversation repo={r} kind="change" id={c.id} events={events} />
                {Object.keys(batch).length > 0 && writer && (
                  <div role="status" className={`${sheet} flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5 text-[13px]`}>
                    <span className="min-w-0 flex-1 text-muted">
                      {Object.keys(batch).length === 1 ? "1 suggestion" : `${Object.keys(batch).length} suggestions`} in a batch, applied as one revision
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        void run("apply-batch", () => codeApi.applySuggestions(c.id, Object.entries(batch).map(([thread, comment]) => ({ thread, comment })))).then(
                          (ok) => ok && setBatch({}),
                        )
                      }
                      disabled={busy !== null}
                      className={primary}
                    >
                      {busy === "apply-batch" ? <span className="shimmer">Applying…</span> : "Apply as one revision"}
                    </button>
                    <button type="button" onClick={() => setBatch({})} disabled={busy !== null} className={btn}>
                      Clear
                    </button>
                  </div>
                )}
                {diff && <ChangeCommits repo={r.full_name} diff={diff} />}
                <section aria-label="Files">
                  {diffError ? (
                    <p className="text-[13px] text-danger">{diffError}</p>
                  ) : diff ? (
                    <>
                      <DiffParts
                        revisions={revisions}
                        more={more}
                        pick={pick}
                        onPick={setPick}
                        since={reviewed ? { label: `Since your review (rev ${reviewed.revision})`, on: since, set: setSince } : undefined}
                        baseMoved={!!span?.baseMoved}
                        defaultBranch={repo?.default_branch}
                      />
                      {span ? (
                        partError ? (
                          <p className="text-[13px] text-danger">{partError}</p>
                        ) : partDiff ? (
                          // Its own Viewed marks (a file's patch here isn't the whole diff's; a revision's
                          // none), and threads and comments only on a part that ends at the head (their
                          // lines are the head's).
                          <DiffViewer lineLinks
                            files={partDiff.files}
                            review={span.to === head ? { ...diffReview, compose: diffReview.compose && { ...diffReview.compose, newSideOnly: true }, threads: partThreads } : { threads: [] }}
                            viewedScope={pick ? `${c.id}:${span.from}..${span.to}` : `${c.id}:since`}
                            at={repo ? { repo: repo.full_name, rev: partDiff.head, base: partDiff.base } : undefined}
                          />
                        ) : (
                          <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label={pick ? `Loading ${pickLabel(pick)}…` : "Loading what changed since your review…"} /></div>
                        )
                      ) : (
                        <DiffViewer lineLinks followLinks={!pickWaiting && !pick} files={diff.files} review={diffReview} viewedScope={c.id} viewedSync={viewedSync} at={repo ? { repo: repo.full_name, rev: diff.head, base: diff.merge_base ?? diff.base } : undefined} />
                      )}
                      <Truncated diff={span ? partDiff : diff} />
                    </>
                  ) : (
                    <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading diff…" /></div>
                  )}
                  {diff && diffReview.compose && (review.threads?.length ?? 0) === 0 && pending.comments.length === 0 && (
                    <p className="mt-3 text-[11px] text-subtle">Click a line number to comment; shift-click for a range.</p>
                  )}
                </section>
                <Sheet title="Reviews" aside={review.error && <span className="text-[11px] text-danger">{review.error}</span>}>
                  <div className="space-y-6 px-5 py-4">
                    {review.reviews === null ? (
                      <div className="text-[12px] text-subtle"><Connecting shape="lines" rows={2} label="Loading reviews…" /></div>
                    ) : (
                      <ReviewTimeline
                        reviews={review.reviews}
                        status={review.status}
                        threads={review.threads ?? []}
                        previewId={c.preview?.environment?.id}
                        canDismiss={writer}
                        busy={busy}
                        onDismiss={(rv, reason) => run(`dismiss-${rv.id}`, () => codeApi.dismissReview(c.id, rv.id, reason || undefined))}
                      />
                    )}
                    {signedIn && reviewable && (
                      <div className="border-t border-line pt-5">
                        {/* A comment box reads at a column's width, however wide the diff above it is. */}
                        <div className="max-w-3xl">
                        <ReviewComposer
                          ref={submitRef}
                          change={c}
                          pending={pending}
                          stale={pending.comments.length > 0 && pending.revision !== c.revision}
                          writer={writer}
                          verdict={verdict}
                          onVerdict={setVerdict}
                          onBody={(body) => setPending((p) => ({ ...p, body }))}
                          onJump={(d) => document.getElementById(`diff-${d.path}`)?.scrollIntoView({ block: "start", behavior: "smooth" })}
                          onDrop={(d) => setPending((p) => removeDraft(p, d.id))}
                          onSubmit={submitReview}
                          onDiscard={discard}
                          busy={busy}
                        />
                        </div>
                      </div>
                    )}
                  </div>
                </Sheet>
              </div>

              {/* In view all the way down a long diff (under the page's header), scrolling on its own when taller than the window. */}
              <aside className={`${sheet} divide-y divide-line lg:sticky lg:top-14 lg:max-h-[calc(100svh-4.5rem)] lg:overflow-y-auto lg:overscroll-contain`}>
                {blockers.length > 0 && c.state !== "landed" && c.state !== "closed" && (
                  <Part title={queuePolicy ? "Before it can queue" : "Before it can land"}>
                    <BlockerList
                      blockers={blockers}
                      extra={fixes}
                      action={(kind) =>
                        !writer ? null : kind === "ready" ? (
                          <button
                            onClick={() => run("ready", () => codeApi.updateChange(c.id, { draft: false }))}
                            disabled={busy !== null}
                            className={btn}
                          >
                            {busy === "ready" ? <span className="shimmer">Saving…</span> : "Mark ready"}
                          </button>
                        ) : kind === "review" ? (
                          reviewable ? (
                            <button onClick={startApprove} className={btn}>
                              Review it
                            </button>
                          ) : null
                        ) : kind === "visual" && c.preview?.environment?.visual_review ? (
                          <AcceptVisual previewId={c.preview.environment.id} review={c.preview.environment.visual_review} onAccepted={() => void load()} />
                        ) : kind === "approve" ? (
                          <button onClick={() => run("approve", () => codeApi.approveRun(c.id))} disabled={busy !== null} className={btn}>
                            {busy === "approve" ? <span className="shimmer">Approving…</span> : `Approve running rev ${c.revision}`}
                          </button>
                        ) : null
                      }
                    />
                  </Part>
                )}
                <AssigneePart change={c} repo={r.full_name} writer={writer} me={me} onChanged={() => void load()} />
                <Part title="Milestone">
                  <MilestoneField repo={r.full_name} current={c.milestone} writer={writer} onPick={(milestone) => codeApi.updateChange(c.id, { milestone }).then(() => load())} />
                </Part>
                <ChecksPart repo={r.full_name} change={c} policy={r.land_policy} required={r.required_checks} writer={writer} onChanged={() => void load()} />
                <Part title="Review">
                  <div className="space-y-4">
                    <ReviewStatusView
                      repo={c.repo}
                      summary={c.review}
                      status={review.status}
                      requests={review.requests}
                      ended={c.state === "landed" || c.state === "closed" ? c.state : undefined}
                      asking={busy?.startsWith("ask-again:") ? busy.slice("ask-again:".length) : null}
                      onAskAgain={writer && reviewable ? (who, required) => void run(`ask-again:${who}`, () => codeApi.requestReview(c.id, who, required)) : undefined}
                    />
                    {writer && reviewable && <RequestReview change={c} busy={busy} run={run} />}
                  </div>
                </Part>
                {(ai.active || (writer && reviewable) || ai.failure) && (
                  <Part title="roll reviewer" aside={writer && reviewable && <RunAiReview change={c} active={ai.active} busy={busy} run={run} />}>
                    <div className="text-[12px]">
                      {ai.active ? (
                        <AiProgress job={ai.active} />
                      ) : ai.failure ? (
                        <p className="text-muted">
                          roll couldn&apos;t finish its last review{ai.failure.error ? `: ${ai.failure.error}` : "."}
                        </p>
                      ) : (
                        <p className="text-subtle">
                          Ask roll for a review, or reply <span className="font-mono">@roll</span> in any thread.
                        </p>
                      )}
                    </div>
                  </Part>
                )}
                {!!c.notices?.length && c.state !== "landed" && c.state !== "closed" && (
                  <Part title="Worth knowing">
                    <ul className="space-y-2 text-[12.5px] text-muted">
                      {c.notices.map((n) => (
                        <li key={n.message}>
                          {n.validity?.result === "live" && (
                            <span className="mr-2 rounded border border-danger/40 px-1.5 py-px font-mono text-[11px] text-danger">live</span>
                          )}
                          {n.message}
                          {fixIn(n) && <span className="ml-2">{fixIn(n)}</span>}
                          {storeIn(n) && <div className="mt-1.5">{storeIn(n)}</div>}
                        </li>
                      ))}
                    </ul>
                  </Part>
                )}
                <PreviewPart change={c} busy={busy} run={run} writer={writer} />
                {c.state !== "landed" && c.state !== "closed" && (
                  <Part title="Search this pull request">
                    <CodeSearch repo={r.full_name} rev={c.head} defaultBranch={r.default_branch} placeholder="Search this pull request…" />
                  </Part>
                )}
                <Part title="Details">
                  <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2 text-[12.5px]">
                    {(
                      [
                        ["Base", <span className="font-mono text-[12px]">{shortId(c.base)}</span>],
                        ["Head", <span className="font-mono text-[12px]">{shortId(c.head)}</span>],
                        ["Revision", c.revision],
                        ...(c.work_item ? [["Issue", <LinkedIssue id={c.work_item} repo={c.repo} />] as const] : []),
                        ["Opened", ago(c.created_at)],
                        ["Updated", ago(c.updated_at)],
                      ] as const
                    ).map(([k, v]) => (
                      <div key={k} className="contents">
                        <dt className="text-subtle">{k}</dt>
                        <dd className="truncate text-right">{v}</dd>
                      </div>
                    ))}
                  </dl>
                </Part>
                {/* Closed: a writer opens it again (GitHub's Reopen); a host's pull request reopens on the host. */}
                {c.state === "closed" && writer && !c.github_pr && !c.origin && (
                  <div className="px-4 py-3.5">
                    <button onClick={() => run("reopen", () => codeApi.reopenChange(c.id))} disabled={busy !== null} className={btn}>
                      {busy === "reopen" ? <span className="shimmer">Reopening…</span> : "Reopen pull request"}
                    </button>
                  </div>
                )}
                {c.state !== "landed" && c.state !== "closed" && (
                  <div className="space-y-3 px-4 py-3.5">
                    <div className="flex flex-wrap gap-2">
                      {writer && c.state === "open" && !c.draft && (
                        <button onClick={() => run("draft", () => codeApi.updateChange(c.id, { draft: true }))} disabled={busy !== null} className={btn}>
                          Mark as draft
                        </button>
                      )}
                      {/* GitHub's auto-merge, where Land lands at once (a queue's Land waits already). */}
                      {writer && !queuePolicy && c.state === "open" && !c.github_pr && !c.origin && (
                        <button
                          onClick={() => run("auto-land", () => codeApi.autoLand(c.id, !c.auto_land))}
                          disabled={busy !== null}
                          aria-pressed={!!c.auto_land}
                          title={c.auto_land ? `On (${c.auto_land.by}): it lands once nothing holds it and its checks pass` : "Land it once nothing holds it and its checks pass"}
                          className={btn}
                        >
                          {busy === "auto-land" ? <span className="shimmer">Saving…</span> : c.auto_land ? "Turn off auto-land" : "Auto-land when ready"}
                        </button>
                      )}
                      {/* A writer's (the API refuses anyone else), asked first. */}
                      {writer && (
                        <button
                          onClick={async () => {
                            if (await confirmAction(`Close #${c.number}? A writer can reopen it while its branch has no other open pull request.`, { action: "Close", danger: true })) run("close", () => codeApi.closeChange(c.id));
                          }}
                          disabled={busy !== null}
                          className={btn}
                        >
                          <X className="size-3.5" /> Close pull request
                        </button>
                      )}
                    </div>
                    {c.auto_land && c.state === "open" && (
                      <p className="text-[12px] text-muted">
                        Auto-land is on (<span className="text-fg">{c.auto_land.by}</span>): it lands once nothing holds it and its checks pass.
                      </p>
                    )}
                    {queuePolicy && admin && canLand && (
                      <div>
                        {bypassing ? (
                          <Confirm
                            word={`#${c.number}`}
                            action="Land now"
                            busy={busy === "bypass"}
                            onCancel={() => setBypassing(false)}
                            onConfirm={async () => {
                              await land("bypass", () => codeApi.landChange(c.id, { bypass: true }));
                              setBypassing(false);
                            }}
                          >
                            Lands this pull request on <span className="font-mono text-fg">{r.default_branch}</span> right away, without the
                            queue&apos;s checks. For emergencies; it&apos;s written to the audit log.
                          </Confirm>
                        ) : (
                          <button onClick={() => setBypassing(true)} className="text-[12px] text-subtle transition hover:text-fg">
                            Land past the queue…
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                )}
                <Part title="Notifications">
                  <MuteToggle kind="change" id={c.id} />
                </Part>
              </aside>
            </div>
          </CodeShell>
          </ReviewTextBox.Provider>
        );
      }}
    </RepoGate>
  );
}

function ConflictNote({ paths, head, branch }: { paths: string[]; head: string; branch: string }) {
  return (
    <div className="rise mt-4 rounded-xl border border-danger/40 bg-danger/5 px-4 py-3 text-[13px]">
      <p className="flex items-center gap-2 text-danger">
        <GitMergeConflict className="size-4" /> Didn&apos;t land: {paths.length} file{paths.length === 1 ? "" : "s"} changed on {branch}{" "}
        since this pull request&apos;s base and couldn&apos;t merge cleanly.
      </p>
      <ul className="mt-2 space-y-0.5 font-mono text-[12px] text-muted">
        {paths.map((p) => (
          <li key={p}>{p}</li>
        ))}
      </ul>
      <p className="mt-2 text-[12px] text-subtle">
        Rebase the branch onto <span className="font-mono">{branch}</span> (<span className="font-mono">{shortId(head)}</span>):{" "}
        <span className="font-mono text-muted">git fetch &amp;&amp; git rebase origin/{branch}</span>, resolve the conflicts and push it again. The new
        revision can land.
      </p>
    </div>
  );
}

/**
 * Before landing (GitHub's "This branch is out-of-date"): how far the default branch has moved on
 * since this pull request left it, and the files both changed, where landing may conflict (roll
 * merges each file three ways: lines apart still merge).
 */
function BehindNote({
  repo,
  head,
  branch,
  diff,
  update,
}: {
  repo: string;
  head: string;
  branch: string;
  diff: Compare;
  /** Update branch (GitHub's, with rebase): replayed on the default branch as the next revision. */
  update?: { run: () => void; busy: boolean; disabled: boolean };
}) {
  const [moved, setMoved] = useState<Compare | null>(null);
  useEffect(() => {
    setMoved(null);
    let alive = true;
    // What the default branch changed since the two parted: its side, from the pull request's head
    // (the pull request's own base is where it left the branch, never behind it: its count is there).
    codeApi.compare(repo, head, branch).then(
      (m) => alive && setMoved(m),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [repo, head, branch]);
  if (!moved || moved.changesets.length === 0) return null;
  const mine = new Set(diff.files.map((f) => f.path));
  const both = moved.files.filter((f) => mine.has(f.path)).map((f) => f.path);
  const count = moved.changesets.length;
  const behind: number | null = moved.changesets_truncated ? null : count;
  return (
    <div className="rise mt-4 rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
      <p className="flex items-center gap-2 text-muted">
        <GitMergeConflict className="size-4 text-subtle" />
        <span>
          <span className="font-mono text-fg">{branch}</span> has {count.toLocaleString("en-US")}
          {behind === null ? " or more" : ""} newer changeset{count === 1 ? "" : "s"}
          {both.length ? (
            <>
              ; both changed {both.length} file{both.length === 1 ? "" : "s"}, where landing may conflict (lines apart still merge).
            </>
          ) : moved.files_truncated || diff.files_truncated ? (
            "."
          ) : (
            <>, none in this pull request&apos;s files.</>
          )}
        </span>
      </p>
      {both.length > 0 && (
        <ul className="mt-2 space-y-0.5 font-mono text-[12px] text-muted">
          {both.slice(0, 20).map((p) => (
            <li key={p}>{p}</li>
          ))}
          {both.length > 20 && <li className="font-sans text-subtle">and {both.length - 20} more</li>}
        </ul>
      )}
      {update && (
        <div className="mt-3 flex flex-wrap items-center gap-3">
          <button type="button" onClick={update.run} disabled={update.disabled} className={btn}>
            {update.busy ? <span className="shimmer">Updating…</span> : "Update branch"}
          </button>
          <span className="text-[12px] text-subtle">replays it on {branch} as its next revision (pull with --rebase after)</span>
        </div>
      )}
    </div>
  );
}

/** Why the queue ejected it, then the failing checks' output. */
function EjectedNote({ reason, output }: { reason: string; output: string | null }) {
  const first = reason.trim();
  const tail = output?.trim();
  return (
    <div className="rise mt-4 rounded-xl border border-danger/40 bg-danger/5 px-4 py-3 text-[13px]">
      <p className="flex items-center gap-2 text-danger">
        <ListOrdered className="size-4" /> Ejected from the merge queue: {first}
      </p>
      {tail && (
        <pre className="mt-2 max-h-64 overflow-auto font-mono text-[11px] leading-5 whitespace-pre-wrap text-muted">{tail}</pre>
      )}
      <p className="mt-2 text-[12px] text-subtle">Revise it, then add it to the queue again.</p>
    </div>
  );
}

function ChecksPart({
  repo,
  change,
  policy,
  required,
  writer,
  onChanged,
}: {
  repo: string;
  change: Change;
  policy: Repo["land_policy"];
  required: string[];
  writer: boolean;
  onChanged: () => void;
}) {
  // Commit statuses posted for the head (external CI): they're checks already; this adds who posted them.
  const [statuses, setStatuses] = useState<Status[] | null>(null);
  // Refetch when a check moves (a status arrives as one), not on every poll.
  const checksKey = change.checks.map((c) => `${c.name}:${c.status}`).join(",");
  useEffect(() => {
    let alive = true;
    codeApi.statuses(repo, change.head).then(
      (c) => alive && setStatuses(c.statuses),
      () => alive && setStatuses(null),
    );
    return () => {
      alive = false;
    };
  }, [repo, change.head, checksKey]);
  const rows = checkRows(change.checks, statuses);
  const names = new Set(rows.map((c) => c.name));
  const gated = policy !== "post_merge";
  const missing = gated ? required.filter((r) => !names.has(r)) : [];
  return (
    <Part title="Checks" aside={<ChecksSummary checks={change.checks} />}>
      {rows.length === 0 && missing.length === 0 ? (
        <>
          <p className="text-[12px] text-subtle">
            {policy === "post_merge"
              ? "Post-merge: checks run on main after landing."
              : "No checks reported yet. roll.toml checks run automatically; external CI posts commit statuses."}
          </p>
          {/* What roll can say without one: its risk, its preview against main's, a second look. */}
          <ChangeChecks change={change} rows={rows} writer={writer} onChanged={onChanged} />
        </>
      ) : (
        <div className="-my-1">
          <ChangeChecks change={change} rows={rows} required={required} gated={gated} writer={writer} onChanged={onChanged} />
          {missing.length > 0 && (
            <ul>
          {missing.map((m) => (
            <li key={m} className="flex items-center gap-2.5 py-1.5">
              <CheckIcon status="queued" />
              <p className="flex-1 truncate font-mono text-[12px] text-subtle">
                {m} <span className="text-[10px]">required · not reported</span>
              </p>
            </li>
          ))}
            </ul>
          )}
        </div>
      )}
    </Part>
  );
}

function PreviewPart({ change, busy, run, writer }: { change: Change; busy: string | null; run: ReturnType<typeof useAction>["run"]; writer: boolean }) {
  const p = change.preview;
  const open = change.state !== "landed" && change.state !== "closed";
  if (p?.environment)
    return (
      <Part title="Preview">
        <PreviewEnvironmentView env={p.environment} />
        {p.error && <p className="mt-3 text-[12px] text-danger">{p.error}</p>}
      </Part>
    );
  return (
    <Part
      title="Preview"
      aside={
        p && (
          <span className="flex items-center gap-1.5 text-[12px] text-subtle">
            <span
              className={`inline-block size-1.5 rounded-full ${
                p.state === "running"
                  ? "bg-ok"
                  : p.state === "failed"
                    ? "bg-danger"
                    : p.state === "creating"
                      ? "bg-accent animate-pulse motion-reduce:animate-none"
                      : "border border-line-2"
              }`}
            />
            {p.state === "sleeping" ? "asleep" : p.state}
          </span>
        )
      }
    >
      {p ? (
        <div className="space-y-3 text-[13px]">
          {p.url && (
            <a href={p.url} target="_blank" rel="noreferrer" className="flex items-center gap-1.5 truncate font-mono text-[12px] text-accent hover:underline">
              {p.url.replace(/^https?:\/\//, "")} <ExternalLink className="size-3.5 shrink-0" />
            </a>
          )}
          {p.state === "creating" && (
            <p className="text-[12px] text-subtle">
              <span className="shimmer">Branching data and starting the app…</span>
            </p>
          )}
          {p.error && <p className="text-[12px] text-danger">{p.error}</p>}
          {(p.postgres || p.redis) && (
            <ul className="space-y-1 text-[12px] text-muted">
              {p.postgres && (
                <li className="flex items-center gap-2">
                  <Database className="size-3.5 text-subtle" />
                  <Link href={openHref(`postgres:${p.postgres.project_id}`, { branch: p.postgres.branch_id })} className="font-mono hover:text-fg">
                    {p.postgres.branch_id}
                  </Link>
                  <span className="text-subtle">Postgres branch</span>
                </li>
              )}
              {p.redis && (
                <li className="flex items-center gap-2">
                  <MemoryStick className="size-3.5 text-subtle" />
                  <Link href={openHref(`redis:${p.redis.db_id}`)} className="font-mono hover:text-fg">
                    {p.redis.db_id}
                  </Link>
                  <span className="text-subtle">Redis branch</span>
                </li>
              )}
            </ul>
          )}
          {/* Making and deleting a preview are a writer's (the API refuses anyone else). */}
          {writer && (
            <button onClick={() => run("preview-delete", () => codeApi.deletePreview(change.id))} disabled={busy !== null} className={btn}>
              <Trash2 className="size-3.5" /> Delete preview
            </button>
          )}
        </div>
      ) : (
        <div className="space-y-3">
          {change.preview_teardown && <TeardownFailed said={change.preview_teardown} />}
          <p className="text-[12px] text-subtle">
            A preview runs this pull request from <span className="font-mono">roll.toml</span> with its own branch of the
            repo&apos;s Postgres and Redis, and goes to sleep when nobody uses it.
          </p>
          {open && writer && (
            <button onClick={() => run("preview", () => codeApi.createPreview(change.id))} disabled={busy !== null} className={btn}>
              {busy === "preview" ? <span className="shimmer">Creating…</span> : "Create preview"}
            </button>
          )}
        </div>
      )}
    </Part>
  );
}
