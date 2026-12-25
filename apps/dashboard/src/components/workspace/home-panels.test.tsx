import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import type { Expected, Money } from "@/lib/home-money";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceState } from "@/lib/workspace-store";
import { FleetPanel, LoosePanel, MonthPanel } from "./home-panels";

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
