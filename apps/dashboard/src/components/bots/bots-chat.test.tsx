import { act, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRow, Chat, PlatformCall, SessionView } from "@/lib/bots-api";
import { logOf, request, session, step, T0, turn } from "@/test/bots";
import { forgetDrafts } from "@/lib/drafts";
import type { OwnerContext } from "./owner-context";
import { applyTeamEvent, chatChanged, putTeamChat, resetTeam, teamRow, useTeam } from "@/lib/bots-team";
import { useBotStream } from "@/lib/bots-live";

const bots = vi.hoisted(() => ({ chat: vi.fn(), readChat: vi.fn(), undoAction: vi.fn(), say: vi.fn(), answer: vi.fn(), instructions: vi.fn(), schedules: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: vi.fn(() => true) }));
// The viewer is the card's own person, the one who may answer it.
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", user: null, handle: "ada", admin: false, info: null }) }));

const { useChat } = await import("./use-chat");
const { ChatTranscript } = await import("./chat");
const { Conversation } = await import("./teammate");
const { MarkStateProvider } = await import("../mark-state");

const rev = { id: "bot_rev", owner: "acme", handle: "rev", display_name: "Rev", state: "active", avatar: { kind: "generated" }, chat: null } as unknown as BotRow;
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
const openAccess = vi.fn();
function Open({ composer }: { composer: boolean }) {
  const c = useChat(rev, "ada");
  if (composer) return <Conversation bot={rev} c={c} ctx={{ settings: {}, options: { manage: true } } as unknown as OwnerContext} form="dock" onAccess={openAccess} />;
  if (!c.chat) return <p>Loading</p>;
  return <ChatTranscript ctx={{ owner: "acme", handle: "rev", chat: c.chat, plan: { turn: null, items: [] }, routine: () => null, onChanged: changed }} fresh={c.chat.fresh} empty={<p>Say hi</p>} start={null} />;
}
const show = (composer = false) =>
  render(
    <MarkStateProvider>
      <Open composer={composer} />
    </MarkStateProvider>,
  );
const visibility = (v: "visible" | "hidden") => Object.defineProperty(document, "visibilityState", { value: v, configurable: true });

beforeEach(() => {
  forgetDrafts("bot-message:");
  bots.say.mockReset();
  bots.answer.mockReset();
  bots.chat.mockReset().mockImplementation(async () => chat());
  bots.readChat.mockReset().mockResolvedValue(null);
  bots.undoAction.mockReset();
  changed.mockReset();
  openAccess.mockReset();
  visibility("visible");
});
afterEach(() => {
  visibility("visible");
  resetTeam();
});

describe("a bot's one chat", () => {
  it("asks a new bot's person when it does its job, until it has a routine", async () => {
    bots.chat.mockImplementation(async () => ({ ...chat(), turns: [], fresh: [] }));
    bots.instructions.mockResolvedValue({ rev: 1, text: "## Your job\n\nLabel new issues.\n\n## How you work\n" });
    bots.schedules.mockResolvedValue([]);
    const first = show(true);
    expect(await screen.findByText(/When should I do my job on my own/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Every weekday at 9:00" }));
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Rev" }).value).toContain(`every weekday at 9:00 (${zone} time)`);
    // Nothing is sent, or set up, until the person sends it.
    expect(bots.say).not.toHaveBeenCalled();

    first.unmount();
    bots.schedules.mockResolvedValue([{ id: "bsc_1" }]);
    show(true);
    expect(await screen.findByRole("button", { name: "Fix the failing checks" })).toBeInTheDocument();
    expect(screen.queryByText(/When should I do my job/)).toBeNull();
  });

  it("tells the bot which page the person is on, shows it as a link under their words, and leaves it out when they say so", async () => {
    history.replaceState(null, "", "/dashboard/agents/project/prj_1");
    document.title = "api · Workspaces · roll";
    bots.say.mockImplementation(async (_o: string, _h: string, b: { message: string }) => turn({ id: "btn_50", seq: 50, session: "bss_c", origin: "chat", message: b.message }));
    show(true);
    expect(await screen.findByText(/Knows you're on/)).toHaveTextContent("api · Workspaces");
    await userEvent.type(screen.getByRole("textbox", { name: "Message Rev" }), "why is this slow?{Enter}");
    await waitFor(() => expect(bots.say.mock.calls[0]![2].message).toBe("why is this slow?\n\n> Asked from [api · Workspaces](/dashboard/agents/project/prj_1)"));
    const said = (await screen.findByText("why is this slow?", { selector: "p" })).closest<HTMLElement>("[role=group]")!;
    expect(within(said).getByRole("link", { name: "on api · Workspaces" })).toHaveAttribute("href", "/dashboard/agents/project/prj_1");
    await userEvent.click(screen.getByRole("button", { name: "Don't mention api · Workspaces" }));
    expect(screen.queryByText(/Knows you're on/)).toBeNull();
    history.replaceState(null, "", "/");
  });

  it("opens the bot's repository access from its answer without leaving the chat", async () => {
    const reply = "I need write access to acme/web. [Repository access](/dashboard/bots/acme/rev?settings=access)";
    bots.chat.mockResolvedValue({ ...chat(), turns: [turn({ origin: "chat", state: "done", reply })] });
    show(true);
    const conversation = await screen.findByRole("region", { name: "Conversation with Rev" });
    const link = await within(conversation).findByRole("link", { name: "Repository access" });
    link.focus();
    await userEvent.keyboard("{Enter}");
    expect(openAccess).toHaveBeenCalledOnce();
    expect(bots.say).not.toHaveBeenCalled();
  });

  it("applies a sandbox decision on its card and keeps the result through a late read without sending another message", async () => {
    const r = request({
      session: "bss_c", turn: "btn_43", kind: "approval", sandbox: "create", title: "Create sandbox docs?", body: "acme · 2 vCPU · $0.04/hour running",
      options: [{ id: "approve", label: "Create", primary: false }, { id: "decline", label: "Decline", primary: false }],
    });
    const claimed = { ...r, state: "answered" as const, answer: { option: "approve", text: null } };
    bots.chat.mockResolvedValueOnce({ ...chat(), requests: [r] }).mockResolvedValue({ ...chat(), requests: [claimed] });
    bots.answer.mockResolvedValue({ ...claimed, answer: { ...claimed.answer, sandbox: { id: "sbx_docs", status: "creating" } } });
    show(true);
    await screen.findByText(r.title);
    expect(screen.getByText(r.body)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() => expect(bots.chat).toHaveBeenCalledTimes(2));
    expect(bots.answer).toHaveBeenCalledExactlyOnceWith("acme", r.id, { option: "approve", text: null });
    expect(await screen.findByText(/sbx_docs.*creating/)).toBeInTheDocument();
    expect(bots.say).not.toHaveBeenCalled();
  });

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

describe("a turn that asks", () => {
  const asks = "Make the **Acquisity** org first.\n\n1. Create it.\n2. Tell me once it's there.";
  const asked = turn({ id: "btn_44", seq: 44, session: "bss_c", origin: "chat", message: "Make a work bot", state: "done", reason: "needs_input", reply: asks, report: { status: "needs_input", summary: asks, changed: null, left: [] }, ended_at: T0 + 70 });
  const card = request({ session: "bss_c", turn: asked.id, title: "@rev needs your answer", body: asks, created_at: T0 + 70 });

  it("says its question once, under a later turn that's still going too", async () => {
    const later = turn({ id: "btn_45", seq: 45, session: "bss_c", origin: "chat", message: "How long do I have to wait?", state: "running", reply: null, created_at: T0 + 65, started_at: T0 + 71 });
    bots.chat.mockResolvedValue({ ...chat(), turns: [asked, later], requests: [card], fresh: [] });
    show();
    await screen.findByText("How long do I have to wait?");
    expect(screen.getAllByText(/Create it\./)).toHaveLength(1);
    expect(screen.getByRole("group", { name: "@rev asks" })).toHaveTextContent("@rev needs your answer");
  });

  it("waits for the person, still, instead of thinking", async () => {
    const waiting = turn({ id: "btn_46", seq: 46, session: "bss_c", origin: "chat", message: "Plan it", state: "waiting", reply: "Which feature?", started_at: T0 + 80 });
    const question = request({ session: "bss_c", turn: waiting.id, thread_request: "req_1", title: "@rev needs your answer", body: "Which feature?", created_at: T0 + 95 });
    bots.chat.mockResolvedValue({ ...chat(), turns: [waiting], requests: [question], fresh: [] });
    show(true);
    expect(await screen.findByText("Waiting for your reply")).toBeInTheDocument();
    expect(screen.queryByText("Thinking")).toBeNull();
    expect(screen.getByLabelText("0:15 elapsed")).toBeInTheDocument();
    expect(screen.getAllByText("Which feature?")).toHaveLength(1);
  });
});

describe("replying to a bot's question", () => {
  const first = turn({ session: "bss_c", origin: "chat", message: "Plan a feature", state: "waiting" });
  const question = request({ session: first.session, turn: first.id, thread_request: "req_1", title: "@rev needs your answer", body: "Which feature?" });
  const pending = { ...chat(), turns: [first], requests: [question], fresh: [] };

  it("keeps the answer that arrived over the stream while the chat was opening", async () => {
    const waiting: Chat = {
      ...pending, display: "needs_you", waiting_for: "ada", as_of: 1000,
      summary: { ...summary, active: true, display: "needs_you", as_of: 1000, last: null },
    };
    resetTeam({ status: "ready", owners: ["ada", "acme"], bots: [{ ...rev, busy: 1, display: "thinking", as_of: 1000, chat: waiting.summary }] });
    putTeamChat(rev.id, waiting);
    const team = renderHook(useTeam).result;
    const opening = Promise.withResolvers<Chat>();
    bots.chat.mockReturnValue(opening.promise);
    show(true);
    const onEvent = vi.mocked(useBotStream).mock.lastCall![1];
    act(() => onEvent({
      type: "bot_session",
      session: {
        ...pending, id: first.session, as_of: 2000,
        summary: { ...summary, active: false, as_of: 2000, last: { ...summary.last, text: "Here is the plan." } },
        requests: [{ ...question, state: "answered", answer: { option: null, text: "Offline search" } }],
        turns: [{ ...first, state: "done", ended_at: T0 + 60, reply: "Here is the plan." }],
      },
    }, "ada"));
    await act(async () => opening.resolve(waiting));
    // The count from the wait can arrive even later, once the session has left the roster.
    act(() => applyTeamEvent({ type: "bot", bot: {
      ...rev, busy: 1, display: "thinking", as_of: 1500, chat: { ...waiting.summary!, as_of: 1500 },
    } }));
    expect(screen.getByText("Here is the plan.")).toBeInTheDocument();
    expect(screen.getAllByText("Offline search")).toHaveLength(1);
    expect(screen.getByRole("textbox", { name: "Message Rev" })).toBeEnabled();
    const row = teamRow(team.current.bots[0], team.current.sessions[rev.id] ?? [], [], T0 + 60, false, "ada");
    expect(row.kind).toBe("idle");
    expect(row.chat?.last?.text).toBe("Here is the plan.");
  });

  it.each([{ option: null, text: "Offline search" }, { option: "search", text: null }])("keeps a draft when a question arrives mid-send and confirms a lost acknowledgment from the chat ($option)", async (answer) => {
    const { ApiError } = await import("@/lib/code-call");
    const incoming = { ...question, options: [{ id: "search", label: "Offline search", primary: false }] };
    const answered = { ...incoming, state: "answered", answer };
    bots.chat.mockResolvedValueOnce({ ...pending, requests: [], turns: [{ ...first, state: "running" }] })
      .mockResolvedValueOnce({ ...pending, requests: [incoming] })
      .mockResolvedValue({ ...pending, requests: [answered], turns: [{ ...first, state: "done", reply: "Here is the plan." }] });
    bots.say.mockRejectedValueOnce(new ApiError("Check the question.", 409, { code: "answer_required" }));
    bots.answer.mockRejectedValueOnce(new Error("network timeout"));
    show(true);
    await screen.findByText("Plan a feature");
    const box = screen.getByRole("textbox");
    await userEvent.type(box, "Offline search{Enter}");
    await screen.findByText("Which feature?");
    expect(box).toHaveValue("Offline search");
    expect(bots.answer).not.toHaveBeenCalled();
    await userEvent.type(box, "{Enter}");
    await screen.findByText("Here is the plan.");
    await waitFor(() => expect(box).toHaveValue(""));
    expect(bots.say).toHaveBeenCalledTimes(1);
    expect(bots.answer).toHaveBeenCalledExactlyOnceWith("acme", question.id, { text: "Offline search" });
    expect(screen.getAllByText("Offline search")).toHaveLength(1);
    expect(screen.queryByText(/network timeout/)).toBeNull();
  });

  it("sends a typed reply to the waiting bot, keeps a failed draft and shows the answer through a stale read", async () => {
    const { ApiError } = await import("@/lib/code-call");
    bots.chat.mockResolvedValue(pending);
    bots.answer.mockRejectedValueOnce(new ApiError("Home offline. Try again.", 503, { code: "home_offline" }))
      .mockResolvedValueOnce({ ...question, state: "answered", answer: { option: null, text: "Offline search" } });
    show(true);
    await screen.findByText("Which feature?");
    const box = screen.getByRole("textbox");
    await userEvent.type(box, "Offline search{Enter}");
    expect(await screen.findByText(/Home offline/)).toBeInTheDocument();
    expect(box).toHaveValue("Offline search");
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(bots.answer).toHaveBeenLastCalledWith("acme", question.id, { text: "Offline search" });
    expect(bots.say).not.toHaveBeenCalled();
    await waitFor(() => expect(box).toHaveValue(""));
    expect(screen.getAllByText("Offline search")).toHaveLength(1);
    expect(screen.getAllByText("Which feature?")).toHaveLength(1);
    expect(screen.queryByRole("button", { name: "Keep it" })).toBeNull();
  });

  it("keeps a picked answer with its question when the same turn resumes and finishes", async () => {
    const answered = { ...question, state: "answered", answer: { option: "keep", text: null } };
    bots.chat.mockResolvedValueOnce(pending).mockResolvedValue({ ...pending, requests: [answered], turns: [{ ...first, state: "done", reply: "Kept it." }] });
    bots.answer.mockResolvedValue(answered);
    show(true);
    await userEvent.click(await screen.findByRole("button", { name: "Keep it" }));
    expect(await screen.findByText("Kept it.")).toBeInTheDocument();
    expect(screen.getByText("Which feature?")).toBeInTheDocument();
    expect(screen.getByText("Keep it").closest('[aria-label="You said"]')).not.toBeNull();
    expect(bots.answer).toHaveBeenCalledWith("acme", question.id, { option: "keep", text: null });
    expect(bots.say).not.toHaveBeenCalled();
  });

  it("takes the saved answer as confirmation while the network request is still pending", async () => {
    const saved = { ...question, state: "answered", answer: { option: null, text: "Offline search" } };
    const ack = Promise.withResolvers<typeof saved>();
    bots.chat.mockResolvedValueOnce(pending).mockResolvedValue({ ...pending, requests: [saved], turns: [{ ...first, state: "done", reply: "Here is the plan." }] });
    bots.answer.mockReturnValueOnce(ack.promise);
    show(true);
    await screen.findByText("Which feature?");
    const box = screen.getByRole("textbox");
    await userEvent.type(box, "Offline search{Enter}");
    await act(async () => chatChanged(rev.id));
    await screen.findByText("Here is the plan.");
    expect(box).toHaveValue("");
    await userEvent.type(box, "Another detail");
    await act(async () => ack.resolve(saved));
    expect(box).toHaveValue("Another detail");
    expect(bots.answer).toHaveBeenCalledTimes(1);
  });

  it.each(["", "A new draft"])("keeps a reply in flight across reopening the panel and leaves the next draft intact (%s)", async (draft) => {
    const saved = { ...question, state: "answered", answer: { option: null, text: "Offline search" } };
    const done = { ...pending, requests: [saved], turns: [{ ...first, state: "done", reply: "Here is the plan." }] };
    const ack = Promise.withResolvers<typeof saved>();
    bots.chat.mockResolvedValueOnce(pending).mockResolvedValueOnce(pending).mockResolvedValue(done);
    bots.answer.mockReturnValueOnce(ack.promise);
    const panel = show(true);
    await screen.findByText("Which feature?");
    await userEvent.type(screen.getByRole("textbox"), "Offline search{Enter}");
    expect(bots.answer).toHaveBeenCalledTimes(1);
    panel.unmount();
    show(true);
    await screen.findByText("Which feature?");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    const box = screen.getByRole("textbox");
    if (draft) {
      await userEvent.clear(box);
      await userEvent.type(box, draft);
    }
    await act(async () => ack.resolve(saved));
    await screen.findByText("Here is the plan.");
    expect(box).toHaveValue(draft);
    expect(screen.getAllByText("Offline search")).toHaveLength(1);
    expect(bots.say).not.toHaveBeenCalled();
  });

  it("answers a report once in the main box and shows its follow-up once", async () => {
    const ask = { ...question, thread_request: null, options: [] };
    const done = { ...first, state: "done", reply: ask.body, report: { status: "needs_input", summary: ask.body, changed: null, left: [] } };
    const next = turn({ id: "btn_2", seq: 2, session: first.session, origin: "chat", message: "Offline search", state: "done", reply: "Here is the plan." });
    const answered = { ...ask, state: "answered", answer: { option: null, text: next.message, turn: next.id } };
    bots.chat.mockResolvedValueOnce({ ...pending, requests: [ask], turns: [done] }).mockResolvedValue({ ...pending, requests: [answered], turns: [done, next] });
    bots.answer.mockResolvedValue(answered);
    show(true);
    expect(await screen.findAllByText(ask.body)).toHaveLength(1);
    await userEvent.type(screen.getByRole("textbox"), "Offline search{Enter}");
    expect(await screen.findByText("Here is the plan.")).toBeInTheDocument();
    expect(screen.getAllByText("Offline search")).toHaveLength(1);
    expect(bots.answer).toHaveBeenCalledExactlyOnceWith("acme", ask.id, { text: next.message });
    expect(bots.say).not.toHaveBeenCalled();
  });

  it("lets the person recover a previously undelivered reply without sending it on their behalf", async () => {
    const ask = { ...question, thread_request: null, options: [], state: "answered", answer: { option: null, text: "Offline search", turn: null } };
    bots.chat.mockResolvedValue({ ...pending, requests: [ask], turns: [{ ...first, state: "done", reply: ask.body }] });
    const user = userEvent.setup();
    show(true);
    expect(await screen.findByText("Offline search")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Copy reply" }));
    expect(await navigator.clipboard.readText()).toBe("Offline search");
    expect(bots.answer).not.toHaveBeenCalled();
    expect(bots.say).not.toHaveBeenCalled();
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
    expect(container.querySelector(".caret, .caret-tail, .shimmer")).toBeNull();
    const fold = screen.getByRole("button", { name: /^Worked/ });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(fold);
    expect(await screen.findByText("Listed repos")).toBeInTheDocument();
  });
});

describe("a turn at work", () => {
  it("shows its work log growing and its words arriving while it works, then folds the log into Worked for", async () => {
    const running = turn({ id: "btn_1", session: "bss_c", origin: "chat", message: "do you see my sandboxes?", state: "running", started_at: T0, reply: "Both are" });
    const steps = [
      step({ id: "st_1", kind: "think", arg: "Listing the sandboxes", status: "done", started_at: T0 + 1, ended_at: T0 + 2 }),
      step({ id: "st_2", kind: "said", arg: "Let me look.", status: "done", started_at: T0 + 2, ended_at: T0 + 2 }),
      step({ id: "st_3", kind: "roll", arg: "list_repos", status: "running", started_at: T0 + 3 }),
    ];
    const at = (as_of: number, t: typeof running, s: typeof steps) => ({ ...chat(), id: "bss_c", fresh: [], as_of, turns: [t], logs: [logOf(s)] }) as unknown as Chat & SessionView;
    bots.chat.mockImplementation(async () => at(1000, running, steps.slice(0, 2)));
    const { container } = show();
    const log = await screen.findByRole("list", { name: "What it's doing" });
    expect(within(log).getByText("Listing the sandboxes")).toBeInTheDocument();
    expect(within(log).getByText("Let me look.")).toBeInTheDocument();
    // The stream carries the next step and more of its words before the turn ends.
    const onEvent = vi.mocked(useBotStream).mock.lastCall![1];
    act(() => onEvent({ type: "bot_session", session: at(2000, { ...running, reply: "Both are running" }, steps) }, "ada"));
    expect(within(log).getByText("Listing repos")).toHaveClass("shimmer");
    expect(screen.getByText("Both are running")).toBeInTheDocument();
    expect(container.querySelector(".caret-tail")).not.toBeNull();
    expect(screen.queryByRole("button", { name: /^Worked/ })).toBeNull();
    // It ends: the log folds above the answer, and opens again.
    const done = steps.map((s) => ({ ...s, status: "done" as const, ended_at: T0 + 9 }));
    act(() => onEvent({ type: "bot_session", session: at(3000, { ...running, state: "done", ended_at: T0 + 9, reply: "Both are running." }, done) }, "ada"));
    expect(screen.queryByRole("list", { name: "What it's doing" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: /^Worked for 9s/ }));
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

  const calls = (c: Partial<PlatformCall>): PlatformCall => ({ does: null, method: "POST", route: "/v1/redis/databases", path: "/v1/redis/databases", args: null, size: 0, covers: null, because: null, ...c });

  it("asks yes or no to a call on roll's platform with everything it sends, and keeps the line once it's answered", async () => {
    const r = request({
      session: "bss_c", turn: "btn_43", kind: "approval",
      platform: {
        approval: "apr_1", tool: "search_put_index_settings", product: "search", action: "write", resource: "logs", outside: false, environment: "production", partial: false,
        call: calls({ does: "Change index settings", method: "PUT", route: "/v1/search/clusters/{name}/indices/{index}/settings", path: "/v1/search/clusters/logs/indices/app-2026/settings", args: { number_of_replicas: 0, refresh: { every_seconds: 30, on_write: false }, fields: ["at", "user id"], note: "", owner: null }, size: 140, covers: "write and delete search logs" }),
      },
      title: "@rev asks to: write search logs (PUT /v1/search/clusters/{name}/indices/{index}/settings, tool search_put_index_settings)",
      body: "write search logs (PUT /v1/search/clusters/{name}/indices/{index}/settings, tool search_put_index_settings)\n\nApprove: it runs once, as you. Decline: nothing changes.",
      options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }],
    });
    const yes = { ...r, state: "answered" as const, answer: { option: "approve", text: null }, answered_by: "ada" };
    bots.chat.mockResolvedValueOnce({ ...chat(), requests: [r] }).mockResolvedValue({ ...chat(), requests: [yes] });
    bots.answer.mockResolvedValue(yes);
    show(true);
    const card = await screen.findByRole("group", { name: "@rev asks: Change index settings · search cluster logs · production" });
    expect(within(card).queryByRole("textbox")).toBeNull();
    // Every field of it, and what its path names; nothing left out, whatever it's empty of.
    const sent = card.querySelector("dl")!;
    const lines = [...sent.querySelectorAll("dt")].map((t) => `${t.textContent}: ${t.nextElementSibling!.textContent}`);
    expect(lines).toEqual(["index: app-2026", "number of replicas: 0", "refresh every seconds: 30", "refresh on write: no", 'fields: at, "user id"', "note: empty", "owner: none"]);
    expect(card).toHaveTextContent("One yes covers all of it: write and delete search logs.");
    await userEvent.click(within(card).getByRole("button", { name: "Yes" }));
    expect(bots.answer).toHaveBeenCalledExactlyOnceWith("acme", r.id, { option: "approve", text: null });
    expect(await screen.findByText("@ada said yes")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Yes" })).toBeNull();
    expect(bots.say).not.toHaveBeenCalled();
  });

  it("ends a parked turn with its report and a link to each card still waiting on a yes", async () => {
    const ask = (id: string, title: string) =>
      request({ id, session: "bss_c", turn: "btn_43", kind: "approval", title, body: "", options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }] });
    const deploy = { ...ask("brq_ship", "@rev asks to: deploy apps svc_web (POST /v1/apps/services/{id}/environments/{env}/deploys, tool apps_deploy)"), platform: { approval: "apr_1", tool: "apps_deploy", product: "apps", action: "deploy", resource: "svc_web", outside: false, environment: "production" } };
    const drop = { ...ask("brq_drop", "@rev wants to delete @ivy"), manage: { action: "delete" as const, bot: "ivy", by: "rev", lead: null } };
    const c = chat();
    c.turns[1] = { ...c.turns[1], reason: "parked", reason_text: "Waiting on @ada: deploy web to staging; delete @ivy", reply: "Built web. Deploying it and deleting @ivy wait on your yes." };
    bots.chat.mockResolvedValue({ ...c, requests: [deploy, drop] });
    show();
    const line = (await screen.findByText(/Waits on your yes/)).closest("p")!;
    // A platform card in the words its card uses, never its route.
    const ship = within(line).getByRole("link", { name: /^Deploy .* · production$/ });
    expect(ship).toHaveAttribute("href", "#request-brq_ship");
    expect(line).not.toHaveTextContent("/v1/");
    expect(within(line).getByRole("link", { name: "delete @ivy" })).toHaveAttribute("href", "#request-brq_drop");
    expect(document.getElementById("request-brq_drop")).not.toBeNull();
  });

  it.each([
    ["a value is hidden", { partial: true, into: "acme", call: calls({ does: "Run a Redis command", route: "/v1/redis/databases/{id}/command", path: "/v1/redis/databases/rds_1/command", args: { command: "[redacted, 12 bytes]", token: "[redacted]", note: "abc… (5000 bytes)" }, size: 90 }) }, ["hidden, 12 bytes", "hidden", "cut here, 5000 bytes in all", "It goes into acme, not the space this chat works in."]],
    ["it's too long for a card", { partial: true, call: calls({ does: "Run a Redis command", args: null, size: 9000 }) }, ["9000 characters, too long to show here"]],
    ["an older roll doesn't say what it sends", {}, []],
  ])("has no yes when %s: only a no, and the way to the request", async (_why, more, said) => {
    const r = request({
      session: "bss_c", turn: "btn_43", kind: "approval",
      platform: { approval: "apr_9", tool: "redis_command", product: "redis", action: "write", resource: "rds_1", outside: false, ...more },
      title: "@rev asks to: write redis rds_1 (POST /v1/redis/databases/{id}/command, tool redis_command)",
      body: "write redis rds_1 (POST /v1/redis/databases/{id}/command, tool redis_command)",
      options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }],
    });
    bots.chat.mockResolvedValue({ ...chat(), requests: [r] });
    show(true);
    const card = await screen.findByRole("group", { name: /^@rev asks: / });
    expect(within(card).queryByRole("button", { name: "Yes" })).toBeNull();
    expect(within(card).getByRole("button", { name: "No" })).toBeInTheDocument();
    expect(within(card).getByRole("link", { name: "Open the request" })).toHaveAttribute("href", "/dashboard/access/approvals?id=apr_9");
    expect(card).toHaveTextContent("Not all of it is shown here.");
    for (const s of said) expect(within(card).getByText(s)).toBeInTheDocument();
  });

  it("names what a platform card makes, the project it goes in and its environment", async () => {
    const r = request({
      session: "bss_c", turn: "btn_43", kind: "approval",
      platform: { approval: "apr_2", tool: "redis_create_database", product: "redis", action: "write", resource: "new in prj_shop", outside: false, creates: true, name: "cache", project: "Shop", environment: "production" },
      title: "@rev asks to: write redis new in prj_shop (POST /v1/redis/databases, tool redis_create_database)",
      body: "write redis new in prj_shop (POST /v1/redis/databases, tool redis_create_database)\n\nApprove: it runs once, as you. Decline: nothing changes.",
      options: [{ id: "approve", label: "Approve", primary: true }, { id: "decline", label: "Decline", primary: false }],
    });
    bots.chat.mockResolvedValue({ ...chat(), requests: [r] });
    show(true);
    const card = await screen.findByRole("group", { name: "@rev asks: Create Redis cache in project Shop · production" });
    expect(within(card).getByText("cache")).toBeInTheDocument();
    expect(card).not.toHaveTextContent("new in prj_shop");
  });

  it("deletes what it made from the receipt only once the person says so, and links its card on the canvas", async () => {
    const made = { id: "bac_9", kind: "resource.created" as const, target: "redis:rds_1", text: "Made redis rds_1 in Shop", at: T0 + 3, undone_at: null, undoable: true, link: "/dashboard/projects/prj_shop?resource=redis:rds_1" };
    withTurns(turn({ id: "btn_1", seq: 1, session: "bss_c", origin: "chat", message: "spin up a cache", state: "done", reply: "Made it.", actions: [made], ended_at: T0 + 5 }));
    bots.undoAction.mockResolvedValue({ ...made, undone_at: T0 + 9, undoable: false });
    const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
    show();
    const receipt = within(await screen.findByRole("list", { name: "What it changed" })).getByRole("listitem");
    expect(within(receipt).getByRole("link", { name: "Open" })).toHaveAttribute("href", made.link);
    await userEvent.click(within(receipt).getByRole("button", { name: "Undo" }));
    expect(bots.undoAction).not.toHaveBeenCalled();
    await userEvent.click(within(receipt).getByRole("button", { name: "Undo" }));
    expect(bots.undoAction).toHaveBeenCalledExactlyOnceWith("acme", "rev", "bac_9");
    expect(await within(receipt).findByText("Undone")).toBeInTheDocument();
    confirm.mockRestore();
  });
});
