import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRow, Chat } from "@/lib/bots-api";
import { logOf, session, step, T0, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ chat: vi.fn(), readChat: vi.fn(), undoAction: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: () => true }));

const { useChat } = await import("./use-chat");
const { ChatTranscript } = await import("./chat");
const { MarkStateProvider } = await import("../mark-state");

const rev = { id: "bot_rev", owner: "acme", handle: "rev", display_name: "Rev", avatar: { kind: "generated" }, chat: null } as unknown as BotRow;
const summary = { id: "bss_c", display: "done" as const, updated_at: T0 + 60, last: { text: "Fixed.", at: T0 + 60, from: "bot" as const, by: null }, unread: 1 };
const chat = (): Chat =>
  ({
    ...session({ id: "bss_c", subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null }, open: true, display: "done", updated_at: T0 + 60 }),
    turns: [
      turn({ id: "btn_42", seq: 42, session: "bss_c", origin: "chat", message: "is the retry test flaky?", state: "done", reply: "It was. Fixed.", ended_at: T0 + 10 }),
      turn({ id: "btn_43", seq: 43, session: "bss_c", origin: "chat", message: "something else now", state: "done", reply: "Sure.", created_at: T0 + 50, ended_at: T0 + 60 }),
    ],
    older: null,
    fresh: [{ at: T0 + 40, after: 42 }],
    read_at: T0,
    summary,
  }) as unknown as Chat;

const changed = vi.fn();
function Open() {
  const c = useChat(rev, "ada");
  if (!c.chat) return <p>Loading</p>;
  return <ChatTranscript ctx={{ owner: "acme", handle: "rev", chat: c.chat, plan: { turn: null, items: [] }, routine: () => null, onChanged: changed }} fresh={c.chat.fresh} empty={<p>Say hi</p>} start={null} />;
}
const show = () =>
  render(
    <MarkStateProvider>
      <Open />
    </MarkStateProvider>,
  );
const visibility = (v: "visible" | "hidden") => Object.defineProperty(document, "visibilityState", { value: v, configurable: true });

beforeEach(() => {
  bots.chat.mockReset().mockImplementation(async () => chat());
  bots.readChat.mockReset().mockResolvedValue(null);
  bots.undoAction.mockReset();
  changed.mockReset();
  visibility("visible");
});
afterEach(() => visibility("visible"));

describe("a bot's one chat", () => {
  it("reads as one conversation, with a quiet line where the person started fresh", async () => {
    show();
    const items = await screen.findAllByRole("listitem");
    const at = (text: string | RegExp) => items.findIndex((i) => (typeof text === "string" ? i.textContent?.includes(text) : !!i.querySelector('[role="separator"]')));
    expect(at("is the retry test flaky?")).toBeGreaterThanOrEqual(0);
    expect(at(/fresh/)).toBeGreaterThan(at("is the retry test flaky?"));
    expect(at("something else now")).toBeGreaterThan(at(/fresh/));
    expect(screen.getByRole("separator", { name: "Started fresh" })).toBeInTheDocument();
  });

  it("is marked read only while it's open and the tab shows", async () => {
    visibility("hidden");
    show();
    await screen.findAllByRole("listitem");
    expect(bots.readChat).not.toHaveBeenCalled();

    visibility("visible");
    act(() => void document.dispatchEvent(new Event("visibilitychange")));
    await waitFor(() => expect(bots.readChat).toHaveBeenCalledWith("acme", "rev"));
  });
});

describe("a turn's answer", () => {
  it("reads as done once its report is in: the answer as markdown, no caret, its work folded above it", async () => {
    const report = { status: "done" as const, summary: "**What's the feature?**\n\n1. Who it's for", changed: null, left: [] };
    bots.chat.mockImplementation(async () => ({
      ...chat(),
      fresh: [],
      turns: [turn({ id: "btn_1", session: "bss_c", origin: "chat", message: "Plan a feature", state: "running", started_at: T0, report, reply: report.summary })],
      logs: [logOf([step({ id: "st_1", kind: "roll", arg: "list_repos", status: "done", started_at: T0 + 1, ended_at: T0 + 2 })])],
    }));
    const { container } = show();
    expect(await screen.findByText("What's the feature?")).toHaveProperty("tagName", "STRONG");
    expect(container.textContent).not.toContain("**");
    expect(container.querySelector(".caret, .shimmer")).toBeNull();
    const fold = screen.getByRole("button", { name: /^Worked/ });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(fold);
    expect(await screen.findByText("Listed repos")).toBeInTheDocument();
  });
});

describe("bots working together in the chat", () => {
  const withTurns = (...turns: ReturnType<typeof turn>[]) => bots.chat.mockImplementation(async () => ({ ...chat(), turns, fresh: [] }));

  it("reads another bot's message as that bot's, and the answers coming back as theirs, never as the person's", async () => {
    withTurns(
      turn({ id: "btn_1", seq: 1, session: "bss_c", origin: "exchange", relayed_by: "fixer", asked_by: "ada", message: "Can you review the retry fix?", state: "done", reply: "Looks right.", ended_at: T0 + 5 }),
      turn({ id: "btn_2", seq: 2, session: "bss_c", origin: "bot", asked_by: "ada", message: "[From @fixer · answered]\nMerged it.", state: "done", reply: "Good.", created_at: T0 + 20, ended_at: T0 + 30 }),
    );
    show();
    const asked = await screen.findByRole("group", { name: "@fixer asked" });
    expect(within(asked).getByText("Can you review the retry fix?")).toBeInTheDocument();
    expect(within(asked).getByRole("link", { name: "@fixer" })).toHaveAttribute("href", "/dashboard/bots/acme/fixer");
    expect(screen.getByText(/answered/)).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "You said" })).toBeNull();
  });

  it("puts a change back with a receipt's Undo, and reads the chat again when it was already undone", async () => {
    const action = (id: string, text: string) => ({ id, kind: "bot.paused" as const, target: "bot_ivy", text, at: T0 + 3, undone_at: null, undoable: true });
    withTurns(turn({ id: "btn_1", seq: 1, session: "bss_c", origin: "chat", message: "pause ivy and quill", state: "done", reply: "Paused both.", actions: [action("bac_1", "Paused @ivy"), action("bac_2", "Paused @quill")], ended_at: T0 + 5 }));
    bots.undoAction.mockResolvedValueOnce({ ...action("bac_1", "Paused @ivy"), undone_at: T0 + 9, undoable: false });
    show();
    const receipts = await screen.findByRole("list", { name: "What it changed" });
    const [ivy, quill] = within(receipts).getAllByRole("listitem");
    await userEvent.click(within(ivy).getByRole("button", { name: "Undo" }));
    expect(bots.undoAction).toHaveBeenCalledWith("acme", "rev", "bac_1");
    expect(await within(ivy).findByText("Undone")).toBeInTheDocument();

    const { ApiError } = await import("@/lib/code-call");
    bots.undoAction.mockRejectedValueOnce(new ApiError("already undone", 409, { code: "undone" }));
    changed.mockClear();
    await userEvent.click(within(quill).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(changed).toHaveBeenCalled());
    expect(within(quill).queryByText(/already undone/)).toBeNull();
  });
});
