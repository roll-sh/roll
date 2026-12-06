import { useCallback, useEffect, useRef, useState } from "react";
import { missing, newKey, viewerBots, type Comment, type SessionSummary, type SessionView } from "@/lib/bots-api";
import { live, mentions } from "@/lib/bot-state";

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

/** How often a page with a bot at work asks again; and with none, still, so a new mention shows up. */
const BUSY_MS = 2000;
const QUIET_MS = 20_000;

/**
 * A pull request's conversation or an issue's comments, with the bot sessions on it: read as the
 * viewer, read again every 2 s while a bot is busy here (20 s otherwise, and never in a hidden
 * tab), and a posted comment shown at once with its bots' acknowledgements predicted, then
 * replaced by what the API answered.
 */
export function useConversation(subject: ConvSubject, viewer: string | null) {
  const [state, setState] = useState<ConversationState>({ status: "loading" });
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
      const [comments, summaries] = await Promise.all([viewerBots.comments(at), viewerBots.sessions(at).catch(() => null)]);
      if (!alive.current) return;
      if (comments === null) return setState({ status: "absent" });
      const sessions = await details(summaries ?? []);
      if (alive.current) setState({ status: "ready", comments, sessions });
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
    setState({ status: "loading" });
    setMine([]);
    void load();
    return () => {
      alive.current = false;
    };
  }, [load]);

  const busy = state.status === "ready" && (state.sessions.some((s) => live(s.display)) || mine.some((c) => c.pending));
  useEffect(() => {
    if (state.status !== "ready") return;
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
    const back = () => document.visibilityState === "visible" && void load();
    document.addEventListener("visibilitychange", back);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, [state.status, busy, load]);

  /** Post a comment: shown at once, its mentions of `bots` acknowledged at once, then the API's. */
  const post = useCallback(
    async (body: string, bots: Map<string, { owner: string; handle: string }>) => {
      const now = Math.floor(Date.now() / 1000);
      const id = `tmp_${newKey()}`;
      const at = subj.current;
      const acks = mentions(body)
        .map((m) => bots.get(m))
        .filter((b): b is { owner: string; handle: string } => !!b)
        .map((b) => ({ bot: `pending:${b.owner}/${b.handle}`, handle: b.handle, at: now }));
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

/** Each session on the subject, read whole (turns, requests, the live turn); one that can't be read keeps its summary. */
async function details(summaries: SessionSummary[]): Promise<SessionView[]> {
  return Promise.all(
    summaries.map((s) =>
      viewerBots.session(s.owner, s.handle, s.id).catch(
        (): SessionView => ({ ...s, tracking: null, thread_id: null, turns: [], requests: [], live: null }),
      ),
    ),
  );
}
