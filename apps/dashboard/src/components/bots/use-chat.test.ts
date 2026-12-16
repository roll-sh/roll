import { describe, expect, it } from "vitest";
import type { Chat, Turn } from "@/lib/bots-api";
import { newer } from "@/lib/bots-live";
import { request, session, T0, turn } from "@/test/bots";
import { composerQuestion, mergeChat } from "./use-chat";

const report = (summary: string) => ({ status: "done" as const, summary, changed: null, left: [] });
const chat = (turns: Turn[], as_of: number): Chat => ({ ...session({ subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null }, updated_at: T0 + 30, turns }), as_of, older: null, fresh: [], read_at: null, summary: null }) as unknown as Chat;

describe("the chat as it's read and streamed", () => {
  it("a follow-up and its reply stay in the chat", () => {
    const first = turn({ id: "btn_1", seq: 1, message: "Plan a feature", state: "done", report: report("What's the feature?"), reply: "What's the feature?" });
    const follow = turn({ id: "btn_2", seq: 2, message: "A dark mode", state: "done", report: report("Dark mode it is."), reply: "Dark mode it is." });
    const shown = chat([first, follow], 2_000);
    // Read before the follow-up and answered after it, in the same second: the older record.
    const stale = chat([{ ...first, state: "running", report: null, reply: null }], 1_000);
    const merged = mergeChat(shown, stale);
    expect(merged.turns.map((t) => [t.message, t.state, t.reply])).toEqual([
      ["Plan a feature", "done", "What's the feature?"],
      ["A dark mode", "done", "Dark mode it is."],
    ]);
    expect(merged.as_of).toBe(2_000);
    // A later read moves it on.
    expect(mergeChat(stale, shown).turns.map((t) => t.reply)).toEqual(["What's the feature?", "Dark mode it is."]);
    // The same server millisecond, or the message POST arriving after a stream update.
    expect(mergeChat(shown, { ...stale, as_of: shown.as_of }).turns[0].reply).toBe("What's the feature?");
  });

  it("only sends words to one current question, never to an approval, an older turn or a previous conversation", () => {
    const ask = request();
    const c = { ...chat([turn({ state: "done" })], 1000), requests: [ask] };
    expect(composerQuestion(c)).toBe(ask);
    for (const kind of ["approval", "credential", "plan"] as const) {
      expect(composerQuestion({ ...c, requests: [{ ...ask, kind }] })).toBeNull();
    }
    expect(composerQuestion({ ...c, requests: [ask, request({ id: "another" })] })).toBeNull();
    expect(composerQuestion({ ...c, turns: [...c.turns, turn({ id: "btn_2", seq: 2 })] })).toBeNull();
    const fresh = { ...c, fresh: [{ after: 1, at: T0 + 1 }], as_of: 2000 };
    expect(composerQuestion(mergeChat(fresh, c))).toBeNull();
  });

  it("keeps the later read of a bot or a session, whatever their seconds say", () => {
    const done = { updated_at: T0, as_of: 2_000, busy: 0 };
    const working = { updated_at: T0, as_of: 1_000, busy: 1 };
    // An event made just before the turn ended, arriving after the one that says it did: the header stays idle.
    expect(newer(done, working)).toBe(false);
    expect(newer(working, done)).toBe(true);
    // Records without a read time keep the old rule.
    expect(newer({ updated_at: T0, busy: 0 }, { updated_at: T0, busy: 1 })).toBe(true);
  });
});
