import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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
vi.mock("@/lib/workspace-store", async (orig) => ({
  ...(await orig()),
  useWorkspace: () => ({ status: "ready", projects: [{ id: "prj_shop", name: "shop", description: "", icon: null, created_at: T0, resources: [] }, { id: "prj_docs", name: "docs", description: "", icon: null, created_at: T0, resources: [] }], inventory: new Map(), kinds: new Set(), spend: new Map(), staged: {} }),
}));
// The viewer is the card's own person, the one who may answer it.
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", user: null, handle: "ada", admin: false, info: null }) }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: (_: string[], on: typeof stream.on) => ((stream.on = on), true) }));

const { InboxCard } = await import("./needs-you");
const { Composer } = await import("./chat");
const { Schedules } = await import("./schedules");
const { ProfileBody, RepositoryAccess } = await import("./bot-settings");
const { PlatformForm } = await import("./platform-settings");

beforeEach(() => {
  for (const f of [bots.access, bots.setAccess, confirmAccess]) f.mockReset();
  bots.answer.mockReset();
  bots.inbox.mockReset().mockResolvedValue([]);
});

const item = () => ({
  owner: "acme",
  bot: publicBot(),
  request: request({ deadline: T0 + 3600, on_deadline: "default:keep" }),
  subject: { kind: "change" as const, id: "chg_1", repo: "acme/web", number: 12, title: "Retry flaky uploads" },
});

const bot = { ...publicBot(), budget: {}, team: [], credential: "inherit", state: "active", platform: { enabled: true, products: null, projects: null, available: [], reaches: [] } } as unknown as BotRow;

it("grants and revokes a newly available repo, then rechecks who can edit on reopening", async () => {
  const web = { repo: "acme/web", level: "write" };
  const docs = { repo: "acme/docs", level: "read" };
  const selected = { mode: "selected", manage: true, repos: [], available: [web, docs], selection_limit: 200 };
  bots.access.mockResolvedValueOnce({ ...selected, available: [] }).mockResolvedValueOnce(selected).mockResolvedValue({ ...selected, manage: false, available: [] });
  bots.setAccess.mockRejectedValueOnce(new Error("Access changed")).mockImplementation(async (_owner, _handle, rows) => rows);
  const view = render(<RepositoryAccess bot={bot} visible />);
  expect(await screen.findByRole("link", { name: "Add a repository to roll" })).toHaveAttribute("href", "/dashboard/code");
  await userEvent.click(screen.getByRole("button", { name: "Refresh repositories" }));
  const row = within(await screen.findByRole("radiogroup", { name: "Access to acme/web" }));
  expect(within(screen.getByRole("radiogroup", { name: "Access to acme/docs" })).getByRole("radio", { name: "Write" })).toBeDisabled();
  expect(bots.setAccess).not.toHaveBeenCalled();

  const write = row.getByRole("radio", { name: "Write" });
  await userEvent.click(write);
  expect(await screen.findByRole("alert")).toHaveTextContent("Access changed");
  expect(row.getByRole("radio", { name: "Off" })).toBeChecked();
  await userEvent.click(write);
  expect(bots.setAccess).toHaveBeenLastCalledWith("acme", "rev", [web]);
  await waitFor(() => expect(write).toBeChecked());
  await userEvent.click(row.getByRole("radio", { name: "Off" }));
  expect(bots.setAccess).toHaveBeenLastCalledWith("acme", "rev", []);

  view.rerender(<RepositoryAccess bot={bot} visible={false} />);
  view.rerender(<RepositoryAccess bot={bot} visible />);
  expect(await screen.findByRole("switch", { name: "Full access" })).toBeDisabled();
  expect(screen.queryByRole("radio")).toBeNull();
  expect(bots.setAccess).toHaveBeenCalledTimes(3);
});

it("switches a limited bot to Full access and keeps today's levels when restricting it again", async () => {
  const ctx: OwnerContext = {
    owner: "acme", org: true, settings: { effective_default: "owner_plan" } as OwnerBotSettings, pool: null,
    options: { manage: true, homes: [], endpoints: [], repos: [] },
  };
  const repos = [{ repo: "acme/web", level: "write" }, { repo: "acme/docs", level: "read" }];
  bots.schedules.mockResolvedValue([]);
  bots.access.mockResolvedValue({ mode: "selected", manage: true, repos: [], available: repos, selection_limit: 200 });
  bots.setAccess.mockResolvedValue(repos);
  render(<ProfileBody bot={bot} ctx={ctx} viewer="ada" onChanged={vi.fn()} open="access" />);
  const full = await screen.findByRole("switch", { name: "Full access" });
  expect(full).not.toBeChecked();
  await userEvent.click(full);
  expect(bots.setAccess).toHaveBeenCalledExactlyOnceWith("acme", "rev", { mode: "full" });
  await waitFor(() => expect(full).toBeChecked());
  expect(screen.queryByRole("radiogroup", { name: "Access to acme/web" })).toBeNull();
  await userEvent.click(full);
  expect(bots.setAccess).toHaveBeenLastCalledWith("acme", "rev", repos);
  const docs = within(await screen.findByRole("radiogroup", { name: "Access to acme/docs" }));
  expect(docs.getByRole("radio", { name: "Read" })).toBeChecked();
  expect(docs.getByRole("radio", { name: "Write" })).toBeDisabled();
});

it("never silently drops repositories when the list is too large for a selection", async () => {
  const repos = [{ repo: "acme/web", level: "write" }, { repo: "acme/docs", level: "read" }];
  bots.access.mockResolvedValue({ mode: "full", manage: true, repos, available: [], selection_limit: 1 });
  bots.setAccess.mockResolvedValue([]);
  confirmAccess.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  render(<RepositoryAccess bot={bot} visible />);
  const full = await screen.findByRole("switch", { name: "Full access" });
  await userEvent.click(full);
  expect(bots.setAccess).not.toHaveBeenCalled();
  expect(full).toBeChecked();
  await userEvent.click(full);
  expect(bots.setAccess).toHaveBeenCalledExactlyOnceWith("acme", "rev", []);
  expect(await screen.findByRole("radiogroup", { name: "Access to acme/web" })).toBeInTheDocument();
});

it("asks before reducing other saved grants after a role change", async () => {
  const web = { repo: "acme/web", level: "write" };
  const docs = { repo: "acme/docs", level: "read" };
  const old = { repo: "other/old", level: "read" };
  const repos = [web, { ...docs, level: "write" }, old];
  bots.access.mockResolvedValue({ mode: "selected", manage: true, repos, available: [web, docs], selection_limit: 200 });
  bots.setAccess.mockImplementation(async (_owner, _handle, rows) => rows);
  confirmAccess.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  render(<RepositoryAccess bot={bot} visible />);
  const row = within(await screen.findByRole("radiogroup", { name: "Access to acme/web" }));
  await userEvent.click(row.getByRole("radio", { name: "Off" }));
  expect(bots.setAccess).not.toHaveBeenCalled();
  expect(row.getByRole("radio", { name: "Write" })).toBeChecked();
  await userEvent.click(row.getByRole("radio", { name: "Off" }));
  expect(bots.setAccess).toHaveBeenCalledExactlyOnceWith("acme", "rev", [docs]);
  expect(screen.queryByRole("radiogroup", { name: "Access to other/old" })).toBeNull();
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

  it("never answers a card with its own buttons by a number key: 1 on a platform delete does nothing", async () => {
    const del = request({
      kind: "approval",
      platform: {
        approval: "apr_1", tool: "redis_delete_database", product: "redis", action: "delete", resource: "rds_1", outside: false, partial: false,
        call: { does: "Delete a Redis database", method: "DELETE", route: "/v1/redis/databases/{id}", path: "/v1/redis/databases/rds_1", args: null, size: 0, covers: null, because: null },
      },
      title: "@rev asks to: delete redis rds_1 (DELETE /v1/redis/databases/{id}, tool redis_delete_database)",
      body: "delete redis rds_1 (DELETE /v1/redis/databases/{id}, tool redis_delete_database)",
      options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }],
    });
    render(<InboxCard item={{ ...item(), request: del }} now={T0 + 60} onAnswered={vi.fn()} />);
    const card = screen.getByRole("article");
    card.focus();
    fireEvent.keyDown(card, { key: "1" });
    expect(bots.answer).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Yes" })).toBeInTheDocument();
  });

  it("shows a platform card's answers only to its own person: anyone else sees whose yes it waits for", async () => {
    const bobs = request({
      kind: "approval",
      for_user: "bob",
      platform: { approval: "apr_2", tool: "redis_delete_database", product: "redis", action: "delete", resource: "rds_1", outside: false },
      title: "@rev asks to: delete redis rds_1 (DELETE /v1/redis/databases/{id}, tool redis_delete_database)",
      body: "delete redis rds_1 (DELETE /v1/redis/databases/{id}, tool redis_delete_database)",
      options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }],
    });
    render(<InboxCard item={{ ...item(), request: bobs }} now={T0 + 60} onAnswered={vi.fn()} />);
    expect(screen.getByText("Waits for @bob's yes")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Yes" })).toBeNull();
    expect(screen.queryByRole("button", { name: "No" })).toBeNull();
    expect(screen.queryByRole("link", { name: "Open the request" })).toBeNull();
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

  it("says what a paused one waits for and where it works, and saves over the words it showed", async () => {
    const paused = made({ enabled: false, next_run_at: null, repo: "acme/web", rev: 4, untrusted: { what: "an issue" }, note: "Paused: @ada confirms it." });
    bots.schedules.mockResolvedValue([paused]);
    bots.editSchedule.mockResolvedValue(made({ rev: 5 }));
    render(<Schedules bot={rev} manage />);
    expect(await screen.findByText("in acme/web")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Answer" })).toHaveAttribute("href", "/dashboard/bots/acme/rev");
    await userEvent.click(screen.getByRole("button", { name: "Edit: List the flaky tests" }));
    await userEvent.type(screen.getByRole("textbox", { name: "What it's asked" }), " by name");
    // Changed again meanwhile: what's saved is still what the form showed, so the server can refuse it.
    act(() => stream.on!({ type: "bot_routine", routine: { ...paused, rev: 5, updated_at: T0 + 60 } }, "acme"));
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(bots.editSchedule).toHaveBeenCalledWith("acme", "rev", "bsc_1", expect.objectContaining({ message: "List the flaky tests by name", rev: 4 }));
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

it("keeps a bot to the one project picked: its chip can't widen it to every project", async () => {
  const bot = { ...publicBot(), owner: "acme", handle: "rev", platform: { enabled: true, products: null, projects: ["prj_shop"], available: ["redis", "workspace"], reaches: ["redis", "workspace"] } } as unknown as BotRow;
  const onSave = vi.fn().mockResolvedValue(undefined);
  render(<PlatformForm bot={bot} canChange onSave={onSave} />);
  const where = screen.getByRole("group", { name: "Where" });
  const shop = within(where).getByRole("button", { name: "shop" });
  expect(shop).toHaveAttribute("aria-pressed", "true");
  expect(shop).toBeDisabled();
  await userEvent.click(within(where).getByRole("button", { name: "docs" }));
  expect(onSave).toHaveBeenLastCalledWith({ platform: { projects: ["prj_shop", "prj_docs"] } });
});
