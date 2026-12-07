import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRow, Chat } from "@/lib/bots-api";
import { session, T0, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ chat: vi.fn(), readChat: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: () => true }));

const { useChat } = await import("./use-chat");
const { ChatTranscript } = await import("./chat");
const { MarkStateProvider } = await import("../mark-state");

const rev = { id: "bot_rev", owner: "acme", handle: "rev", display_name: "Rev", avatar: { kind: "generated" }, chat: null } as unknown as BotRow;
const summary = { id: "bss_c", display: "done" as const, updated_at: T0 + 60, last: { text: "Fixed.", at: T0 + 60, from: "bot" as const }, unread: 1 };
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

function Open() {
  const c = useChat(rev, "ada");
  if (!c.chat) return <p>Loading</p>;
  return <ChatTranscript ctx={{ owner: "acme", handle: "rev", chat: c.chat, plan: { turn: null, items: [] }, routine: () => null }} fresh={c.chat.fresh} empty={<p>Say hi</p>} start={null} />;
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
