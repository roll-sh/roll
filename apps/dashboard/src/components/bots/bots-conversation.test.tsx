import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { comment, mentionable, request, session, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ mentionable: vi.fn(), answer: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));

const { MentionTextarea } = await import("./mention-list");
const { TrackingComment } = await import("./tracking-comment");

beforeEach(() => {
  bots.mentionable.mockReset();
  bots.answer.mockReset();
});

function Box() {
  const [value, setValue] = useState("");
  return <MentionTextarea value={value} onValue={setValue} repo="acme/web" aria-label="Comment" />;
}

describe("summoning a bot", () => {
  it("lists the bots above the people and puts the chosen one in from the keyboard", async () => {
    bots.mentionable.mockResolvedValue([
      { kind: "person", name: "ana", display_name: "Ana", avatar: null, hold: null },
      mentionable({ name: "rev", display_name: "Rev", id: "bot_rev", owner: "acme" }),
      mentionable({ name: "fixer", display_name: "Fixer", id: "bot_fixer", owner: "acme" }),
    ]);
    render(<Box />);
    const box = screen.getByRole("combobox", { name: "Comment" });
    await userEvent.type(box, "Can you look @");
    const list = await screen.findByRole("listbox");
    expect(within(list).getAllByRole("option").map((o) => o.textContent)).toEqual([
      expect.stringContaining("Rev"),
      expect.stringContaining("Fixer"),
      expect.stringContaining("Ana"),
    ]);
    await userEvent.keyboard("{ArrowDown}{Enter}");
    expect(box).toHaveValue("Can you look @fixer ");
    await waitFor(() => expect(screen.queryByRole("listbox")).toBeNull());
  });

  it("answers the bot's question with one press, by the person it asks", async () => {
    bots.answer.mockResolvedValue(request({ state: "answered" }));
    const onChanged = vi.fn();
    const s = session({ display: "needs_you", turns: [turn({ state: "waiting" })], requests: [request()], tracking: "cmt_t" });
    const own = comment({ id: "cmt_t", author: { kind: "bot", bot: "bot_rev", handle: "rev", owner: "acme" }, tracking: true });
    const { rerender } = render(<TrackingComment comment={own} session={s} now={s.created_at + 30} viewer={{ handle: "grace", writer: true }} org onChanged={onChanged} />);
    // Someone else sees who it waits for, and no buttons.
    expect(screen.queryByRole("button", { name: "Keep it" })).toBeNull();
    expect(screen.getByText(/Waiting for/)).toHaveTextContent("Waiting for @ada");
    rerender(<TrackingComment comment={own} session={s} now={s.created_at + 30} viewer={{ handle: "ada", writer: true }} org onChanged={onChanged} />);
    await userEvent.click(screen.getByRole("button", { name: "Keep it" }));
    expect(bots.answer).toHaveBeenCalledWith("acme", "brq_1", { option: "keep", text: null });
    expect(onChanged).toHaveBeenCalled();
  });
});

describe("a turn held on its budget", () => {
  it("says why in the bot's words and offers raising the budget, which opens its budget setting", async () => {
    const held = turn({
      state: "held",
      reason: "budget",
      reason_text: "@rev has used its $50.00 for December. An admin can raise it in @rev → Budget.",
      resume_at: null,
      started_at: null,
    });
    const s = session({ display: "blocked", turns: [held], tracking: "cmt_t" });
    const own = comment({ id: "cmt_t", author: { kind: "bot", bot: "bot_rev", handle: "rev", owner: "acme" }, tracking: true });
    render(<TrackingComment comment={own} session={s} now={s.created_at + 30} viewer={{ handle: "ada", writer: true }} org onChanged={() => {}} />);
    // The line says why; opened, the turn offers raising it.
    const line = screen.getByRole("button", { name: /has used its \$50\.00 for December/ });
    if (line.getAttribute("aria-expanded") === "false") await userEvent.click(line);
    expect(await screen.findByRole("link", { name: "Raise the budget" })).toHaveAttribute("href", "/dashboard/bots/acme/rev?settings=advanced");
  });
});
