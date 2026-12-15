import { useCallback, useEffect, useRef, useState } from "react";
import { newKey, viewerBots, type BotRequest, type BotRow, type Chat, type Turn } from "@/lib/bots-api";
import { activeTurn, turnGoing } from "@/lib/bot-state";
import { useBotStream } from "@/lib/bots-live";
import { markChatRead, onChatChanged, putTeamChat } from "@/lib/bots-team";

export type ChatState = { status: "loading" } | { status: "error"; error: string } | { status: "ready"; chat: Chat };

/** Turns by id, newest record of each, in order. */
export function mergeTurns(a: readonly Turn[], b: readonly Turn[]): Turn[] {
  const by = new Map(a.map((t) => [t.id, t]));
  for (const t of b) by.set(t.id, t);
  return [...by.values()].sort((x, y) => x.seq - y.seq);
}
const mergeRequests = (a: readonly BotRequest[], b: readonly BotRequest[]) => {
  const by = new Map(a.map((r) => [r.id, r]));
  for (const r of b) by.set(r.id, r);
  return [...by.values()].sort((x, y) => x.created_at - y.created_at);
};

/**
 * A newer read (or event) of the chat over the one shown: its record wins, while the older pages
 * the reader scrolled back through stay, and so do the markers an event doesn't carry. Newer is
 * read later by the server (`as_of`): a read answered after an event, or an event made just before
 * another, is older, and its turns must not undo what's shown (a follow-up and its answer).
 */
export function mergeChat(shown: Chat | null, next: Partial<Chat> & Pick<Chat, "turns" | "updated_at">): Chat {
  if (!shown) return next as Chat;
  const fresher = shown.as_of != null && next.as_of != null ? next.as_of >= shown.as_of : (next.updated_at ?? 0) >= (shown.updated_at ?? 0);
  const base = fresher ? { ...shown, ...next } : shown;
  return {
    ...base,
    id: base.id ?? shown.id,
    // An older record adds the turns it has that aren't shown, and changes none that are.
    turns: fresher ? mergeTurns(shown.turns, next.turns) : mergeTurns(next.turns, shown.turns),
    requests: fresher ? mergeRequests(shown.requests, next.requests ?? []) : mergeRequests(next.requests ?? [], shown.requests),
    older: shown.older,
    fresh: next.fresh ?? shown.fresh,
    read_at: next.read_at ?? shown.read_at,
    summary: next.summary ?? shown.summary,
  };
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
      setState((s) => ({ status: "ready", chat: s.status === "ready" ? mergeChat(s.chat, next) : next }));
      putTeamChat(b.id, next);
    },
    [b.id],
  );
  const load = useCallback(async () => {
    try {
      put(await viewerBots.chat(b.owner, b.handle));
    } catch (e) {
      setState((s) => (s.status === "ready" ? s : { status: "error", error: e instanceof Error ? e.message : String(e) }));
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
    if (ev.type !== "bot_session" || ev.session.bot !== b.id || ev.session.subject.kind !== "chat") return;
    setState((s) => (s.status === "ready" ? { status: "ready", chat: mergeChat(s.chat, ev.session as unknown as Chat) } : s));
  });
  const chat = state.status === "ready" ? state.chat : null;
  const turn = chat ? activeTurn(chat.turns) : null;
  const going = !!turn && turnGoing(turn);
  const held = turn?.state === "held";
  useEffect(() => {
    if (streamed || (!going && !held)) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && void load(), going ? 3000 : 15_000);
    return () => window.clearInterval(t);
  }, [streamed, going, held, load]);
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

  const send = async (message: string, model?: string | null) => {
    const t = await viewerBots.say(b.owner, b.handle, { message, key: newKey(), ...(model ? { model } : {}) });
    setState((s) => (s.status === "ready" ? { status: "ready", chat: { ...s.chat, id: s.chat.id ?? t.session, turns: mergeTurns(s.chat.turns, [t]) } } : s));
    markChatRead(b.id);
    void load();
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

  return { state, chat, going, turn, stopping, streamed, send, stop, fresh, older, olderBusy, reload: load };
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
