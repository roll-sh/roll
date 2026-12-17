import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/code-call";
import type { BotRow, OwnerBotSettings } from "@/lib/bots-api";
import type { OwnerContext } from "./owner-context";
import { publicBot, request, T0 } from "@/test/bots";

const bots = vi.hoisted(() => ({ answer: vi.fn(), inbox: vi.fn(), schedules: vi.fn(), addSchedule: vi.fn(), editSchedule: vi.fn(), runSchedule: vi.fn(), access: vi.fn(), setAccess: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
const confirmAccess = vi.hoisted(() => vi.fn());
vi.mock("@/components/confirm-dialog", async (orig) => ({ ...(await orig()), confirmAction: confirmAccess }));
// The owner's stream, as a handler the test calls.
const stream = vi.hoisted(() => ({ on: null as null | ((ev: import("@/lib/bots-events").BotLiveEvent, owner: string) => void) }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: (_: string[], on: typeof stream.on) => ((stream.on = on), true) }));

const { InboxCard } = await import("./needs-you");
const { Composer } = await import("./chat");
const { Schedules } = await import("./schedules");
const { ProfileBody } = await import("./bot-settings");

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

it("matches repo access only after confirmation and preserves other grants", async () => {
  const bot = { ...publicBot(), budget: {}, team: [], credential: "inherit", state: "active", platform: { enabled: true, products: null, projects: null, available: [], reaches: [] } } as unknown as BotRow;
  const ctx: OwnerContext = {
    owner: "acme", org: true, settings: { effective_default: "owner_plan" } as OwnerBotSettings, pool: null,
    options: { manage: true, homes: [], endpoints: [], repos: [{ repo: "acme/web", level: "write" }, { repo: "acme/docs", level: "read" }] },
  };
  const other = { repo: "acme/app", level: "read" };
  bots.schedules.mockResolvedValue([]);
  bots.access.mockResolvedValue([{ repo: "acme/web", level: "read" }, other]);
  bots.setAccess.mockImplementation(async (_owner, _handle, rows) => rows);
  confirmAccess.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  render(<ProfileBody bot={bot} ctx={ctx} viewer="ada" onChanged={vi.fn()} open="access" />);
  const match = await screen.findByRole("button", { name: "Match my repo access" });
  await userEvent.click(match);
  expect(bots.setAccess).not.toHaveBeenCalled();
  await userEvent.click(match);
  expect(bots.setAccess).toHaveBeenCalledExactlyOnceWith("acme", "rev", [{ repo: "acme/web", level: "write" }, other, { repo: "acme/docs", level: "read" }]);
  await waitFor(() => expect(match).not.toBeInTheDocument());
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

  it("answers a request with choices in words alone", async () => {
    bots.answer.mockResolvedValue(request({ state: "answered" }));
    const onAnswered = vi.fn();
    render(<InboxCard item={item()} now={T0 + 60} onAnswered={onAnswered} />);
    await userEvent.type(screen.getByRole("textbox", { name: "Answer @rev in words" }), "Keep it, but only on main{Enter}");
    expect(bots.answer).toHaveBeenCalledWith("acme", "brq_1", { text: "Keep it, but only on main" });
    await waitFor(() => expect(onAnswered).toHaveBeenCalled());
  });

  it("keeps the card, saying why, when the answer fails", async () => {
    bots.answer.mockRejectedValue(new ApiError("This request was already answered.", 409, { error: "This request was already answered.", code: "answered" }));
    const onAnswered = vi.fn();
    const { unmount } = render(<InboxCard item={item()} now={T0 + 60} onAnswered={onAnswered} />);
    await userEvent.click(screen.getByRole("button", { name: /^Keep it/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Someone answered it already");
    expect(onAnswered).not.toHaveBeenCalled();
    unmount();

    // The provider's own approval, approved in one press while the bot's home is offline: nothing was sent, so it stays to answer again.
    const offline = "@rev's home is offline, so the answer wasn't sent. The question stays open: answer it again once the home is back.";
    bots.answer.mockReset().mockRejectedValue(new ApiError(offline, 503, { error: offline, code: "home_offline" }));
    const approval = request({
      kind: "approval",
      thread_request: "req_1",
      title: "@rev asks to go ahead: Run `pnpm test`",
      body: "Run `pnpm test`\n\n```\npnpm test\n```",
      options: [
        { id: "accept", label: "Approve", primary: true },
        { id: "accept_for_session", label: "Approve for this session", primary: false },
        { id: "decline", label: "Deny", primary: false },
        { id: "cancel", label: "Deny and stop", primary: false },
      ],
    });
    render(<InboxCard item={{ ...item(), request: approval }} now={T0 + 60} onAnswered={onAnswered} />);
    await userEvent.click(screen.getByRole("button", { name: /^Approve$/ }));
    expect(bots.answer).toHaveBeenCalledWith("acme", "brq_1", { option: "accept", text: null });
    expect(await screen.findByRole("alert")).toHaveTextContent("answer it again once the home is back");
    expect(screen.getByRole("button", { name: /^Approve$/ })).toBeEnabled();
    expect(onAnswered).not.toHaveBeenCalled();
  });
});

describe("the composer while a bot works", () => {
  it("sends on Enter, which steers it at its next step (there's no interrupt)", async () => {
    const onSend = vi.fn();
    render(<Composer running onSend={onSend} placeholder="Message" label="Message @rev" />);
    const box = screen.getByRole("textbox", { name: "Message @rev" });
    await userEvent.type(box, "also check the docs{Enter}");
    expect(onSend).toHaveBeenCalledWith("also check the docs");
    expect(await screen.findByText(/reads it after this step/)).toBeInTheDocument();
    await userEvent.type(box, "wrong branch{Meta>}{Enter}{/Meta}");
    expect(onSend).toHaveBeenLastCalledWith("wrong branch");
    expect(onSend).toHaveBeenCalledTimes(2);
  });
});

describe("a bot's schedules", () => {
  const rev = { id: "bot_rev", owner: "acme", handle: "rev", estop: false } as import("@/lib/bots-api").BotRow;
  const made = (over: Partial<import("@/lib/bots-api").ScheduledAsk> = {}) => ({ id: "bsc_1", bot: "bot_rev", message: "List the flaky tests", cron: "0 9 * * 1-5", timezone: "UTC", enabled: true, next_run_at: T0 + 3600, last: null, note: null, repo: null, standing: [], waiting: null, created_by: "ada", created_at: T0, updated_at: T0, ...over }) as import("@/lib/bots-api").ScheduledAsk;

  it("adds one that asks every weekday by default, then pauses it", async () => {
    bots.schedules.mockResolvedValue([]);
    bots.addSchedule.mockResolvedValue(made());
    bots.editSchedule.mockResolvedValue(made({ enabled: false, next_run_at: null }));
    render(<Schedules bot={rev} manage />);
    await userEvent.click(await screen.findByRole("button", { name: "New routine" }));
    await userEvent.type(screen.getByRole("textbox", { name: "What it's asked" }), "List the flaky tests");
    await userEvent.click(screen.getByRole("button", { name: "Add routine" }));
    expect(bots.addSchedule).toHaveBeenCalledWith("acme", "rev", expect.objectContaining({ message: "List the flaky tests", cron: "0 9 * * 1-5", enabled: true }));
    expect(await screen.findByText(/Every weekday at 9:00/)).toBeInTheDocument();

    await userEvent.click(screen.getByRole("switch", { name: "On: List the flaky tests" }));
    expect(bots.editSchedule).toHaveBeenCalledWith("acme", "rev", "bsc_1", { enabled: false });
    await waitFor(() => expect(screen.getByRole("switch", { name: "On: List the flaky tests" })).toHaveAttribute("aria-checked", "false"));
    expect(screen.getByText("Paused")).toBeInTheDocument();
  });

  it("runs one now and links its chat", async () => {
    bots.schedules.mockResolvedValue([made()]);
    bots.runSchedule.mockResolvedValue({ id: "btn_9", session: "bss_9", state: "queued" });
    render(<Schedules bot={rev} manage />);
    await userEvent.click(await screen.findByRole("button", { name: "Run now: List the flaky tests" }));
    expect(bots.runSchedule).toHaveBeenCalledWith("acme", "rev", "bsc_1");
    expect(await screen.findByRole("link", { name: "Open the chat" })).toHaveAttribute("href", "/dashboard/bots/acme/rev");
  });

  it("follows its runs live: a night's run that waits on someone says who and what, and a removed one goes", async () => {
    bots.schedules.mockResolvedValue([made()]);
    render(<Schedules bot={rev} manage />);
    await screen.findByText("List the flaky tests");
    act(() => stream.on!({ type: "bot_routine", routine: made({ updated_at: T0 + 60, waiting: { on: "ada", request: "brq_9", what: "Deploy web to production" } }) }, "acme"));
    expect(screen.getByText(/Waits on @ada: Deploy web to production/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Answer" })).toHaveAttribute("href", "/dashboard/bots/acme/rev");
    act(() => stream.on!({ type: "bot_routine", routine: { id: "bsc_1", bot: "bot_rev", deleted: true } }, "acme"));
    expect(screen.queryByText("List the flaky tests")).toBeNull();
  });
});
