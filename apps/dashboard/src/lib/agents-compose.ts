/**
 * Puts text and images into a thread's composer from elsewhere (T3's `useTimelineRewind`: "Edit
 * from here" puts the message back in the composer, appended to whatever was typed). The open
 * composer of that thread takes it; with none open, it waits in the thread's saved draft.
 */

import type { Attachment, ThreadId } from "./agents-api";

export interface ComposeDraft {
  text: string;
  attachments: Attachment[];
}

const EVENT = "roll:agents:compose";
const draftKey = (thread: ThreadId) => `roll:agents:draft:${thread}`;

/** `text` joined onto `before` with a blank line, as T3 appends. */
export function appendDraft(before: string, text: string): string {
  return before.trim() ? `${before.replace(/\s+$/, "")}\n\n${text}` : text;
}

export function composeInto(thread: ThreadId, draft: ComposeDraft) {
  const ev = new CustomEvent<{ thread: ThreadId; draft: ComposeDraft; taken: boolean }>(EVENT, { detail: { thread, draft, taken: false } });
  window.dispatchEvent(ev);
  if (ev.detail.taken) return;
  // No composer open for it: into the saved draft (its images can't wait there; text only).
  try {
    localStorage.setItem(draftKey(thread), appendDraft(localStorage.getItem(draftKey(thread)) ?? "", draft.text));
  } catch {
    // Private mode: nothing to keep it in.
  }
}

/** A composer listens for its thread's drafts. Returns the unsubscribe. */
export function onCompose(thread: ThreadId, take: (draft: ComposeDraft) => void): () => void {
  const listener = (e: Event) => {
    const d = (e as CustomEvent<{ thread: ThreadId; draft: ComposeDraft; taken: boolean }>).detail;
    if (d.thread !== thread || d.taken) return;
    d.taken = true;
    take(d.draft);
  };
  window.addEventListener(EVENT, listener);
  return () => window.removeEventListener(EVENT, listener);
}

// ── a goal, from outside the agents ──

/** Where an owner's prompt-bar draft is kept in this browser (`GoalDraft`, components/agents/orchestrate.ts). */
export const goalDraftKey = (owner: string) => `roll:agents:goal:${owner}`;

const GOAL_EVENT = "roll:agents:goal";
type GoalDetail = { owner: string; text: string; taken: boolean };

/**
 * Puts `text` in `owner`'s prompt bar from elsewhere (Home's "What should the agents get done?"),
 * in place of what was drafted there. The bar on screen takes it; with none mounted it waits in
 * the saved draft, which the bar reads when the canvas opens. Nothing starts until the user sends
 * it from the bar, where the project and the model show.
 */
export function composeGoal(owner: string, text: string) {
  const ev = new CustomEvent<GoalDetail>(GOAL_EVENT, { detail: { owner, text, taken: false } });
  window.dispatchEvent(ev);
  if (ev.detail.taken) return;
  try {
    const key = goalDraftKey(owner);
    let kept: Record<string, unknown> = {};
    try {
      const v: unknown = JSON.parse(localStorage.getItem(key) ?? "null");
      if (v && typeof v === "object" && !Array.isArray(v)) kept = v as Record<string, unknown>;
    } catch {
      // Whatever was there wasn't a draft.
    }
    // A new draft is a new start command: the old one's id goes with its text.
    const { id: _, ...rest } = kept;
    localStorage.setItem(key, JSON.stringify({ ...rest, text }));
  } catch {
    // Private mode: nothing to keep it in.
  }
}

/** The prompt bar listens for its owner's goals. Returns the unsubscribe. */
export function onGoal(owner: string, take: (text: string) => void): () => void {
  const listener = (e: Event) => {
    const d = (e as CustomEvent<GoalDetail>).detail;
    if (d.owner !== owner || d.taken) return;
    d.taken = true;
    take(d.text);
  };
  window.addEventListener(GOAL_EVENT, listener);
  return () => window.removeEventListener(GOAL_EVENT, listener);
}
