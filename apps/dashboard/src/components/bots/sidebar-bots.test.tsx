import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRequest, BotRow, InboxItem } from "@/lib/bots-api";
import { liveOf, publicBot, request, session, step, T0, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ inbox: vi.fn(), answer: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "ada" }) }));

const { SidebarBots } = await import("./sidebar-bots");
const { RequestChoices, useAnswer } = await import("./request-answer");
const { applyTeamEvent, resetTeam } = await import("@/lib/bots-team");
const { resetInbox } = await import("@/lib/bots-inbox");

const bot = (handle: string, over: Partial<BotRow> = {}) =>
  ({ id: `bot_${handle}`, owner: "acme", handle, display_name: handle[0].toUpperCase() + handle.slice(1), avatar: { kind: "generated" }, state: "active", estop: false, busy: 0, display: "done", waiting: null, updated_at: T0, personal: false, ...over }) as unknown as BotRow;
const ask: BotRequest = request({ title: "@rev needs your answer", body: "Keep going with the rest?", options: [{ id: "next", label: "Keep going", primary: true }] });
const item: InboxItem = { owner: "acme", bot: publicBot(), request: ask, subject: session().subject };
const rowOf = (name: string) => within(screen.getByRole("region", { name: "Bots" })).getAllByRole("listitem").find((l) => l.textContent?.startsWith(name))!;
const order = () => within(screen.getByRole("region", { name: "Bots" })).getAllByRole("listitem").map((l) => l.textContent?.match(/^[A-Z][a-z]+/)?.[0]);

/** The panel's chat card for a request, as the chat renders it (`useAnswer` and its choices). */
function Card({ r }: { r: BotRequest }) {
  return <RequestChoices answering={useAnswer(r, "acme", () => {})} size="inline" />;
}

beforeEach(() => {
  bots.inbox.mockReset().mockResolvedValue([]);
  bots.answer.mockReset().mockResolvedValue({});
  resetInbox();
  resetTeam({ status: "ready", owners: ["acme"], bots: [bot("rev"), bot("fixer"), bot("scribe", { state: "paused" })], sessions: {} });
});

describe("the sidebar's bots", () => {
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
