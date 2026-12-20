import { Link } from "@/components/link";
import type { Comment, SessionView, Turn } from "@/lib/bots-api";
import { ackText, displayState, live } from "@/lib/bot-state";
import { BotAvatar } from "./bot-avatar";
import { ViaBot } from "./bot-chip";
import { Clock } from "./clock";

/**
 * The turn a person's comment started for a bot: the ack names its session and turn. One shown
 * before the API answered names none yet: that bot's first turn asked at or after the comment (a
 * second or two of clock between them allowed).
 */
export function turnFor(comment: Pick<Comment, "created_at">, ack: Pick<Comment["acks"][number], "handle" | "session" | "turn">, sessions: readonly SessionView[]): { session: SessionView; turn: Turn } | null {
  if (ack.session) {
    const session = sessions.find((s) => s.id === ack.session);
    const turn = session?.turns.find((t) => t.id === ack.turn);
    return session && turn ? { session, turn } : null;
  }
  const handle = ack.handle;
  let best: { session: SessionView; turn: Turn } | null = null;
  for (const s of sessions) {
    if (s.handle.toLowerCase() !== handle.toLowerCase()) continue;
    for (const t of s.turns)
      if (t.created_at >= comment.created_at - 2 && (!best || t.created_at < best.turn.created_at)) best = { session: s, turn: t };
  }
  return best;
}

/**
 * The row under a person's comment once a bot took it (docs/code/bots.md §10.2.5): the bot, what
 * it said ("on it", "asking @ana", "queued"), and a clock counting from the comment while that
 * turn is going, held at how long it took once it's over. It arrives with the comment, in the same
 * request (or at once from the page, before the API answers). It links to the bot's own comment.
 */
export function AckRow({ comment, ack, sessions, now }: { comment: Comment; ack: Comment["acks"][number]; sessions: readonly SessionView[]; now: number }) {
  // A person's own bot in an org (§4.7): who it works for, and nothing to open.
  if (ack.via)
    return (
      <li className="bot-arrive flex min-w-0 items-center gap-2 text-[12.5px]">
        <ViaBot via={ack.via} />
        <span className="text-subtle">· took it</span>
      </li>
    );
  const found = turnFor(comment, ack, sessions);
  const own = found ? { turns: [found.turn], requests: found.session.requests.filter((r) => r.turn === found.turn.id || !r.turn), live: found.session.live, logs: found.session.logs } : null;
  // Not found a while after the comment: the session isn't readable here; say it was taken, no clock.
  const lost = !own && now - comment.created_at > 30;
  const state = own ? displayState(own) : lost ? "done" : "thinking";
  const going = live(state);
  const owner = found?.session.owner ?? (ack.bot.startsWith("pending:") ? ack.bot.slice(8).split("/")[0] : comment.subject.repo.split("/")[0]);
  const text = own ? ackText({ ...own, display: state }) : "on it";
  const to = found?.session.tracking;
  return (
    <li className="bot-arrive flex min-w-0 items-center gap-2 text-[12.5px]">
      <BotAvatar owner={owner} handle={ack.handle} size={16} state={state} />
      <span className="min-w-0 truncate text-muted">
        {to ? (
          <Link href={`#${to}`} className="font-medium text-fg/85 outline-none hover:text-fg focus-visible:underline">
            @{ack.handle}
          </Link>
        ) : (
          <span className="font-medium text-fg/85">@{ack.handle}</span>
        )}
        <span className="text-subtle"> · </span>
        {text}
      </span>
      {!lost && <Clock from={comment.created_at} to={found?.turn.ended_at ?? null} running={going} now={now} className="ml-auto shrink-0 text-[11.5px] text-subtle" />}
    </li>
  );
}
