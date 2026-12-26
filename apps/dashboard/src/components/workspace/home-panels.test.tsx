import { act, cleanup, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import type { BotsDays } from "@/lib/bots-api";
import type { TeamRow } from "@/lib/bots-team";
import { useMoney, type Expected, type Money } from "@/lib/home-money";
import { useBotDays } from "@/lib/home-numbers";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceState } from "@/lib/workspace-store";
import { FleetPanel, LoosePanel, MonthPanel } from "./home-panels";
import { NumbersPanel } from "./home-numbers";
import { Later, StepsLine } from "./home-parts";

const asked = vi.hoisted(() => new Map<string, { answer: (days: BotsDays) => void; fail: () => void }>());
vi.mock("@/lib/bots-api", async (real) => ({ ...(await real<object>()), viewerBots: { days: (owner: string) => new Promise((answer, no) => asked.set(owner, { answer, fail: () => no(new Error("it broke")) })) } }));
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "signed_out" }), isViewerAdmin: () => false }));
afterEach(() => {
  cleanup();
  localStorage.clear();
});

const expects: Expected = { products: ["postgres", "nosql", "apps"], whose: null, split: ["You"], outside: [], unread: [] };
const spent: Money = { month: 750, ends: null, projects: new Map(), outside: { cents: 0, products: [] }, products: [{ product: "apps", cents: 750 }], accounts: new Map(), payers: null, split: [], whose: null, partly: false, undated: [], unread: ["NoSQL"], unsure: new Set(), blank: new Set(["nosql"]) };
const panel = (spent: Money | null | undefined, more: { bills?: boolean; lost?: boolean } = {}) => <MonthPanel spent={spent} lost={false} again={async () => {}} expects={expects} asked billing={{ status: "none", why: "off" }} scope="personal" bills {...more} />;
const rows = () => screen.queryAllByRole("listitem").map((r) => r.textContent);

test("the month's place is there while its costs are read, with what they'll be of and no figure; what cost nothing keeps its row", () => {
  const { container, rerender } = render(panel(undefined));
  expect(rows().toSorted()).toEqual(["NoSQL", "Postgres", "Service"]);
  expect(container.textContent).not.toMatch(/\$/);
  rerender(panel(spent));
  expect(rows()[0]).toBe("Service$7.50");
  // What couldn't be read isn't nothing.
  expect(rows().slice(1).toSorted()).toEqual(["NoSQL–", "Postgres$0.00"]);
});

test("costs that can't be read are said to be, in the same place and without a figure; projects with nothing that has a bill have none", () => {
  const { container, rerender } = render(panel(undefined));
  const before = rows();
  rerender(panel(null, { lost: true }));
  screen.getByRole("button", { name: "Try again" });
  expect(rows()).toEqual(before.map((name) => `${name}–`));
  expect(container.textContent).not.toMatch(/\$/);
  rerender(panel(undefined, { bills: false }));
  expect(container.textContent).toBe("");
});

/** Everybody's last 30 days without a run. `whole`: all of them were read. */
const nothing = (whole: boolean) => ({ days: Array.from({ length: 30 }, (_, day) => ({ day, runs: 0, tokens: 0, landed: 0, byAgents: 0 })), models: [], whole });

test("whoever leaves before the costs are here has the chart's place the next time; only once it's known that nothing can be said is none kept", () => {
  const was = { "personal/days": { of: "", w: 1142, h: 315 } };
  localStorage.setItem("roll.home.places", JSON.stringify(was));
  const kept = () => JSON.parse(localStorage.getItem("roll.home.places")!);
  const heard = { at: 0, again: async () => {} };
  const chart = (byDay: null | undefined) => <NumbersPanel numbers={{ ...heard, value: nothing(false) }} money={{ ...heard, value: undefined, byDay, lost: false, expects }} known fresh={false} scope="personal" />;
  const { rerender, unmount } = render(chart(undefined));
  expect(kept()).toEqual(was);
  rerender(chart(null));
  expect(kept()["personal/days"].h).toBe(0);
  unmount();
  // On a first visit its place stood there for nothing, so it stays for that one. The next starts without.
  localStorage.clear();
  const visit = () => {
    const page = render(chart(undefined));
    page.rerender(chart(null));
    const said = screen.queryByLabelText("Last 30 days")?.textContent;
    page.unmount();
    return said;
  };
  expect([visit(), visit()]).toEqual(["Last 30 daysNothing to show yet.", undefined]);
});

test("with nothing in the last 30 days each number that was read says so, and no other; an account with nothing in it has none", () => {
  const heard = { at: 0, again: async () => {} };
  const tiles = ({ whole = true, unread = [], month = 0, lost = false, fresh = false }: { whole?: boolean; unread?: string[]; month?: number; lost?: boolean; fresh?: boolean }) => {
    const byDay = lost ? undefined : { payers: [], whose: null, partly: false, undated: [], unread, month };
    const { unmount } = render(<NumbersPanel numbers={{ ...heard, value: nothing(whole) }} money={{ ...heard, value: undefined, byDay, lost, expects }} known fresh={fresh} scope="personal" />);
    const said = screen.queryAllByRole("button").map((b) => b.textContent);
    unmount();
    return said;
  };
  expect(tiles({})).toEqual(["Spend$0.00", "Agent runs0", "Tokens0"]);
  expect(tiles({ whole: false })).toEqual(["Spend$0.00"]);
  // Something couldn't be read, or cost something this month and can't say on which day.
  expect([tiles({ unread: ["NoSQL"] }), tiles({ month: 42 })]).toEqual([["Agent runs0", "Tokens0"], ["Agent runs0", "Tokens0"]]);
  expect(tiles({ lost: true })).toEqual(["Try again", "Agent runs0", "Tokens0"]);
  expect(tiles({ fresh: true })).toEqual([]);
  // Once there is, its place stands there from the start, whatever the last visit kept.
  render(<NumbersPanel numbers={{ ...heard, value: undefined }} money={{ ...heard, value: undefined, byDay: undefined, lost: false, expects }} known fresh={false} scope="personal" />);
  expect(screen.getByLabelText("Last 30 days").style.display).toBe("");
});

test("when the projects can't be read nobody waits for what they cost: it's said where the costs would be, and asking again starts with the projects", async () => {
  const fetch = vi.fn(async (_: string) => new Response("{}", { status: 500 }));
  vi.stubGlobal("fetch", fetch);
  const ws = { status: "error", projects: [], inventory: new Map(), kinds: new Set(), spend: new Map() } as unknown as WorkspaceState;
  const days = Array.from({ length: 30 }, (_, day) => ({ day, runs: 2, tokens: 0, landed: 0, byAgents: 0 }));
  const Chart = () => <NumbersPanel numbers={{ at: 0, again: async () => {}, value: { days, models: [], whole: true } }} money={useMoney({ ws, projects: ws.projects, scope: "personal", account: null, orgs: [], owners: [], me: null, billing: { status: "none", why: "off" } })} known fresh={false} scope="personal" />;
  render(<Chart />);
  expect(screen.getByLabelText("Last 30 days").textContent).toContain("Spend couldn't be read.");
  act(() => screen.getByRole("button", { name: "Try again" }).click());
  await waitFor(() => expect(fetch.mock.calls.some(([url]) => String(url).includes("/v1/workspace/projects"))).toBe(true));
  vi.unstubAllGlobals();
});

test("the first steps have their place before it's known which are done, where one is open in any case or the last visit had them; only what's known can be pressed", () => {
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(32);
  const act = { label: "Go", href: "/x" };
  const line = (waits: boolean, more: { sure?: boolean; lost?: boolean; over?: boolean; part?: string } = {}) => (
    <StepsLine part="personal/steps" waits={waits} sure={false} lost={false} steps={(["project", "repo", "agent"] as const).map((key) => ({ key, title: key, detail: "", done: key === "project" }))} act={{ project: act, repo: act, agent: act }} {...more} />
  );
  const there = () => (screen.queryByRole("list") ? screen.queryAllByRole("link").length : null);
  // The first visit can't know whether the last step is open, nor say so once that can't be read.
  const { rerender, unmount } = render(line(true));
  expect(there()).toBeNull();
  rerender(line(true, { lost: true }));
  expect(there()).toBeNull();
  rerender(line(true, { sure: true }));
  expect(there()).toBe(0);
  rerender(line(false));
  expect(there()).toBe(2);
  unmount();
  const next = render(line(true));
  expect(there()).toBe(0);
  next.rerender(line(true, { lost: true }));
  expect(there()).toBe(2);
  next.unmount();
  // Where nobody was yet it only has its room, also when every step turns out to be done. Once they are, there's none.
  const first = render(line(true, { part: "acme/steps" }));
  first.rerender(line(false, { part: "acme/steps", over: true }));
  expect([there(), first.container.childElementCount]).toEqual([null, 1]);
  first.unmount();
  expect(render(line(false, { part: "acme/steps", over: true })).container.childElementCount).toBe(0);
  vi.restoreAllMocks();
});

const view = (kind: ResourceKind, ref: string): ResourceView => ({ kind, ref, name: ref, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [], facts: [] });
const project = { id: "prj_a", name: "shop", resources: (["redis", "stream"] as const).map((kind) => ({ kind, ref: "a", x: 0, y: 0, added_at: 1 })) } as unknown as WorkspaceProject;
const lists = (views: ResourceView[], more: Partial<WorkspaceState>) => ({ projects: [project], inventory: new Map(views.map((v) => [`${v.kind}:${v.ref}`, v])), kinds: new Set(["redis", "stream", "queue"]), ...more }) as unknown as WorkspaceState;

test("a product that hasn't answered has its row among the resources, and one that couldn't be read says so there", () => {
  const panel = (ws: WorkspaceState) => <FleetPanel ws={ws} projects={ws.projects} inventory={ws.inventory} scope="personal" />;
  const late = new Set<ResourceKind>(["stream", "queue"]);
  // The last visit knew of Redis alone. The project has had a stream since.
  render(panel(lists([view("redis", "a")], { projects: [{ ...project, resources: project.resources.slice(0, 1) }] }))).unmount();
  const { rerender, unmount } = render(panel(lists([view("redis", "a")], { coming: late, unread: late })));
  // None of the projects has a queue. How many streams there are isn't known, and neither is how many there are of all.
  expect(rows()).toEqual(["Redis1", "Stream"]);
  expect(screen.queryByText(/running/)).toBeNull();
  rerender(panel(lists([view("redis", "a"), view("stream", "a"), view("stream", "b"), view("queue", "a")], {})));
  expect(rows()).toEqual(["Redis1", "Stream2", "Queues1"]);
  screen.getByText(/4 running/);
  unmount();
  // The next visit knows of the queue before it's read.
  const again = render(panel(lists([view("redis", "a")], { coming: late, unread: late })));
  expect(rows()).toEqual(["Redis1", "Stream", "Queues"]);
  again.rerender(panel(lists([view("redis", "a")], { unread: new Set<ResourceKind>(["stream"]) })));
  expect(rows()).toEqual(["Redis1", "StreamCouldn't be read. Try again"]);
  again.unmount();
  // Streams turn out not to be this person's to see, which the visit after that goes by.
  render(panel(lists([view("redis", "a")], {}))).unmount();
  const third = render(panel(lists([view("redis", "a")], { coming: late, unread: late })));
  expect(rows()).toEqual(["Redis1"]);
  third.unmount();
  // The same where nothing else is left to show.
  render(panel(lists([], {}))).unmount();
  render(panel(lists([], { coming: late, unread: late })));
  expect(rows()).toEqual([]);
});

test("what's in no project is said once every product has answered", () => {
  const panel = (coming: boolean) => <LoosePanel loose={[view("redis", "a"), view("redis", "b")]} coming={coming} scope="personal" />;
  const high = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(136);
  const { container, rerender, unmount } = render(panel(true));
  expect(container.textContent).toBe("");
  rerender(panel(false));
  expect(rows()).toEqual(["aRedis", "bRedis"]);
  unmount();
  render(panel(true));
  expect(rows()).toEqual(["", ""]);
  high.mockRestore();
});

test("the bots and the models have their place before they're read, once they had one", () => {
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(136);
  const part = (n: number | null | undefined) => (
    <Later part="personal/bots" title="Your bots" n={n} row="h-13">
      <ul>{Array.from({ length: n ?? 0 }, (_, i) => <li key={i}>Rollie</li>)}</ul>
    </Later>
  );
  /** What a visit shows while they're read, and then. */
  const visit = (n: number | null) => {
    const { container, rerender, unmount } = render(part(undefined));
    const before = [container.querySelector("h2")?.textContent, rows().length];
    rerender(part(n));
    const after = rows();
    unmount();
    return [...before, ...after];
  };
  expect(visit(2)).toEqual([undefined, 0, "Rollie", "Rollie"]);
  // Not read this time, which says nothing about the next.
  expect(visit(null)).toEqual(["Your bots", 2]);
  expect(visit(0)).toEqual(["Your bots", 2]);
  expect(visit(0)).toEqual([undefined, 0]);
  vi.restoreAllMocks();
});

test("a view's bots are known once every owner's days are, and what couldn't be read isn't none", async () => {
  const of = (...owners: string[]) => owners.map((owner) => ({ bot: { id: owner, owner, handle: "rev" } }) as TeamRow);
  type View = { rows: TeamRow[]; listed: boolean | null; scope: string };
  const { result, rerender } = renderHook(({ rows, listed, scope }: View) => useBotDays(rows, listed, scope), { initialProps: { rows: of("acme"), listed: true, scope: "org_acme" } as View });
  const shown = () => result.current?.map((b) => b.row.bot.owner);
  const days: BotsDays = { start: 0, bots: [{ handle: "rev", turns: [1], minutes: [1], tokens: [1] }] };
  const heard = async (owner: string, how: "answer" | "fail") => {
    await waitFor(() => expect(asked.has(owner)).toBe(true));
    expect(result.current).toBeUndefined();
    await act(async () => asked.get(owner)![how](days));
  };
  await heard("acme", "answer");
  expect(shown()).toEqual(["acme"]);
  // The person's own view has another owner's too.
  rerender({ rows: of("acme", "maya"), listed: true, scope: "personal" });
  await heard("maya", "answer");
  expect(shown()).toEqual(["acme", "maya"]);
  // A bot made later takes nothing away.
  rerender({ rows: of("acme", "maya", "globex"), listed: true, scope: "personal" });
  expect(shown()).toEqual(["acme", "maya"]);
  await waitFor(() => expect(asked.has("globex")).toBe(true));
  await act(async () => asked.get("globex")!.fail());
  rerender({ rows: of("globex"), listed: true, scope: "org_globex" });
  expect(result.current).toBeNull();
  rerender({ rows: [], listed: null, scope: "personal" });
  expect(result.current).toBeNull();
  rerender({ rows: [], listed: true, scope: "personal" });
  expect(result.current).toEqual([]);
});
