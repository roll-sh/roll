import type { ReactNode } from "react";
import { render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";

const navigate = vi.fn();
let search = "";
const router = { navigate, history: { location: { pathname: "/dashboard/open/redis/rdb_1", get search() { return search; } }, subscribe: () => () => {} } };
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<object>()), useRouter: () => router }));
vi.mock("@/components/app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => <main>{children}</main> }));
vi.mock("@/components/link", () => ({ Link: ({ children }: { children: ReactNode }) => <a>{children}</a> }));
vi.mock("@/lib/known", async (orig) => ({ ...(await orig<object>()), useKnown: () => ({}) }));
vi.mock("./page", async (orig) => ({ ...(await orig<object>()), opensPage: () => true }));
vi.mock("./pages", () => ({ ResourcePages: ({ project, cards, add }: { project: WorkspaceProject; cards: Map<string, ResourceView>; add?: () => void }) => <p>{`${project.name}: ${[...cards.values()].map((c) => c.name)}${add ? ", to add" : ""}`}</p> }));
vi.mock("./add-to-project", () => ({ AddToProject: () => null }));
const ws = { status: "ready", projects: [] as unknown[], inventory: new Map<string, unknown>(), unread: new Set() };
const keepUp = vi.fn(async () => {});
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ws, knowEarly: vi.fn(), loadWorkspace: vi.fn(), keepUp: () => keepUp() }));

const { OpenPage } = await import("./open-page");
const cache = { kind: "redis", ref: "rdb_1", name: "cache" };

beforeEach(() => {
  navigate.mockClear();
  keepUp.mockReset().mockResolvedValue();
  search = "";
  ws.projects = [];
  ws.inventory = new Map();
});

it("goes to its card on the canvas with what the address asked, in its own place in the history", async () => {
  search = "?place=keys&branch=try-it";
  window.location.hash = "#discover?q=1";
  ws.projects = [{ id: "prj_shop", resources: [{ ...cache, home: "here" }] }];
  render(<OpenPage kind="redis" of="rdb_1" />);
  await waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/projects/prj_shop?card=redis:rdb_1&place=keys&branch=try-it#discover?q=1", replace: true }));
  window.location.hash = "";
});

it("shows what's in no project by itself, and offers one", async () => {
  ws.inventory = new Map([["redis:rdb_1", cache]]);
  render(<OpenPage kind="redis" of="rdb_1" />);
  expect(await screen.findByText("Not in a project: cache, to add")).toBeTruthy();
  expect(navigate).not.toHaveBeenCalled();
});

it("reads everything once more for what it doesn't know, then says the same of what was never there and of what isn't theirs", async () => {
  render(<OpenPage kind="redis" of="rdb_1" />);
  expect(screen.queryByRole("heading")).toBeNull();
  expect((await screen.findByRole("heading")).textContent).toBe("Not found");
  expect(keepUp).toHaveBeenCalledTimes(1);
});

it("opens what was made since everything was read", async () => {
  keepUp.mockImplementation(async () => void (ws.inventory = new Map([["redis:rdb_1", cache]])));
  render(<OpenPage kind="redis" of="rdb_1" />);
  expect(await screen.findByText("Not in a project: cache, to add")).toBeTruthy();
  expect(screen.queryByText("Not found")).toBeNull();
});
