import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRequest, BotRow, ChatLast, InboxItem } from "@/lib/bots-api";
import { liveOf, publicBot, request, session, step, T0, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ inbox: vi.fn(), answer: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
const who = vi.hoisted(() => ({ viewer: {} as Record<string, unknown>, operator: false }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => who.viewer }));
vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig()), useOperatorToken: () => who.operator }));

const { SidebarBots } = await import("./sidebar-bots");
const { RequestChoices, useAnswer } = await import("./request-answer");
const { applyTeamEvent, markChatRead, resetTeam } = await import("@/lib/bots-team");
const { resetInbox } = await import("@/lib/bots-inbox");

const bot = (handle: string, over: Partial<BotRow> = {}) =>
  ({ id: `bot_${handle}`, owner: "acme", handle, display_name: handle[0].toUpperCase() + handle.slice(1), avatar: { kind: "generated" }, state: "active", estop: false, busy: 0, display: "done", waiting: null, updated_at: T0, personal: false, home: { kind: "sandbox", size: "small" }, chat: null, ...over }) as unknown as BotRow;
const ask: BotRequest = request({ title: "@rev needs your answer", body: "Keep going with the rest?", options: [{ id: "next", label: "Keep going", primary: true }] });
const item: InboxItem = { owner: "acme", bot: publicBot(), request: ask, subject: session().subject };
const rowOf = (name: string) => within(screen.getByRole("region", { name: "Bots" })).getAllByRole("listitem").find((l) => l.textContent?.startsWith(name))!;
const order = () => within(screen.getByRole("region", { name: "Bots" })).getAllByRole("listitem").map((l) => l.textContent?.match(/^[A-Z][a-z]+/)?.[0]);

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
  it("tells the operator's token that bots are a person's, and leads it to signing in as one", () => {
    who.viewer = { status: "signed_in", user: null, handle: null };
    who.operator = true;
    render(<SidebarBots />);
    expect(screen.queryByRole("region", { name: "Bots" })).toBeNull();
    expect(screen.getByRole("link", { name: "Sign in as yourself" })).toHaveAttribute("href", "/dashboard/people?yourself=1");
  });

  it("follows each bot live: what it's doing, asking first, off last", async () => {
    render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Fixer", "Rev", "Scribe"]));
    expect(rowOf("Scribe")).toHaveTextContent("Paused");

    act(() => applyTeamEvent({ type: "bot_session", session: session({ display: "working", updated_at: T0 + 5, live: liveOf(step({ status: "running", arg: "src/retry.ts" })) }) }));
    expect(rowOf("Rev")).toHaveTextContent("Reading");
    expect(rowOf("Rev")).toHaveTextContent("src/retry.ts");
    expect(order()).toEqual(["Rev", "Fixer", "Scribe"]);

    // It asks: on top, its question in its line, the count in the header.
    act(() => applyTeamEvent({ type: "bot", bot: bot("rev", { display: "needs_you", updated_at: T0 + 6 }) }));
    act(() => resetInbox({ status: "ready", items: [item] }));
    expect(rowOf("Rev")).toHaveTextContent("Asks: Keep going with the rest?");
    expect(screen.getByLabelText("1 waiting for you")).toBeInTheDocument();

    // Its turn ends: back to idle, no line.
    act(() => resetInbox({ status: "ready", items: [] }));
    act(() => applyTeamEvent({ type: "bot_session", session: session({ open: false, display: "done", updated_at: T0 + 9, turns: [turn({ state: "done" })] }) }));
    expect(rowOf("Rev")).not.toHaveTextContent(/Reading|Asks/);
    expect(order()).toEqual(["Fixer", "Rev", "Scribe"]);
  });

  it("reads like a messenger: each chat's last line, newest first, its unread count until it's read, what it's doing while it works", async () => {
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
  });

  it("groups a manager's team under it, and folds it away until it's shown again", async () => {
    try {
      localStorage.removeItem("roll.bots.folded");
    } catch {}
    resetTeam({
      status: "ready",
      owners: ["acme"],
      bots: [bot("lead", { can_lead: true, team: ["fixer", "scribe"] } as Partial<BotRow>), bot("rev"), bot("fixer", { reports_to: "lead" } as Partial<BotRow>), bot("scribe", { reports_to: "lead" } as Partial<BotRow>)],
      sessions: {},
    });
    const first = render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Lead", "Fixer", "Scribe", "Rev"]));
    expect(within(rowOf("Lead")).getByLabelText("a team of 2")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Hide Lead's team" }));
    expect(order()).toEqual(["Lead", "Rev"]);
    expect(within(rowOf("Lead")).getByLabelText("a team of 2")).toBeInTheDocument();

    // Folded stays folded the next time the sidebar shows.
    first.unmount();
    render(<SidebarBots />);
    await waitFor(() => expect(order()).toEqual(["Lead", "Rev"]));
    await userEvent.click(screen.getByRole("button", { name: "Show Lead's team" }));
    expect(order()).toEqual(["Lead", "Fixer", "Scribe", "Rev"]);
  });

  it("drops a request answered in the panel's chat from Needs you at once", async () => {
    bots.inbox.mockResolvedValue([item]);
    act(() => applyTeamEvent({ type: "bot_session", session: session({ display: "needs_you", waiting_for: "ada", updated_at: T0 + 5, requests: [ask] }) }));
    render(
      <>
        <SidebarBots />
        <Card r={ask} />
      </>,
    );
    expect(await screen.findByLabelText("1 waiting for you")).toBeInTheDocument();
    expect(rowOf("Rev")).toHaveTextContent("Asks: Keep going with the rest?");

    await userEvent.click(screen.getByRole("button", { name: /Keep going/ }));
    expect(bots.answer).toHaveBeenCalledWith("acme", ask.id, { option: "next", text: null });
    await waitFor(() => expect(screen.queryByLabelText("1 waiting for you")).not.toBeInTheDocument());
    // Not "waits for @ada": she just answered; it carries on.
    expect(rowOf("Rev")).toHaveTextContent("Carrying on");
  });
});
