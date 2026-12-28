import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { setActiveClient } from "@/lib/agents-client";
import { resetAgentsSurface } from "@/lib/agents-surface";
import type { BotRow } from "@/lib/bots-api";
import { resetInbox } from "@/lib/bots-inbox";
import { PanelLinks, resetTeammatePanel, teammatePanel } from "@/lib/bots-panel";
import { applyTeamEvent, resetTeam } from "@/lib/bots-team";
import { M1, machine, mirrored, project, run, thread } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { publicBot, request, session, T0, turn } from "@/test/bots";
import { MarkStateProvider } from "../mark-state";
import { AgentsSurface } from "./agents-page";

afterEach(() => {
  setActiveClient(null);
  resetAgentsSurface();
  resetInbox();
  resetTeam();
  resetTeammatePanel();
});

it("opens the right bot from its sandbox and follows its activity without drawing the chat as a project or thread", async () => {
  const box = machine({ name: "renamed", sandbox: { size: "small", tier: "shared", status: "running" } });
  const other = machine({ id: "mch_other", name: "bot-rev", sandbox: box.sandbox });
  const h = agentsHarness({
    machines: [box, other],
    entities: [
      mirrored("project", project({ name: "Bots' leads", path: "/home/roll/.local/share/roll/agent/leads" }), 1),
      mirrored("thread", thread({ title: "Internal chat", status: "running", active_run: "run_1", private_to: "usr_ada" }), 2),
      mirrored("run", run({ prompt: "Internal bot instructions" }), 3),
      mirrored("project", project({ id: "prj_real", name: "Shop" }), 4),
      mirrored("thread", thread({ id: "thr_real", title: "Test checkout", project: "prj_real" }), 5),
    ],
  });
  renderAgents(
    <PanelLinks.Provider value={true}>
      <MarkStateProvider><AgentsSurface client={h.client} services={fakeServices()} demo={false} chrome="window" /></MarkStateProvider>
    </PanelLinks.Provider>,
    h,
  );
  expect(screen.queryByText(/Bots' leads|Internal chat|Internal bot instructions/)).toBeNull();
  expect(screen.getByRole("button", { name: "Thread Test checkout" })).toBeInTheDocument();
  act(() => h.client.show(h.client.data)); // The harness doesn't open a real event stream.
  const rev: BotRow = {
    ...publicBot(),
    state: "active", visibility: "members", estop: false, owner_user: null, effort: null, access_mode: "full",
    credential: "inherit", endpoint_id: null, teammates: "owner_plan", home_online: true,
    home: { kind: "sandbox", id: M1, size: "small", label: "Private" },
    allow: [], fix_checks: false, github_signin: true, budget: { monthly_usd: null, session_usd: null, turn_minutes: 60, goal_children: 30 },
    busy: 1, display: "working", instructions_rev: 1, created_by: "ada", updated_at: T0,
    usd_month: 0, last_activity: T0, waiting: null, reports_to: null, team: [],
    platform: { enabled: true, products: null, projects: null, available: [], reaches: [] },
  };
  const foreign = { ...rev, id: "bot_else", owner: "elsewhere", handle: "foreign" };
  const guest: BotRow = {
    ...rev, id: "bot_guest", handle: "guest", display_name: "Guest", busy: 0, display: "done",
    home: { kind: "machine", id: M1, label: "renamed" },
  };
  act(() => resetTeam({ status: "ready", owners: ["ada", "acme", "elsewhere"], bots: [foreign, guest, rev] }));
  const home = () => within(screen.getByRole("group", { name: "Machine renamed" }));
  expect(home().getAllByRole("link", { name: /Chat with/ })).toHaveLength(2);
  expect(home().getByRole("link", { name: "Chat with Guest" })).toBeInTheDocument();
  expect(screen.getByText("1 running")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: /Running\s*1 bot/ }));
  const card = home();
  expect(card.getByText("Working")).toBeInTheDocument();
  expect(screen.getAllByRole("link", { name: /Chat with/ })).toHaveLength(1);
  const link = card.getByRole("link", { name: "Chat with Rev" });
  expect(link).toHaveAttribute("href", "/dashboard/bots/acme/rev");
  await userEvent.click(link);
  expect(teammatePanel.get()).toMatchObject({ open: true, view: { kind: "bot", owner: "acme", handle: "rev" } });
  expect(h.command).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("tab", { name: "All" }));
  act(() => resetInbox({ status: "ready", items: [{ owner: "acme", bot: publicBot(), request: request({ body: "A private question" }), subject: session().subject }] }));
  expect(screen.getByText("1 bot needs you")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: /Waiting on me\s*1 bot/ }));
  expect(home().getByText("Needs you")).toBeInTheDocument();
  expect(home().queryByRole("link", { name: "Chat with Guest" })).toBeNull();
  expect(screen.queryByText(/A private question/)).toBeNull();
  await userEvent.click(screen.getByRole("tab", { name: "All" }));
  const active = session({
    subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null }, as_of: 1000,
    summary: { id: "bss_1", active: true, display: "thinking", as_of: 1000, updated_at: T0, unread: 0, last: null },
  });
  act(() => {
    resetInbox({ status: "ready" });
    applyTeamEvent({ type: "bot_session", session: active });
    applyTeamEvent({ type: "bot", bot: {
      ...rev, display: "thinking", as_of: 1200,
      chat: { id: active.id, active: true, display: "needs_you", as_of: 1200, updated_at: T0, unread: 0, last: null },
    } });
  });
  expect(home().getByText("Waiting for a reply")).toBeInTheDocument();
  expect(screen.queryByText("1 running")).toBeNull();
  // The question outlives its turn, even if the chat page hasn't arrived yet.
  act(() => applyTeamEvent({ type: "bot", bot: {
    ...rev, busy: 0, display: "done", as_of: 1400,
    chat: { id: active.id, active: false, display: "needs_you", as_of: 1400, updated_at: T0 + 17, unread: 1, last: null },
  } }));
  expect(home().getByText("Waiting for a reply")).toBeInTheDocument();
  act(() => {
    applyTeamEvent({ type: "bot_session", session: {
      ...active, display: "needs_you", waiting_for: "ada", as_of: 1500,
      turns: [turn({ state: "done", ended_at: T0 + 17, reason: "needs_input" })],
      requests: [request({ body: "A private question" })],
      summary: { id: active.id, active: false, display: "needs_you", as_of: 1500, updated_at: T0 + 17, unread: 1, last: null },
    } });
  });
  expect(home().getByText("Needs you")).toBeInTheDocument();
  expect(screen.queryByText("1 running")).toBeNull();
  expect(screen.queryByText(/A private question/)).toBeNull();
  act(() => {
    applyTeamEvent({ type: "bot", bot: {
      ...rev, busy: 0, display: "done", updated_at: T0 + 1,
      chat: { id: active.id, display: "done", as_of: 2000, updated_at: T0 + 1, unread: 0, last: null },
    } });
    h.client.enqueue({ type: "machine", cursor: 9, machine: { ...box, online: false, sandbox: { ...box.sandbox!, status: "stopped", stopped_reason: "idle" } } });
  });
  expect(home().getAllByText("Wakes when you ask")).toHaveLength(2);
  act(() => applyTeamEvent({ type: "bot_session", session: active }));
  expect(screen.queryByText("1 running")).toBeNull();
  expect(home().getByText(/asleep/i)).toBeInTheDocument();
  expect(home().getByRole("link", { name: "Chat with Rev" })).toBeInTheDocument();
  act(() => applyTeamEvent({ type: "bot", bot: { ...rev, home: { ...rev.home, id: other.id }, updated_at: T0 + 2 } }));
  expect(home().queryByRole("link", { name: "Chat with Rev" })).toBeNull();
  expect(within(screen.getByRole("group", { name: "Machine bot-rev" })).getByRole("link", { name: "Chat with Rev" })).toBeInTheDocument();
});
