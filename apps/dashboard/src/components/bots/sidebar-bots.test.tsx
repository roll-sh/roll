import { act, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRequest, BotRow, Chat, ChatLast, InboxItem } from "@/lib/bots-api";
import { enter, NEW, putOn, resetDesks } from "@/lib/desks";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { liveOf, publicBot, request, session, step, T0, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ inbox: vi.fn(), answer: vi.fn(), bots: vi.fn(), botSessions: vi.fn(), chat: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: vi.fn(() => true) }));
const who = vi.hoisted(() => ({ viewer: {} as Record<string, unknown>, operator: false }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => who.viewer }));
vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig()), useOperatorToken: () => who.operator }));

const { SidebarBots } = await import("./sidebar-bots");
const { RequestChoices, useAnswer } = await import("./request-answer");
const { applyTeamEvent, loadTeam, markChatRead, putTeamChat, resetTeam, useTeamFollow } = await import("@/lib/bots-team");
const { useBotStream } = await import("@/lib/bots-live");
const { resetInbox } = await import("@/lib/bots-inbox");

const bot = (handle: string, over: Partial<BotRow> = {}) =>
  ({ id: `bot_${handle}`, owner: "acme", handle, display_name: handle[0].toUpperCase() + handle.slice(1), avatar: { kind: "generated" }, state: "active", estop: false, busy: 0, display: "done", waiting: null, updated_at: T0, personal: false, home: { kind: "sandbox", size: "small" }, chat: null, reports_to: null, created_at: T0, ...over }) as unknown as BotRow;
const ask: BotRequest = request({ title: "@rev needs your answer", body: "Keep going with the rest?", options: [{ id: "next", label: "Keep going", primary: true }] });
const item: InboxItem = { owner: "acme", bot: publicBot(), request: ask, subject: session().subject };
/** Every bot the section shows, by its link's name ("Rev, 2 unread: …"): a row shows only the face, the name and a number. */
const items = () => within(screen.getByRole("region", { name: "Bots" })).getAllByRole("listitem");
const nameOf = (li: HTMLElement) => within(li).getAllByRole("link")[0].getAttribute("aria-label")!.match(/^\w+/)![0];
const rowOf = (name: string) => items().find((l) => nameOf(l) === name)!;
const said = (name: string) => within(rowOf(name)).getAllByRole("link")[0].getAttribute("aria-label")!;
const order = () => items().map(nameOf);

/** The panel's chat card for a request, as the chat renders it (`useAnswer` and its choices). */
function Card({ r }: { r: BotRequest }) {
  return <RequestChoices answering={useAnswer(r, "acme", () => {})} size="inline" />;
}

beforeEach(() => {
  who.viewer = { status: "signed_in", user: null, handle: "ada" };
  who.operator = false;
  bots.inbox.mockReset().mockResolvedValue([]);
  bots.answer.mockReset().mockResolvedValue({});
  resetInbox();
  resetTeam({ status: "ready", owners: ["acme"], bots: [bot("rev"), bot("fixer"), bot("scribe", { state: "paused" })], sessions: {} });
});

describe("the sidebar's bots", () => {
  it("says whose a bot is, but not where the space is that owner's own", async () => {
    resetOrgs({ status: "ready", orgs: [{ id: "org_1", name: "acme", display_name: "Acme", role: "owner", members: 3 } as Org] });
    act(() => {
      enter(NEW);
      putOn(NEW, "bots", "bot_rev", "org_1", true);
    });
    const { unmount } = render(<SidebarBots />);
    await waitFor(() => expect(said("Rev")).toBe("Rev, Acme"));
    unmount();
    act(() => enter("org_1"));
    render(<SidebarBots />);
    await waitFor(() => expect(said("Rev")).toBe("Rev"));
    resetOrgs();
    resetDesks();
  });

  it("tells the operator's token that bots are a person's, and leads it to signing in as one", () => {
    who.viewer = { status: "signed_in", user: null, handle: null };
    who.operator = true;
    render(<SidebarBots />);
    expect(screen.queryByRole("region", { name: "Bots" })).toBeNull();
    expect(screen.getByRole("link", { name: "Sign in as yourself" })).toHaveAttribute("href", "/dashboard/people?yourself=1");
  });

  it("follows each bot live, a number when it asks, and never moves", async () => {
    render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Fixer", "Rev", "Scribe"]));
    expect(said("Scribe")).toContain("Paused");

    act(() => applyTeamEvent({ type: "bot_session", session: session({ display: "working", updated_at: T0 + 5, live: liveOf(step({ status: "running", arg: "src/retry.ts" })) }) }));
    expect(said("Rev")).toContain("Reading");
    expect(said("Rev")).toContain("src/retry.ts");
    expect(order()).toEqual(["Fixer", "Rev", "Scribe"]);

    // It asks: its question is what the row says, and its number.
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { display: "needs_you", updated_at: T0 + 6 }) }));
    act(() => resetInbox({ status: "ready", items: [item] }));
    expect(said("Rev")).toContain("Asks: Keep going with the rest?");
    expect(rowOf("Rev")).toHaveTextContent("Rev1");

    // Its turn ends: back to a face and a name.
    act(() => resetInbox({ status: "ready", items: [] }));
    act(() => applyTeamEvent({ type: "bot_session", session: session({ open: false, display: "done", updated_at: T0 + 9, turns: [turn({ state: "done" })] }) }));
    expect(said("Rev")).toBe("Rev");
    expect(rowOf("Rev")).toHaveTextContent(/^Rev$/);
    expect(order()).toEqual(["Fixer", "Rev", "Scribe"]);
  });

  it("keeps the order the viewer puts them in", async () => {
    render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Fixer", "Rev", "Scribe"]));
    act(() => void fireEvent.keyDown(within(rowOf("Scribe")).getAllByRole("link")[0], { key: "ArrowUp", altKey: true }));
    expect(order()).toEqual(["Fixer", "Scribe", "Rev"]);
    // A bot made later follows the ones that were placed.
    act(() => applyTeamEvent({ type: "bot", bot: bot("ann", { updated_at: T0 + 1 }) }));
    expect(order()).toEqual(["Fixer", "Scribe", "Rev", "Ann"]);
    localStorage.clear();
  });

  it("says each chat's last line and its unread count until it's read, the last talked with first, and stays in that order", async () => {
    const chat = (text: string, from: ChatLast["from"], at: number, unread: number, by: string | null = null) => ({ id: "bss_c", display: "done" as const, updated_at: at, last: { text, at, from, by }, unread });
    resetTeam({
      status: "ready",
      owners: ["acme"],
      bots: [
        bot("rev", { chat: chat("why does clsx(0) drop the zero?", "me", T0 + 1, 0) }),
        bot("fixer", { chat: chat("Fixed the retry and opened PR #40.", "bot", T0 + 3, 2) }),
        bot("scribe", { role: "Writes the docs." } as Partial<BotRow>),
        bot("docs", { chat: chat("is the retry fix in?", "asked", T0 - 5, 0, "rev") }),
        bot("lead", { chat: chat("Yes, it landed in #40.", "answered", T0 - 9, 0, "fixer") }),
      ],
      sessions: {},
    });
    render(<SidebarBots />);
    const link = (name: string) => within(rowOf(name)).getAllByRole("link")[0];
    await waitFor(() => expect(order()).toEqual(["Fixer", "Rev", "Docs", "Lead", "Scribe"]));
    expect(link("Fixer")).toHaveAccessibleName("Fixer, 2 unread: Fixed the retry and opened PR #40.");
    expect(link("Rev")).toHaveAccessibleName("Rev: You: why does clsx(0) drop the zero?");
    // Another bot's words name it.
    expect(link("Docs")).toHaveAccessibleName("Docs: @rev asked: is the retry fix in?");
    expect(link("Lead")).toHaveAccessibleName("Lead: @fixer answered: Yes, it landed in #40.");
    // Never written to: what it's for.
    expect(link("Scribe")).toHaveAccessibleName("Scribe: Writes the docs.");

    // Read in the panel: the count goes, the line stays.
    act(() => markChatRead("bot_fixer"));
    expect(link("Fixer")).toHaveAccessibleName("Fixer: Fixed the retry and opened PR #40.");

    // While it works, the line is what it's doing.
    act(() => applyTeamEvent({ type: "bot_session", session: session({ display: "working", updated_at: T0 + 5, live: liveOf(step({ status: "running", arg: "src/retry.ts" })) }) }));
    expect(link("Rev")).toHaveAccessibleName(/^Rev: Reading.*src\/retry\.ts/);

    // Neither work nor a new message moves a row.
    act(() => applyTeamEvent({ type: "bot", bot: bot("lead", { updated_at: T0 + 9, chat: chat("Weekly numbers are in.", "bot", T0 + 9, 1) }) }));
    expect(link("Lead")).toHaveAccessibleName("Lead, 1 unread: Weekly numbers are in.");
    expect(order()).toEqual(["Fixer", "Rev", "Docs", "Lead", "Scribe"]);
  });

  it("shows every bot, managers first, and folded says one has something for the viewer", async () => {
    const team = [bot("lead", { can_lead: true, team: ["fixer"] } as Partial<BotRow>), bot("fixer", { reports_to: "lead" } as Partial<BotRow>)];
    resetTeam({ status: "ready", owners: ["acme"], bots: [...["ann", "ben", "cat", "dan", "eve", "fay"].map((h) => bot(h)), ...team], sessions: {} });
    render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Lead", "Ann", "Ben", "Cat", "Dan", "Eve", "Fay", "Fixer"]));

    await userEvent.click(screen.getByRole("button", { name: "Bots" }));
    expect(screen.queryAllByRole("listitem")).toEqual([]);
    expect(screen.queryByRole("img", { name: "A bot has something for you" })).toBeNull();
    const chat = { id: "bss_c", display: "done" as const, updated_at: T0 + 1, last: { text: "Docs are up.", at: T0 + 1, from: "bot" as const, by: null }, unread: 1 };
    act(() => applyTeamEvent({ type: "bot", bot: bot("fixer", { reports_to: "lead", updated_at: T0 + 1, chat }) }));
    expect(screen.getByRole("img", { name: "A bot has something for you" })).toBeInTheDocument();
    localStorage.clear();
  });

  it("drops a request answered in the panel's chat from its bot's row at once", async () => {
    const inbox = Promise.withResolvers<InboxItem[]>();
    bots.inbox.mockReturnValue(inbox.promise);
    const finished = turn({ state: "done", ended_at: T0 + 30 });
    const waiting = session({
      subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null },
      display: "needs_you", waiting_for: "ada", updated_at: T0 + 30, as_of: 1000, turns: [finished], requests: [ask],
      summary: { id: finished.session, active: false, display: "needs_you", updated_at: T0 + 30, as_of: 1000, last: null, unread: 0 },
    });
    const answer = { ...ask, state: "answered" as const, answer: { option: "next", text: null, turn: "btn_2" } };
    bots.answer.mockResolvedValue(answer);
    act(() => {
      resetInbox({ status: "ready" });
      applyTeamEvent({ type: "bot_session", session: waiting });
    });
    render(
      <>
        <SidebarBots />
        <Card r={ask} />
      </>,
    );
    // The bot finished by asking a question. The chat can show it before the inbox does.
    expect(said("Rev")).toContain("Waiting for your reply");
    await act(async () => inbox.resolve([item]));
    await waitFor(() => expect(rowOf("Rev")).toHaveTextContent("Rev1"));
    expect(said("Rev")).toContain("Asks: Keep going with the rest?");

    await userEvent.click(screen.getByRole("button", { name: /Keep going/ }));
    expect(bots.answer).toHaveBeenCalledWith("acme", ask.id, { option: "next", text: null });
    await waitFor(() => expect(rowOf("Rev")).not.toHaveTextContent("Rev1"));
    // The question outlived its turn. Its disappearance doesn't start a new one.
    expect(said("Rev")).not.toMatch(/Waits for|Waiting for|Carrying on|Thinking|Working/);
    act(() => applyTeamEvent({ type: "bot_session", session: { ...waiting, as_of: 1500 } }));
    expect(said("Rev")).not.toContain("Waiting for your reply");
    const active = { id: waiting.id, active: true, display: "thinking" as const, as_of: 2000, updated_at: waiting.updated_at, last: null, unread: 0 };
    const resumed = { ...waiting, display: active.display, summary: active, as_of: 2000, waiting_for: null, requests: [answer], turns: [finished, turn({ id: "btn_2", seq: 2 })] };
    act(() => applyTeamEvent({ type: "bot_session", session: resumed }));
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { as_of: 2000, busy: 1, display: "thinking", chat: active }) }));
    expect(said("Rev")).toContain("Thinking");

    const summary = { id: waiting.id, active: false, display: "done" as const, as_of: 3000, updated_at: waiting.updated_at, last: { text: "All done.", at: waiting.updated_at, from: "bot" as const, by: null }, unread: 0 };
    act(() => putTeamChat("bot_rev", {
      ...resumed, display: "done", as_of: 3000, older: null, fresh: [], read_at: T0, summary,
      turns: [finished, turn({ id: "btn_2", seq: 2, state: "done", ended_at: waiting.updated_at, reply: "All done." })],
    }));
    expect(said("Rev")).toContain("All done.");
    // Both earlier reads and an old empty roster entry can arrive after the reply.
    act(() => applyTeamEvent({ type: "bot_session", session: waiting }));
    act(() => applyTeamEvent({ type: "bot_session", session: resumed }));
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { as_of: 2500, chat: null }) }));
    expect(said("Rev")).toContain("All done.");
    // A real approval can still be open after a turn ends. It takes precedence over the reply.
    const approval = request({ id: "brq_2", kind: "approval", title: "Approve the change?" });
    act(() => resetInbox({ status: "ready", items: [{ ...item, request: approval, subject: waiting.subject }] }));
    expect(said("Rev")).toContain("Asks: Approve the change?");
    act(() => resetInbox({ status: "ready", items: [] }));
    // A new count from the server includes work in other people's chats.
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { as_of: 3500, busy: 1, display: "thinking", chat: summary }) }));
    expect(said("Rev")).toContain("Working");
    act(() => applyTeamEvent({ type: "bot_session", session: { ...resumed, as_of: 4000, summary: { ...active, as_of: 4000 }, turns: [turn({ id: "btn_3", seq: 3 })] } }));
    expect(said("Rev")).toContain("Thinking");
    act(() => applyTeamEvent({ type: "bot_session", session: { ...resumed, as_of: 5000, display: "done", summary: { ...summary, as_of: 5000 }, turns: [turn({ id: "btn_3", seq: 3, state: "done" })] } }));
    expect(said("Rev")).toContain("Working");
    // The owner's copy can omit chat. A stop in that same millisecond still applies.
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { as_of: 3500, chat: undefined, estop: true }) }));
    expect(said("Rev")).toContain("Stopped");
  });

  it("catches up on reconnect and keeps independent work through a late roster read", async () => {
    const active = session({ subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null }, as_of: 1000 });
    const summary = { id: active.id, display: active.display, as_of: 1000, updated_at: T0, last: null, unread: 0 };
    const page = { ...active, summary, fresh: [], older: null, read_at: T0 };
    const working = bot("rev", { busy: 1, display: "thinking", as_of: 1000, chat: summary });
    const done = bot("rev", { as_of: 2000, chat: { ...summary, display: "done", as_of: 2000, last: { text: "Fixed.", from: "bot", at: T0, by: null } } });
    bots.bots.mockResolvedValue([working]);
    bots.botSessions.mockResolvedValue([]);
    bots.chat.mockResolvedValue(page);
    const stream = vi.mocked(useBotStream);
    const follow = renderHook(() => useTeamFollow(["acme"]));
    render(<SidebarBots />);
    await waitFor(() => expect(said("Rev")).toContain("Thinking"));

    stream.mockReturnValue(false);
    follow.rerender();
    bots.bots.mockResolvedValue([done]);
    stream.mockReturnValue(true);
    follow.rerender();
    await waitFor(() => expect(said("Rev")).toContain("Fixed."));

    const late = Promise.withResolvers<Chat>();
    bots.bots.mockResolvedValue([working]);
    bots.chat.mockReturnValue(late.promise);
    const loading = loadTeam(["acme"]);
    await waitFor(() => expect(bots.chat).toHaveBeenCalledTimes(2));
    const review = session({ id: "bss_review", display: "working", live: liveOf(step({ status: "running" })) });
    act(() => applyTeamEvent({ type: "bot_session", session: review }));
    await act(async () => {
      late.resolve(page);
      await loading;
    });
    expect(said("Rev")).toContain("Reading");
    act(() => applyTeamEvent({ type: "bot_session", session: { ...review, display: "needs_you", waiting_for: "lee", turns: [turn({ state: "waiting" })] } }));
    expect(said("Rev")).toContain("Waits for @lee");
    act(() => applyTeamEvent({ type: "bot_session", session: { ...review, display: "done", updated_at: T0 + 1 } }));
    expect(said("Rev")).toContain("Fixed.");
  });
});
