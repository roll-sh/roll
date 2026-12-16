import { useCallback, useEffect, useRef, useState } from "react";
import { newKey, viewerBots, type BotRequest, type BotRow, type Chat, type SessionView, type Turn } from "@/lib/bots-api";
import { activeTurn, turnGoing } from "@/lib/bot-state";
import { useBotStream } from "@/lib/bots-live";
import { dropInboxItem } from "@/lib/bots-inbox";
import { chatChanged, markChatRead, onChatChanged, putTeamChat } from "@/lib/bots-team";
import { answerError, confirmedAnswer, submitAnswer } from "./request-answer";

export type ChatState = { status: "loading" } | { status: "error"; error: string } | { status: "ready"; chat: Chat };

/** Turns by id, newest record of each, in order. */
export function mergeTurns(a: readonly Turn[], b: readonly Turn[]): Turn[] {
  const by = new Map(a.map((t) => [t.id, t]));
  for (const t of b) {
    const seen = by.get(t.id);
    // A message POST can finish after the stream has already delivered the bot's report.
    if ((seen?.report && !t.report) || (seen?.ended_at != null && t.ended_at == null)) continue;
    by.set(t.id, seen && seen.steers.length > t.steers.length ? { ...t, steers: seen.steers } : t);
  }
  return [...by.values()].sort((x, y) => x.seq - y.seq);
}
const mergeRequests = (a: readonly BotRequest[], b: readonly BotRequest[]) => {
  const by = new Map(a.map((r) => [r.id, r]));
  // An answer can arrive before an earlier read of the same question. Closed requests never reopen.
  for (const r of b) {
    const seen = by.get(r.id);
    if (r.state === "open" && seen && seen.state !== "open") continue;
    // The approval is claimed before the machine responds. Keep the final receipt over that earlier read.
    if (seen?.answer?.sandbox && !r.answer?.sandbox) continue;
    by.set(r.id, r);
  }
  return [...by.values()].sort((x, y) => x.created_at - y.created_at);
};

/** Only a single current question takes over the message box. A stale card, an approval or a
 * choice of whose plan pays still needs an explicit answer on that card. */
export function composerQuestion(chat: Pick<Chat, "turns" | "requests" | "fresh">): BotRequest | null {
  const current = chat.turns.findLast((t) => t.state === "waiting" && !t.report) ?? chat.turns.at(-1);
  if (!current || chat.fresh.some((m) => m.after >= current.seq)) return null;
  const pending = chat.requests.filter((r) => r.turn === current.id && r.state === "open");
  return pending.length === 1 && pending[0].kind === "question" ? pending[0] : null;
}

/**
 * A newer read (or event) of the chat over the one shown: its record wins, while the older pages
 * the reader scrolled back through stay, and so do the markers an event doesn't carry. Newer is
 * read later by the server (`as_of`): a read answered after an event, or an event made just before
 * another, is older, and its turns must not undo what's shown (a follow-up and its answer).
 */
export function mergeChat(shown: Chat | null, next: Chat): Chat {
  if (!shown) return next;
  const fresher = shown.as_of != null && next.as_of != null ? next.as_of >= shown.as_of : (next.updated_at ?? 0) >= (shown.updated_at ?? 0);
  const base = fresher ? { ...shown, ...next } : shown;
  return {
    ...base,
    id: base.id ?? shown.id,
    // An older record adds the turns it has that aren't shown, and changes none that are.
    turns: fresher ? mergeTurns(shown.turns, next.turns) : mergeTurns(next.turns, shown.turns),
    requests: fresher ? mergeRequests(shown.requests, next.requests) : mergeRequests(next.requests, shown.requests),
    older: shown.older,
    fresh: base.fresh ?? shown.fresh,
    read_at: base.read_at ?? shown.read_at,
    summary: base.summary ?? shown.summary,
  };
}

// A chat event carries the same page as GET /chat. Either can arrive first when the panel opens.
function isChat(s: SessionView): s is SessionView & Chat {
  return s.subject.kind === "chat";
}

function receive(state: ChatState, next: Chat): ChatState {
  return { status: "ready", chat: mergeChat(state.status === "ready" ? state.chat : null, next) };
}

/**
 * The viewer's one chat with a bot (docs/code/bots.md §10.2): read as it opens, older turns as the
 * reader scrolls back, kept live on the viewer's own agents stream (a chat's events go only there)
 * and read again every few seconds while that stream is down and a turn is going. Writing to it,
 * stopping it and starting fresh answer with the chat as it is now. While it's open and the tab
 * shows, its unread replies are marked read.
 */
export function useChat(b: BotRow, viewer: string | null) {
  const [state, setState] = useState<ChatState>({ status: "loading" });
  const chatRef = useRef<Chat | null>(null);
  chatRef.current = state.status === "ready" ? state.chat : null;
  const key = `${b.owner}/${b.handle}`;
  const put = useCallback(
    (next: Chat) => {
      setState((s) => receive(s, next));
      putTeamChat(b.id, next);
    },
    [b.id],
  );
  const load = useCallback(async () => {
    try {
      const next = await viewerBots.chat(b.owner, b.handle);
      put(next);
      return next;
    } catch (e) {
      setState((s) => (s.status === "ready" ? s : { status: "error", error: e instanceof Error ? e.message : String(e) }));
      return null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, put]);
  useEffect(() => {
    setState({ status: "loading" });
    void load();
  }, [load]);
  useEffect(() => onChatChanged(b.id, () => void load()), [b.id, load]);

  // The chat's events, on the viewer's own stream.
  const streamed = useBotStream(viewer ? [viewer] : [], (ev) => {
    if (ev.type !== "bot_session" || ev.session.bot !== b.id) return;
    const next = ev.session;
    if (isChat(next)) setState((s) => receive(s, next));
  });
  const chat = state.status === "ready" ? state.chat : null;
  const turn = chat ? activeTurn(chat.turns) : null;
  const going = !!turn && turnGoing(turn);
  const held = turn?.state === "held";
  const question = chat && composerQuestion(chat);
  // The run can start waiting before its question arrives, or still be waiting just after an
  // answer. Don't send a steer in that gap. Re-read until the matching record arrives.
  const waiting = chat?.turns.findLast((t) => t.state === "waiting" && !t.report);
  const pending = waiting && chat?.requests.some((r) => r.turn === waiting.id && r.state === "open");
  const finishing = turn?.report?.status === "needs_input" && !question;
  const pause = question ? null : pending ? "Answer above" : finishing ? "Loading question…" : waiting ? "Waiting for a response…" : null;
  const settling = finishing || (!!waiting && !pending) || !!chat?.requests.some((r) => r.answer?.turn && !chat.turns.some((t) => t.id === r.answer?.turn));
  useEffect(() => {
    if (!settling && (streamed || (!going && !held))) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && void load(), going || settling ? 3000 : 15_000);
    return () => window.clearInterval(t);
  }, [streamed, going, held, settling, load]);
  // Back from a hidden tab or a dropped stream: read once, in case an event was missed.
  const was = useRef(streamed);
  useEffect(() => {
    if (streamed && !was.current) void load();
    was.current = streamed;
  }, [streamed, load]);

  // Older turns, a page at a time.
  const [olderBusy, setOlderBusy] = useState(false);
  const older = useCallback(async () => {
    const c = chatRef.current;
    if (!c || c.older == null || olderBusy) return false;
    setOlderBusy(true);
    try {
      const page = await viewerBots.chat(b.owner, b.handle, c.older);
      setState((s) => (s.status === "ready" ? { status: "ready", chat: { ...s.chat, turns: mergeTurns(page.turns, s.chat.turns), requests: mergeRequests(page.requests, s.chat.requests), logs: [...s.chat.logs, ...page.logs.filter((l) => !s.chat.logs.some((x) => x.turn === l.turn))], older: page.older } } : s));
      return true;
    } catch {
      return false;
    } finally {
      setOlderBusy(false);
    }
  }, [b.owner, b.handle, olderBusy]);

  const answered = (saved: BotRequest) => {
    setState((s) => (s.status === "ready" ? { status: "ready", chat: { ...s.chat, requests: mergeRequests(s.chat.requests, [saved]) } } : s));
    markChatRead(b.id);
    // The person may have closed the panel or expanded it while the answer was on its way.
    // Refresh the chat that's open now, even when it missed the live event.
    chatChanged(b.id);
  };
  const send = async (message: string, model?: string | null) => {
    if (question) {
      try {
        answered(await submitAnswer(b.owner, question, { text: message }));
      } catch (e) {
        // The reply may have reached the bot even if the response never reached this tab.
        // Clear only the exact reply confirmed in the transcript. Anything else stays a draft.
        const latest = await load();
        const saved = confirmedAnswer(latest?.requests, question.id, message) ?? confirmedAnswer(chatRef.current?.requests, question.id, message);
        if (!saved) throw new Error(answerError(e));
        dropInboxItem(question.id);
        answered(saved);
      }
      return;
    }
    const t = await viewerBots.say(b.owner, b.handle, { message, key: newKey(), ...(model ? { model } : {}) }).catch((e) => {
      // The bot may have asked for input while the person was typing. Show it with their draft.
      chatChanged(b.id);
      throw e;
    });
    setState((s) => (s.status === "ready" ? { status: "ready", chat: { ...s.chat, id: s.chat.id ?? t.session, turns: mergeTurns(s.chat.turns, [t]) } } : s));
    markChatRead(b.id);
    chatChanged(b.id);
  };
  const [stopping, setStopping] = useState(false);
  useEffect(() => {
    if (!going) setStopping(false);
  }, [going]);
  const stop = async () => {
    setStopping(true);
    try {
      put(await viewerBots.stopChat(b.owner, b.handle));
    } catch (e) {
      setStopping(false);
      throw e;
    }
  };
  const fresh = async () => put(await viewerBots.freshChat(b.owner, b.handle));

  // Read while it shows: what the bot said since is seen.
  const unread = Math.max(b.chat?.unread ?? 0, chat?.summary?.unread ?? 0);
  useReadWhileShown(b, unread);

  return { state, chat, going, turn, question, pause, answered, stopping, streamed, send, stop, fresh, older, olderBusy, reload: load };
}

/** Marks the chat read while it's open and the tab shows, each time something new comes in. */
function useReadWhileShown(b: Pick<BotRow, "id" | "owner" | "handle">, unread: number) {
  const [shown, setShown] = useState(() => typeof document === "undefined" || document.visibilityState === "visible");
  useEffect(() => {
    const on = () => setShown(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", on);
    return () => document.removeEventListener("visibilitychange", on);
  }, []);
  useEffect(() => {
    if (!shown || unread <= 0) return;
    markChatRead(b.id);
    void viewerBots.readChat(b.owner, b.handle).catch(() => null);
  }, [shown, unread, b.id, b.owner, b.handle]);
}
