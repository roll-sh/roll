import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it } from "vitest";
import { setActiveClient } from "@/lib/agents-client";
import { agentsSurface, pathFor, resetAgentsSurface, setAgentsView, viewFromPath, type AgentsView } from "@/lib/agents-surface";
import { approval, M1, machine, mirrored, project, run, thread } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { AgentsSurface } from "./agents-page";
import { whereWords } from "./where";

const entities = [
  mirrored("project", project(), 1),
  mirrored("thread", thread({ status: "running", active_run: "run_1", run_count: 1 }), 2),
  mirrored("run", run(), 3),
  mirrored("thread", thread({ id: "thr_2", title: "Upgrade to Next 16.4", status: "waiting", pending_requests: 1 }), 4),
  mirrored("request", approval({ thread: "thr_2" }), 5),
  mirrored("project", project({ id: "prj_2", name: "web", path: "/home/roll/web" }), 6, "mch_2"),
  mirrored("thread", thread({ id: "thr_3", project: "prj_2", title: "Dark mode" }), 7, "mch_2"),
];

function show(view: AgentsView) {
  const h = agentsHarness({ machines: [machine({ name: "ada-mbp" }), machine({ id: "mch_2", name: "build-box" })], entities, follow: ["thr_1", "thr_2"] });
  setAgentsView(view);
  renderAgents(<AgentsSurface client={h.client} services={fakeServices()} demo={false} chrome="dashboard" />, h);
  return h;
}
const sent = (h: ReturnType<typeof show>) => h.command.mock.calls.map((c) => c[2]);

beforeEach(() => {
  localStorage.clear();
  resetAgentsSurface();
});
afterEach(() => setActiveClient(null));

const card = (title: string) => screen.queryAllByText(title).map((e) => e.closest<HTMLElement>("[data-card]")).find(Boolean) ?? null;
/** The cards shown, without the headers of a project's sections. */
const keys = () => [...document.querySelectorAll<HTMLElement>("[data-card]")].map((e) => e.dataset.key!).filter((k) => !k.startsWith("g:"));

it("Everything has the projects, their agents and every machine", () => {
  show({ kind: "canvas" });
  expect(keys()).toEqual(expect.arrayContaining(["p:prj_1", "p:prj_2", "t:thr_1", "t:thr_2", "t:thr_3", "m:mch_1", "m:mch_2"]));
});

it("Everything: sandboxes with nothing on them are one card, unless one is asked for, failed or runs a project", async () => {
  const box = (n: number, over = {}) => machine({ id: `mch_box${n}`, name: `build-${n}`, sandbox: { size: "small", tier: "shared", status: "running" }, ...over });
  const boxes = [1, 2, 3, 4, 5, 6].map((n) => box(n, n > 4 ? { online: false, sandbox: { size: "small", tier: "shared", status: "stopped", stopped_reason: "owner" } } : {}));
  const h = agentsHarness({
    machines: [machine({ name: "ada-mbp" }), box(7), box(8, { online: false, sandbox: { size: "small", tier: "shared", status: "failed" } }), ...boxes],
    entities: [mirrored("project", project(), 1), mirrored("project", project({ id: "prj_7", name: "web" }), 2, "mch_box7")],
  });
  setAgentsView({ kind: "canvas" });
  renderAgents(<AgentsSurface client={h.client} services={fakeServices()} demo={false} chrome="dashboard" />, h);
  const machines = () => keys().filter((k) => /^[mf]:/.test(k)).sort();
  expect(machines()).toEqual(["f:machines", "m:mch_1", "m:mch_box7", "m:mch_box8"]);
  expect(card("6 more sandboxes")).toHaveTextContent("4 online · 2 stopped");
  // Its list goes to one; the card, to all of them.
  await userEvent.click(screen.getByRole("button", { name: /List the 6 sandboxes/ }));
  await userEvent.click(await screen.findByRole("button", { name: /build-5/ }));
  expect(agentsSurface.get().page).toEqual({ kind: "machines", machine: "mch_box5" });
  act(() => setAgentsView({ kind: "canvas" }));
  await userEvent.click(screen.getByRole("button", { name: "6 more sandboxes: open Machines" }));
  expect(agentsSurface.get().page).toEqual({ kind: "machines" });
  await waitFor(() => expect(machines()).toHaveLength(9));
});

it("Needs you: only what's waiting, its request answered on the canvas without opening the conversation", async () => {
  const h = show({ kind: "needs" });
  expect(card("Fix the flaky queue test")).toBeNull();
  const ask = document.querySelector<HTMLElement>('[data-key="r:req_1"]')!;
  await userEvent.click(within(ask).getByRole("button", { name: /^(Approve|Allow)( once)?/ }));
  expect(sent(h)).toContainEqual(expect.objectContaining({ type: "request.respond" }));
  expect(agentsSurface.get().view).toEqual({ kind: "needs" });
});

it("Running: only what works now, and where it runs", () => {
  show({ kind: "running" });
  expect(keys().filter((k) => k.startsWith("m:"))).toEqual(["m:mch_1"]);
  expect(card("Fix the flaky queue test")).not.toBeNull();
  expect(card("Upgrade to Next 16.4")).toBeNull();
});

it("a machine or a project shows only its own cards; a card goes into it, and Escape back out", async () => {
  show({ kind: "machines" });
  expect(keys().filter((k) => k.startsWith("m:")).sort()).toEqual(["m:mch_1", "m:mch_2"]);
  await userEvent.click(within(document.querySelector<HTMLElement>('[data-key="m:mch_1"]')!).getByText("ada-mbp"));
  expect(agentsSurface.get().view).toEqual({ kind: "machines", machine: M1 });
  // What isn't the machine's fades out.
  await waitFor(() => expect(keys().sort()).toEqual(["m:mch_1", "p:prj_1", "r:req_1", "t:thr_1", "t:thr_2"]));
  await act(() => userEvent.keyboard("{Escape}"));
  expect(agentsSurface.get().view).toEqual({ kind: "machines" });
  await act(async () => setAgentsView({ kind: "project", project: "prj_2" }));
  await waitFor(() => expect(keys().sort()).toEqual(["m:mch_2", "p:prj_2", "t:thr_3"]));
  await act(() => userEvent.keyboard("{Escape}"));
  expect(agentsSurface.get().view).toEqual({ kind: "canvas" });
});

it("a conversation opened from a machine's canvas closes back to it, not to everything", async () => {
  show({ kind: "machines", machine: M1 });
  await userEvent.click(within(card("Fix the flaky queue test")!).getByText("Fix the flaky queue test"));
  expect(agentsSurface.get()).toMatchObject({ view: { kind: "thread", thread: "thr_1" }, page: { kind: "machines", machine: M1 } });
  await act(() => userEvent.keyboard("{Escape}"));
  expect(agentsSurface.get().view).toEqual({ kind: "machines", machine: M1 });
});

it("a page says what it is to whoever is asked beside it: the project, its machine, and who works there", async () => {
  const h = show({ kind: "project", project: "prj_1" });
  await waitFor(() => expect(document.title).toBe("roll · Workspaces · roll"));
  const what = whereWords(h.client.data, { kind: "project", project: "prj_1" })!.what;
  expect(what).toMatch(/^a project on ada-mbp, /);
  expect(what).toContain('At work there now: "Upgrade to Next 16.4" (thr_2, waiting for an answer), "Fix the flaky queue test" (thr_1)');
  expect(what).not.toContain("Dark mode");
});

it("every page has an address of its own", () => {
  const pages: AgentsView[] = [{ kind: "canvas" }, { kind: "needs" }, { kind: "running" }, { kind: "machines" }, { kind: "machines", machine: "mch_1" }, { kind: "project", project: "prj_1" }];
  for (const p of pages) expect(viewFromPath(pathFor(p))).toEqual(p);
});
