import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { resetShortcuts } from "@/lib/shortcuts";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Sidebar } from "./sidebar";

const { list, shortcuts } = vi.hoisted(() => ({ list: vi.fn(), shortcuts: { shortcuts: vi.fn(), unpin: vi.fn() } }));
vi.mock("@/lib/workspace-api", async (orig) => {
  const api = await orig<typeof import("@/lib/workspace-api")>();
  return { ...api, workspaceApi: { ...api.workspaceApi, ...shortcuts } };
});
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: { list } }));
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_ada", handle: "ada" } }),
}));
vi.mock("@/lib/workspace-store", async (orig) => {
  const project = (id: string, owner: string): WorkspaceProject => ({ id, name: id, owner, description: "", icon: null, created_at: 0, resources: [] });
  const ws = { status: "ready", projects: [project("blog", "usr_ada"), project("platform", "org_1"), project("shared", "usr_grace")], inventory: new Map(), kinds: new Set(), spend: new Map(), staged: {} };
  return { ...(await orig()), useWorkspace: () => ws, loadWorkspace: vi.fn() };
});
// The sidebar's other rows read the agents' relay and the session's elevations: not this test's.
vi.mock("./agents", () => ({ useAgents: () => null, liveThreads: () => [], threadsOf: () => [] }));
vi.mock("./account", () => ({ AccountMenu: () => null }));
vi.mock("./elevation-notes", () => ({ ActiveElevations: () => null, ElevationOfferNote: () => null }));

const rollhq: Org = {
  id: "org_1",
  name: "rollhq",
  display_name: "roll HQ",
  kind: "org",
  base_repo_permission: "read",
  base_project_role: "viewer",
  created_by: "usr_ada",
  created_at: 0,
  role: "owner",
  members: 3,
};

const projects = () => screen.getAllByRole("link").map((a) => a.getAttribute("href")).filter((h) => h?.startsWith("/dashboard/projects/"));

describe("the app's context switcher", () => {
  beforeEach(() => {
    resetOrgs();
    resetShortcuts();
    localStorage.clear();
    list.mockResolvedValue([rollhq]);
    shortcuts.shortcuts.mockResolvedValue([]);
  });

  it("shows every project, the context's own first, folds them away but for the one the viewer is in, and remembers the context", async () => {
    window.history.pushState({}, "", "/dashboard/projects/blog/previews");
    render(<Sidebar onSearch={() => {}} />);
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared", "/dashboard/projects/platform"]);

    fireEvent.click(screen.getByRole("button", { name: /Context: ada/ }));
    const menu = screen.getByRole("menu", { name: "Switch context" });
    fireEvent.click(await within(menu).findByRole("menuitemradio", { name: /roll HQ/ }));
    expect(projects()).toEqual(["/dashboard/projects/platform", "/dashboard/projects/blog", "/dashboard/projects/shared"]);
    expect(screen.getByRole("button", { name: /Context: roll HQ/ })).toBeInTheDocument();
    expect(localStorage.getItem("roll.app.scope")).toBe("org_1");

    fireEvent.click(screen.getByRole("button", { name: "Projects" }));
    expect(projects()).toEqual(["/dashboard/projects/blog"]);
    window.history.pushState({}, "", "/");
  });

  it("lists another org's project where the viewer is, saying whose it is, and keeps the order they put the projects in", async () => {
    window.history.pushState({}, "", "/dashboard/projects/platform");
    const { unmount } = render(<Sidebar onSearch={() => {}} />);
    // Still in their own context: the org's project says it's the org's.
    const platform = await screen.findByRole("link", { name: /^platform.*roll HQ$/ });
    expect(screen.getByRole("button", { name: /Context: ada/ })).toBeInTheDocument();
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared", "/dashboard/projects/platform"]);

    // ⌥↑ moves it a step (as a drag does), and it stays there on the next visit and on other pages.
    fireEvent.keyDown(platform, { key: "ArrowUp", altKey: true });
    fireEvent.keyDown(platform, { key: "ArrowUp", altKey: true });
    expect(projects()).toEqual(["/dashboard/projects/platform", "/dashboard/projects/blog", "/dashboard/projects/shared"]);
    unmount();
    window.history.pushState({}, "", "/");
    render(<Sidebar onSearch={() => {}} />);
    expect(projects()).toEqual(["/dashboard/projects/platform", "/dashboard/projects/blog", "/dashboard/projects/shared"]);
  });
});
