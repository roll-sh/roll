import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "@/lib/code-call";
import { missing, newKey, viewerBots, type Comment, type SessionSummary, type SessionView } from "@/lib/bots-api";
import { live, mentions } from "@/lib/bot-state";
import { useRepoBotEvents } from "../repo/live";

export interface ConvSubject {
  kind: "change" | "work";
  id: string;
  repo: string;
}

/** A comment the viewer just posted, shown before the API answers (its acks predicted). */
export type Shown = Comment & { pending?: boolean; failed?: string };

export type ConversationState =
  | { status: "loading" }
  /** This roll has no conversation here yet (the route 404s): nothing to show. */
  | { status: "absent" }
  | { status: "error"; error: string }
  | { status: "ready"; comments: Shown[]; sessions: SessionView[] };

/** While the repo's stream is down: how often a page with a bot at work asks again, and with none. */
const BUSY_MS = 5000;
const QUIET_MS = 30_000;

/**
 * A pull request's conversation or an issue's comments, with the bot sessions on it: read as the
 * viewer, and again when the repo's stream says something here moved (a comment, a tracking
 * comment's edit, a bot's turn or request). While that stream is down, read every 5 s while a
 * bot is busy here (30 s otherwise; never in a hidden tab). A posted comment shows at once with
 * its bots' acknowledgements predicted, then what the API answered.
 */
export function useConversation(subject: ConvSubject, viewer: string | null, served?: Comment[] | null) {
  // The comments the server rendered the page with: shown at once, then read again as the viewer.
  const [state, setState] = useState<ConversationState>(served ? { status: "ready", comments: served, sessions: [] } : { status: "loading" });
  const seeded = useRef(served ? `${subject.kind}:${subject.id}` : null);
  const [mine, setMine] = useState<Shown[]>([]);
  const alive = useRef(true);
  const loading = useRef(false);
  const key = `${subject.kind}:${subject.id}`;
  const subj = useRef(subject);
  subj.current = subject;

  const load = useCallback(async () => {
    if (loading.current) return;
    loading.current = true;
    try {
      const at = subj.current;
      const [comments, sessions] = await Promise.all([viewerBots.comments(at), viewerBots.sessions(at).catch(() => null)]);
      if (!alive.current) return;
      if (comments === null) return setState({ status: "absent" });
      setState({ status: "ready", comments, sessions: sessions ?? [] });
    } catch (e) {
      if (!alive.current) return;
      // Once it has shown something, a failed read keeps it on screen and tries again.
      setState((s) => (s.status === "ready" ? s : { status: "error", error: e instanceof Error ? e.message : String(e) }));
    } finally {
      loading.current = false;
    }
  }, [key]);

  useEffect(() => {
    alive.current = true;
    if (seeded.current !== key) {
      setState({ status: "loading" });
      setMine([]);
    }
    seeded.current = null;
    void load();
    return () => {
      alive.current = false;
    };
  }, [load, key]);

  // Events about this subject read it again, a burst once.
  const soon = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const streamUp = useRepoBotEvents((e) => {
    const id = e.kind === "comment" ? e.data.subject.id : e.kind === "work" ? e.data.id : e.data.session.subject.id;
    if (id !== subj.current.id) return;
    clearTimeout(soon.current);
    soon.current = setTimeout(() => void load(), 120);
  });
  useEffect(() => () => clearTimeout(soon.current), []);

  const busy = state.status === "ready" && (state.sessions.some((s) => live(s.display)) || mine.some((c) => c.pending));
  useEffect(() => {
    if (state.status !== "ready" || streamUp) return;
    let timer: ReturnType<typeof setTimeout>;
    const next = () => {
      timer = setTimeout(
        async () => {
          if (document.visibilityState !== "hidden") await load();
          next();
        },
        busy ? BUSY_MS : QUIET_MS,
      );
    };
    next();
    return () => clearTimeout(timer);
  }, [state.status, busy, load, streamUp]);
  // A stream that comes back, or a tab shown again, may have missed events: read it again once.
  const ready = state.status === "ready";
  const wasUp = useRef(streamUp);
  useEffect(() => {
    if (streamUp && wasUp.current === false && ready) void load();
    wasUp.current = streamUp;
  }, [streamUp, ready, load]);
  useEffect(() => {
    const back = () => document.visibilityState === "visible" && void load();
    document.addEventListener("visibilitychange", back);
    return () => document.removeEventListener("visibilitychange", back);
  }, [load]);

  /** Post a comment: shown at once, its mentions of `bots` acknowledged at once, then the API's. */
  const post = useCallback(
    async (body: string, bots: Map<string, { owner: string; handle: string }>) => {
      const now = Math.floor(Date.now() / 1000);
      const id = `tmp_${newKey()}`;
      const at = subj.current;
      const acks = mentions(body)
        .map((m) => bots.get(m))
        .filter((b): b is { owner: string; handle: string } => !!b)
        .map((b) => ({ bot: `pending:${b.owner}/${b.handle}`, handle: b.handle, session: "", turn: "", at: now }));
      const shown: Shown = {
        id,
        subject: { kind: at.kind, id: at.id, repo: at.repo },
        author: { kind: "person", user: "", name: viewer ?? "you" },
        body,
        tracking: false,
        acks,
        created_at: now,
        edited_at: null,
        pending: true,
      };
      setMine((m) => [...m, shown]);
      try {
        const saved = await viewerBots.comment(at, body, newKey());
        if (!alive.current) return true;
        setState((s) => (s.status === "ready" ? { ...s, comments: s.comments.some((c) => c.id === saved.id) ? s.comments : [...s.comments, saved] } : s));
        setMine((m) => m.filter((c) => c.id !== id));
        void load();
        return true;
      } catch (e) {
        // Too many too fast: nothing was posted; the words go back in the box with a plain line.
        if (e instanceof ApiError && e.status === 429) {
          setMine((m) => m.filter((c) => c.id !== id));
          return "That's 10 comments here in a minute. Wait a moment, then send it again.";
        }
        const failed = missing(e) ? "Comments aren't on this roll yet." : e instanceof Error ? e.message : String(e);
        setMine((m) => m.map((c) => (c.id === id ? { ...c, pending: false, failed } : c)));
        return false;
      }
    },
    [viewer, load],
  );

  const drop = (id: string) => setMine((m) => m.filter((c) => c.id !== id));

  /** A session read again now (after an answer, a stop or a message). */
  const refresh = load;

  return { state, mine, post, drop, refresh };
}
