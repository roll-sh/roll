import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { publicBot, request, T0 } from "@/test/bots";

const bots = vi.hoisted(() => ({ answer: vi.fn(), inbox: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));

const { InboxCard } = await import("./needs-you");
const { Composer } = await import("./chat");

beforeEach(() => {
  bots.answer.mockReset();
  bots.inbox.mockReset().mockResolvedValue([]);
});

const item = () => ({
  owner: "acme",
  bot: publicBot(),
  request: request({ deadline: T0 + 3600, on_deadline: "default:keep" }),
  subject: { kind: "change" as const, id: "chg_1", repo: "acme/web", number: 12, title: "Retry flaky uploads" },
});

describe("Needs you", () => {
  it("answers a request with one press, or its number key on the focused card", async () => {
    bots.answer.mockResolvedValue(request({ state: "answered" }));
    const onAnswered = vi.fn();
    const { unmount } = render(<InboxCard item={item()} now={T0 + 60} onAnswered={onAnswered} />);
    expect(screen.getByText(/it goes with “Keep it”/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /^Drop it/ }));
    expect(bots.answer).toHaveBeenCalledWith("acme", "brq_1", { option: "drop", text: null });
    await waitFor(() => expect(onAnswered).toHaveBeenCalledWith(expect.objectContaining({ owner: "acme" }), "Drop it"));
    unmount();

    bots.answer.mockClear();
    render(<InboxCard item={item()} now={T0 + 60} onAnswered={vi.fn()} />);
    const card = screen.getByRole("article");
    card.focus();
    fireEvent.keyDown(card, { key: "1" });
    expect(bots.answer).toHaveBeenCalledWith("acme", "brq_1", { option: "keep", text: null });
  });

  it("keeps the card, saying why, when the answer fails", async () => {
    bots.answer.mockRejectedValue(new Error("request already answered"));
    const onAnswered = vi.fn();
    render(<InboxCard item={item()} now={T0 + 60} onAnswered={onAnswered} />);
    await userEvent.click(screen.getByRole("button", { name: /^Keep it/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Someone answered it already");
    expect(onAnswered).not.toHaveBeenCalled();
  });
});

describe("the composer while a bot works", () => {
  it("queues on Enter and interrupts on ⌘Enter", async () => {
    const onSend = vi.fn();
    const onInterrupt = vi.fn();
    render(<Composer running onSend={onSend} onInterrupt={onInterrupt} placeholder="Message" label="Message @rev" />);
    const box = screen.getByRole("textbox", { name: "Message @rev" });
    await userEvent.type(box, "also check the docs{Enter}");
    expect(onSend).toHaveBeenCalledWith("also check the docs");
    expect(onInterrupt).not.toHaveBeenCalled();
    expect(await screen.findByText(/Queued/)).toBeInTheDocument();
    await userEvent.type(box, "stop, wrong branch{Meta>}{Enter}{/Meta}");
    expect(onInterrupt).toHaveBeenCalledWith("stop, wrong branch");
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(await screen.findByText(/Interrupted/)).toBeInTheDocument();
  });
});
