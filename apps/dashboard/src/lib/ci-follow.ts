/**
 * Following a CI run's log (`…/ci/runs/{n}/log/stream?offset=`, docs/code/ci-runs.md "Following"):
 * every piece once and in order from a byte offset, whatever reconnects happen in between.
 *
 * - `log {offset, next, text}`: appended when it starts where the log so far ends. A piece the
 *   reader already has (a reconnect sends it again) is skipped, one that overlaps is cut to its new
 *   bytes, and one past a gap makes the follower ask again from where it is.
 * - `waiting`: the run hasn't started within the server's 5 minutes and the stream ends: follow
 *   again from the same offset (the run can wait behind others for longer).
 * - `end`: the last event; nothing reconnects after it. `incomplete` and `cut` come with it.
 * - `error`, or a dropped connection: shown, and followed again with backoff.
 *
 * The connection itself is `streamSse` (fetch, so a private repo's token goes along); tests hand in
 * a fake. No React.
 */

import type { RunOutcomeKind, RunStatus } from "./code-api";
import type { SseEvent } from "./sse";

export type FollowPhase = "connecting" | "live" | "waiting" | "ended";

export interface LogEnd {
  size: number;
  cut: boolean;
  incomplete: boolean;
  status: RunStatus | null;
  outcome: RunOutcomeKind | null;
}

export interface FollowState {
  phase: FollowPhase;
  /** The byte offset the log so far ends at: where following resumes. */
  next: number;
  /** `waiting`: what the server said. */
  said: string | null;
  /** The last `error` event, until a piece arrives again. */
  error: string | null;
  end: LogEnd | null;
}

/** What `streamSse` takes and returns, so a fake can stand in. */
export type Connect = (url: () => string, handlers: { onEvent: (e: SseEvent) => void; onOpen?: (open: boolean) => void }) => () => void;

export interface FollowOptions {
  /** The stream's URL from a byte offset. */
  url: (offset: number) => string;
  /** Where to start (bytes the reader already has). */
  from?: number;
  connect: Connect;
  /** New text, in order, starting at byte `offset`. */
  onText: (text: string, offset: number) => void;
  onState: (s: FollowState) => void;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** The part of `text` (which starts at byte `offset`) from byte `from` on. */
function fromByte(text: string, offset: number, from: number): string {
  if (from <= offset) return text;
  return decoder.decode(encoder.encode(text).subarray(from - offset));
}

/** Follow a run's log until it ends or the returned function is called. */
export function followLog(opts: FollowOptions): () => void {
  let state: FollowState = { phase: "connecting", next: opts.from ?? 0, said: null, error: null, end: null };
  let stop: (() => void) | null = null;
  let stopped = false;
  const set = (patch: Partial<FollowState>) => {
    state = { ...state, ...patch };
    opts.onState(state);
  };

  const open = () => {
    stop = opts.connect(() => opts.url(state.next), { onEvent, onOpen });
  };
  const close = () => {
    stop?.();
    stop = null;
  };

  function onOpen(up: boolean) {
    if (stopped || state.phase === "ended") return;
    if (up) {
      if (state.phase === "connecting") set({ phase: "live" });
    } else if (state.phase === "live") set({ phase: "connecting" });
  }

  function onEvent(e: SseEvent) {
    if (stopped || state.phase === "ended") return;
    let data: unknown;
    try {
      data = JSON.parse(e.data);
    } catch {
      return;
    }
    const d = data as Record<string, unknown>;
    if (e.event === "log") {
      const offset = Number(d.offset);
      const next = Number(d.next);
      const text = typeof d.text === "string" ? d.text : "";
      if (!Number.isFinite(offset) || !Number.isFinite(next) || next <= state.next) return;
      if (offset > state.next) {
        // A gap: ask again from where the log so far ends.
        close();
        set({ phase: "connecting" });
        open();
        return;
      }
      const fresh = fromByte(text, offset, state.next);
      const at = state.next;
      state = { ...state, next };
      opts.onText(fresh, at);
      set({ phase: "live", said: null, error: null });
    } else if (e.event === "waiting") {
      set({ phase: "waiting", said: typeof d.said === "string" ? d.said : null });
      // The server ends the stream after this; `streamSse` connects again from `next`.
    } else if (e.event === "end") {
      const end: LogEnd = {
        size: Number(d.size) || 0,
        cut: d.cut === true,
        incomplete: d.incomplete === true,
        status: (d.status as RunStatus | null) ?? null,
        outcome: (d.outcome as RunOutcomeKind | null) ?? null,
      };
      close();
      set({ phase: "ended", end });
    } else if (e.event === "error") {
      set({ error: typeof d.error === "string" ? d.error : "reading the log failed" });
    }
  }

  open();
  opts.onState(state);
  return () => {
    stopped = true;
    close();
  };
}
