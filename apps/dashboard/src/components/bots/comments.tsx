import { useSigninHref } from "@/lib/signin-href";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { ImagePlus, Trash2 } from "lucide-react";
import { EditableBody } from "@/components/code/edit-in-place";
import { Markdown } from "@/components/code/markdown";
import { useDraft, useLeaveGuard } from "@/lib/drafts";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { LoadError } from "@/components/ui";
import type { SessionView } from "@/lib/bots-api";
import { botHref, viewerBots } from "@/lib/bots-api";
import type { Repo } from "@/lib/code-api";
import { ago } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";
import { AckRow } from "./ack-row";
import { LiveBotAvatar } from "./live-avatar";
import { BotChip, ViaBot } from "./bot-chip";
import { MentionTextarea } from "./mention-list";
import { usePictures } from "@/components/code/use-pictures";
import { SavedReplies } from "@/components/code/saved-replies";
import { uploading } from "@/lib/comment-pictures";
import { ReactionBar, useReactions, type Reactions } from "./reactions";
import { TrackingComment, type ViewerSeat } from "./tracking-comment";
import { useConversation, type ConvSubject, type Shown } from "./use-conversation";

type Conv = ReturnType<typeof useConversation>;

/** A line between the comments that isn't one (a pull request's push, review or landing), by time. */
export type ConvEvent = { id: string; at: number; node: ReactNode };

const MAX = 64 * 1024;

/**
 * A pull request's conversation or an issue's comments (docs/code/bots.md §2.1 `comments`, §5.2):
 * people's comments with, under each, the row of every bot it summoned; a bot's one tracking
 * comment, kept up to date while it works; its answers; and the box to comment in, which knows
 * mentions. Read in the browser as the viewer, again every 2 s while a bot works. Where this roll
 * has no comments yet it shows nothing at all.
 */
export function Conversation(props: { subject: ConvSubject; viewer: ViewerSeat; signedIn: boolean; org: boolean; title?: string; events?: ConvEvent[] }) {
  const conv = useConversation(props.subject, props.viewer.handle);
  return <ConversationView conv={conv} {...props} />;
}

/** The conversation over a `useConversation` the page holds (an issue's page shares it with its delegate). */
export function ConversationView({
  conv,
  subject,
  viewer,
  signedIn,
  org,
  title = "Conversation",
  team,
  events = [],
}: {
  conv: Conv;
  /** What else happened, interleaved with the comments by time (GitHub's timeline). */
  events?: ConvEvent[];
  subject: ConvSubject;
  viewer: ViewerSeat;
  signedIn: boolean;
  /** Whether the repo's owner is an organisation (what "the org's default" reads as). */
  org: boolean;
  title?: string;
  /** On a lead's goal: the lead's bot id and its team view, which the lead's tracking comment links to. */
  team?: { bot: string; href: string } | null;
}) {
  const signin = useSigninHref();
  const { state, mine, post, drop, refresh } = conv;
  // The page's reactions in one read: the issue's or pull request's, and its comments'.
  const reactions = useReactions(subject.kind, subject.id, signedIn && !!viewer.handle);
  const bots = useRef(new Map<string, { owner: string; handle: string }>());
  // A link to one comment (`#cmt_…`, its time's link; the inbox's) lands on it once the comments
  // are in: the browser's own jump came before they were.
  const loaded = state.status !== "absent" && state.status !== "loading" && state.status !== "error";
  const [target, setTarget] = useState<string | null>(null);
  useEffect(() => {
    if (!loaded) return;
    const id = decodeURIComponent(window.location.hash.slice(1));
    const el = id.startsWith("cmt_") ? document.getElementById(id) : null;
    if (!el) return;
    el.scrollIntoView({ block: "center" });
    setTarget(id);
  }, [loaded]);
  // No comments here (this roll keeps none): what happened still reads, alone.
  if (state.status === "absent")
    return events.length ? (
      <section aria-labelledby={`conv-${subject.id}`}>
        <h2 id={`conv-${subject.id}`} className="mb-3.5 text-[15px] font-semibold tracking-[-0.02em]">
          {title}
        </h2>
        <ol className="space-y-3">
          {events.map((e) => (
            <li key={e.id} id={e.id}>
              {e.node}
            </li>
          ))}
        </ol>
      </section>
    ) : null;
  if (state.status === "loading") return null;
  if (state.status === "error")
    return (
      <section className="rounded-xl border border-line bg-panel">
        <LoadError what="the conversation" error={state.error} onRetry={refresh} />
      </section>
    );
  const now = Math.floor(Date.now() / 1000);
  const comments: Shown[] = [...state.comments, ...mine].sort((a, b) => a.created_at - b.created_at || (a.pending ? 1 : 0) - (b.pending ? 1 : 0));
  // Comments and events by time; a comment being posted stays last.
  const items: ({ c: Shown } | { e: ConvEvent })[] = [...comments.map((c) => ({ c })), ...events.map((e) => ({ e }))].sort(
    (a, b) => ("c" in a && a.c.pending ? Infinity : "c" in a ? a.c.created_at : a.e.at) - ("c" in b && b.c.pending ? Infinity : "c" in b ? b.c.created_at : b.e.at),
  );
  const byTracking = new Map(state.sessions.filter((s) => s.tracking).map((s) => [s.tracking!, s]));
  // A session whose tracking comment isn't in the list yet (it was just made) still shows.
  const loose = state.sessions.filter((s) => !s.tracking || !comments.some((c) => c.id === s.tracking));
  const people = comments.filter((c) => !c.tracking).length;
  const teamOf = (s: SessionView | undefined, c: Shown | null) => (team && (s?.bot === team.bot || (c?.author.kind === "bot" && c.author.bot === team.bot)) ? team.href : undefined);
  return (
    <section aria-labelledby={`conv-${subject.id}`} className="arrive">
      <h2 id={`conv-${subject.id}`} className="mb-3.5 flex items-baseline gap-2 text-[15px] font-semibold tracking-[-0.02em]">
        {title}
        {people > 0 && <span className="font-mono text-[12px] font-normal text-subtle tabular-nums">{people}</span>}
      </h2>
      <div className="mb-3.5 empty:hidden">
        <ReactionBar reactions={reactions} />
      </div>
      <ol className="space-y-3">
        {items.map((it) => {
          if ("e" in it)
            return (
              <li key={it.e.id} id={it.e.id}>
                {it.e.node}
              </li>
            );
          const c = it.c;
          return c.tracking ? (
            <li key={c.id} className="bot-arrive">
              <TrackingComment comment={c} session={byTracking.get(c.id) ?? null} now={now} viewer={viewer} org={org} onChanged={refresh} teamHref={teamOf(byTracking.get(c.id), c)} />
            </li>
          ) : (
            <li key={c.id} className={c.pending ? "" : "bot-arrive"}>
              <CommentCard comment={c} reactions={reactions} target={c.id === target} sessions={state.sessions} now={now} onDrop={() => drop(c.id)} subject={subject} mine={!!viewer.handle && c.author.kind === "person" && c.author.name === viewer.handle} onChanged={refresh} />
            </li>
          );
        })}
        {loose.map((s) => (
          <li key={s.id} className="bot-arrive">
            <TrackingComment comment={null} session={s} now={now} viewer={viewer} org={org} onChanged={refresh} teamHref={teamOf(s, null)} />
          </li>
        ))}
      </ol>
      {comments.length === 0 && loose.length === 0 && events.length === 0 && (
        <p className="rounded-xl border border-dashed border-line px-4 py-5 text-center text-[13px] text-subtle">
          No comments yet.{signedIn ? " Mention a bot to hand it the work." : ""}
        </p>
      )}
      <div className="mt-4">
        {signedIn ? (
          <Composer repo={subject.repo} kind={subject.kind} id={subject.id} onBots={(m) => (bots.current = m)} onPost={(body) => post(body, bots.current)} />
        ) : (
          <p className="rounded-xl border border-line bg-panel px-4 py-3 text-[13px] text-muted">
            <Link href={signin} className="text-accent">
              Sign in
            </Link>{" "}
            to comment, or to mention a bot.
          </p>
        )}
      </div>
    </section>
  );
}

/** A repo page's conversation, seated as the viewer: who they are and whether they write here. */
export function RepoConversation({
  repo,
  kind,
  id,
  title,
  events,
}: {
  repo: Pick<Repo, "owner" | "owner_kind" | "full_name">;
  kind: "change" | "work";
  id: string;
  title?: string;
  events?: ConvEvent[];
}) {
  const viewer = useViewer();
  const signedIn = viewer.status === "signed_in";
  return (
    <Conversation
      subject={{ kind, id, repo: repo.full_name }}
      viewer={{ handle: signedIn ? viewer.handle : null, writer: canChange(viewer, repo) }}
      signedIn={signedIn}
      org={repo.owner_kind === "org"}
      title={title}
      events={events}
    />
  );
}

function CommentCard({
  comment: c,
  sessions,
  now,
  onDrop,
  subject,
  mine,
  target,
  reactions,
  onChanged,
}: {
  comment: Shown;
  sessions: SessionView[];
  now: number;
  onDrop: () => void;
  subject: ConvSubject;
  /** The viewer wrote it: they edit and delete it where it is (GitHub's). */
  mine: boolean;
  /** The comment the page's link named: marked as `:target` marks one clicked to. */
  target?: boolean;
  reactions?: Reactions;
  onChanged: () => void;
}) {
  const bot = c.author.kind === "bot" ? c.author : null;
  const saved = mine && !c.pending && !c.failed;
  const person = c.author.kind === "person" ? c.author.name : "";
  return (
    <article id={c.id.startsWith("tmp_") ? undefined : c.id} className={`scroll-mt-20 rounded-xl border bg-panel transition-opacity duration-200 target:border-accent/60 ${target ? "border-accent/60" : c.failed ? "border-danger/40" : "border-line"} ${c.pending ? "opacity-80" : ""}`}>
      <header className="flex min-w-0 items-center gap-2 px-4 pt-3 text-[13px]">
        {bot?.via ? (
          <ViaBot via={bot.via} />
        ) : bot ? (
          <>
            <LiveBotAvatar owner={bot.owner} handle={bot.handle} size={20} />
            <Link href={botHref(bot.owner, bot.handle)} className="font-medium text-fg outline-none hover:underline focus-visible:underline">
              @{bot.handle}
            </Link>
            <BotChip />
          </>
        ) : (
          <>
            <Portrait name={person} size={20} />
            <Link href={`/${encodeURIComponent(person)}`} className="truncate font-medium text-fg outline-none hover:underline focus-visible:underline">
              {person}
            </Link>
          </>
        )}
        <span className="ml-auto shrink-0 font-mono text-[11.5px] text-subtle">
          {c.pending ? (
            "sending…"
          ) : c.failed ? (
            "not sent"
          ) : (
            // Its time is its link (GitHub's): copy it to point someone at this comment.
            <a href={`#${c.id}`} title={new Date(c.created_at * 1000).toLocaleString()} className="outline-none hover:text-muted hover:underline focus-visible:underline">
              {ago(c.created_at, now)}
              {c.edited_at ? " · edited" : ""}
            </a>
          )}
        </span>
        {saved && (
          <button
            type="button"
            aria-label="Delete this comment"
            title="Delete"
            onClick={async () => {
              if (!(await confirmAction("Delete this comment? It can't be brought back."))) return;
              try {
                await viewerBots.deleteComment(subject, c.id);
              } finally {
                onChanged();
              }
            }}
            className="-my-1 inline-flex size-6 shrink-0 items-center justify-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-danger"
          >
            <Trash2 className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
      </header>
      <div className="px-4 pt-1.5 pb-3">
        <EditableBody repo={subject.repo} value={c.body} canEdit={saved} onSave={(body) => viewerBots.editComment(subject, c.id, body).then(onChanged)} className="text-[13.5px]" />
        {reactions && !c.pending && !c.failed && (
          <div className="mt-2 empty:hidden">
            <ReactionBar reactions={reactions} comment={c.id} />
          </div>
        )}
      </div>
      {c.failed && (
        <p className="flex items-center gap-3 px-4 pb-3 text-[12.5px] text-danger">
          {c.failed}
          <button type="button" onClick={onDrop} className="text-muted underline-offset-2 hover:text-fg hover:underline">
            Dismiss
          </button>
        </p>
      )}
      {c.acks.length > 0 && !c.failed && (
        <ul className="space-y-1.5 border-t border-line px-4 py-2.5" aria-label="Bots on it">
          {c.acks.map((a) => (
            <AckRow key={a.handle} comment={c} ack={a} sessions={sessions} now={now} />
          ))}
        </ul>
      )}
    </article>
  );
}

/** The box at the end: markdown with a preview, mentions with their list, ⌘↵ to send. What's typed
 *  stays with its issue or pull request for the tab's life (GitHub keeps an unsent comment): away
 *  and back finds it, and closing the tab with it unsent asks first. */
export function Composer({
  repo,
  kind,
  id,
  onBots,
  onPost,
}: {
  repo: string;
  kind: "change" | "work";
  id: string;
  onBots: (m: Map<string, { owner: string; handle: string }>) => void;
  onPost: (body: string) => Promise<true | false | string>;
}) {
  const draft = `comment:${kind}:${id}`;
  const [body, setBody] = useDraft(draft, () => "");
  const [preview, setPreview] = useState(false);
  useLeaveGuard(body.trim().length > 0);
  const [sending, setSending] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  // Pictures pasted, dropped or picked go up while the text holds their place; sending waits for them.
  const box = useRef<HTMLTextAreaElement>(null);
  const pick = useRef<HTMLInputElement>(null);
  const pictures = usePictures(repo, body, setBody, box);
  const waiting = uploading(body);
  const ready = body.trim().length > 0 && body.length <= MAX && !sending && !waiting;
  const send = async () => {
    if (!ready) return;
    const text = body;
    setSending(true);
    setNote(null);
    setBody("");
    setPreview(false);
    const ok = await onPost(text);
    setSending(false);
    // Sent: the draft is the "" it was set to above.
    if (ok !== true) setBody((b) => b || text);
    if (typeof ok === "string") setNote(ok);
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
      className="rounded-xl border border-line bg-panel transition-colors focus-within:border-line-2"
    >
      <div className="flex items-center gap-1 border-b border-line px-2 pt-1.5">
        <div className="flex items-center gap-1" role="tablist" aria-label="Write or preview">
        {(
          [
            ["Write", false],
            ["Preview", true],
          ] as const
        ).map(([label, p]) => (
          <button
            key={label}
            type="button"
            role="tab"
            aria-selected={preview === p}
            onClick={() => setPreview(p)}
            className={`-mb-px h-7 border-b px-2 text-[12px] transition-colors ${preview === p ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"}`}
          >
            {label}
          </button>
        ))}
        </div>
        <span className="ml-auto">
          <SavedReplies body={body} onPick={(text) => setBody((b) => (b.trim() ? `${b.replace(/\s+$/, "")}\n\n${text}` : text))} />
        </span>
        <button
          type="button"
          onClick={() => pick.current?.click()}
          title="Attach a picture (or paste or drop one)"
          aria-label="Attach a picture"
          className="inline-flex size-6 items-center justify-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
        >
          <ImagePlus className="size-3.5" strokeWidth={1.5} />
        </button>
        <input
          ref={pick}
          type="file"
          accept="image/png,image/jpeg,image/gif,image/webp"
          multiple
          hidden
          onChange={(e) => {
            pictures.add(e.target.files ?? []);
            e.target.value = "";
          }}
        />
      </div>
      {preview ? (
        <div className="min-h-[84px] px-4 py-3" role="tabpanel" aria-label="Preview">
          {body.trim() ? <Markdown source={body} className="text-[13.5px]" /> : <p className="text-[13px] text-subtle">Nothing to preview.</p>}
        </div>
      ) : (
      <MentionTextarea
        value={body}
        onValue={setBody}
        repo={repo}
        onBots={onBots}
        rows={3}
        inputRef={box}
        onPaste={pictures.onPaste}
        onDrop={pictures.onDrop}
        onDragOver={pictures.onDragOver}
        aria-label="Comment"
        placeholder={`Comment on this ${kind === "change" ? "pull request" : "issue"}. Type @ to mention a person or a bot.`}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            void send();
          }
        }}
        className="block min-h-[84px] w-full resize-y bg-transparent px-4 py-3 text-[13.5px] leading-[1.5] outline-none placeholder:text-subtle"
      />
      )}
      <div className="flex items-center justify-between gap-3 border-t border-line px-3 py-2">
        {note || pictures.note ? (
          <p role="alert" className="min-w-0 text-[12px] text-danger">
            {note ?? pictures.note}
          </p>
        ) : waiting ? (
          <p role="status" className="truncate text-[12px] text-subtle">
            Uploading…
          </p>
        ) : (
          <p className="truncate text-[12px] text-subtle">
            Markdown · <kbd className="font-mono text-[11px]">@</kbd> to mention · <kbd className="font-mono text-[11px]">⌘↵</kbd> to send
          </p>
        )}
        <button type="submit" disabled={!ready} className="inline-flex h-7 max-sm:h-9 shrink-0 items-center rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition hover:opacity-85 disabled:opacity-40">
          Comment
        </button>
      </div>
    </form>
  );
}
