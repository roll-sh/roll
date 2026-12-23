import { expect, it } from "vitest";
import { liveOf, session, step, T0, turn } from "@/test/bots";
import { botCanvas } from "./bot-canvas";
import type { BotRow, Chat, LiveAgent, SessionView } from "./bots-api";
import { teamRow } from "./bots-team";

const agent = (thread: string, state: LiveAgent["state"]): LiveAgent => ({ thread, title: thread, state });
const row = (handle: string) => teamRow({ id: `bot_${handle}`, owner: "acme", handle, display_name: handle, role: "", avatar: { kind: "generated" }, state: "active", estop: false, busy: 0, display: "done", waiting: null, chat: null, updated_at: T0 } as unknown as BotRow, [], [], T0);
const chat = (over: Partial<SessionView>, fresh: Chat["fresh"] = []) => ({ ...session({ id: "bss_chat", subject: { kind: "chat", id: null, repo: null, number: null, title: "Chat" }, ...over }), older: null, fresh, read_at: null, summary: null }) as Chat;
const draw = (c: Chat | null, team: string[] = [], sessions: Record<string, SessionView[]> = {}) => {
  const { graph } = botCanvas(row("lead"), c, team.map(row), sessions, () => "--bot-blue");
  return [...graph.nodes.values()].map((n) => `${n.parent ?? "-"} > ${n.key}${n.busy ? " *" : ""}`);
};

it("shows what the bot is on and every agent it started, and a manager's team with theirs", () => {
  const talk = chat({
    turns: [turn({ id: "btn_1", seq: 1, state: "done", agents: [agent("before", "done")] }), turn({ id: "btn_2", seq: 2, state: "done", agents: [agent("past", "done")] }), turn({ id: "btn_3", seq: 3 })],
    live: liveOf(step(), [], [agent("now", "running")]),
  }, [{ at: T0, after: 1 }]);
  const change = session({ id: "bss_pr", bot: "bot_dev", live: liveOf(null, [], [agent("fix", "waiting")]) });
  expect(draw(talk, ["dev", "idle"], { bot_dev: [change] })).toEqual([
    "- > b:bot_lead",
    "b:bot_lead > w:bss_chat *",
    "w:bss_chat > t:now *",
    "w:bss_chat > t:past",
    "b:bot_lead > b:bot_dev",
    "b:bot_dev > w:bss_pr *",
    "w:bss_pr > t:fix",
    "b:bot_lead > b:bot_idle",
  ]);
  // Nothing asked yet: the bot alone.
  expect(draw(chat({ turns: [], live: null }))).toEqual(["- > b:bot_lead"]);
});
