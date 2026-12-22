import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { resetShortcuts } from "@/lib/shortcuts";
import type { Shortcut, WorkspaceProject } from "@/lib/workspace-api";
import { Sidebar } from "./sidebar";

const { list, shortcuts } = vi.hoisted(() => ({ list: vi.fn(), shortcuts: { shortcuts: vi.fn(), pin: vi.fn(), unpin: vi.fn() } }));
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

  it("scopes the projects to the person's own or to an org's, and remembers the choice", async () => {
    render(<Sidebar onSearch={() => {}} />);
    // The projects wait behind their row until it's opened.
    expect(projects()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Projects" }));
    // Personal: what isn't in an org (theirs, and others' they were invited to).
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared"]);

    fireEvent.click(screen.getByRole("button", { name: /Context: ada/ }));
    const menu = screen.getByRole("menu", { name: "Switch context" });
    fireEvent.click(await within(menu).findByRole("menuitemradio", { name: /roll HQ/ }));

    expect(projects()).toEqual(["/dashboard/projects/platform"]);
    expect(screen.getByRole("button", { name: /Context: roll HQ/ })).toBeInTheDocument();
    expect(localStorage.getItem("roll.app.scope")).toBe("org_1");

    fireEvent.click(within(menu).getByRole("menuitemradio", { name: /ada/ }));
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared"]);
  });

  it("shows the project the viewer is in while the projects are shut, and only that one", () => {
    window.history.pushState({}, "", "/dashboard/projects/blog/previews");
    render(<Sidebar onSearch={() => {}} />);
    expect(projects()).toEqual(["/dashboard/projects/blog"]);
    window.history.pushState({}, "", "/");
  });

  it("lists another org's project where the viewer is, saying whose it is, and keeps the order they put the projects in", async () => {
    localStorage.setItem("roll.sidebar.projects", "1");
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

  it("shows an org whole in the person's own view, and takes it out again", async () => {
    const org = { id: rollhq.id, name: rollhq.name, display_name: rollhq.display_name };
    shortcuts.pin.mockImplementation(async (kind: Shortcut["kind"], ref: string): Promise<Shortcut> => {
      const made = { kind, ref, project: null, org, added_at: 1 };
      shortcuts.shortcuts.mockResolvedValue([made]);
      return made;
    });
    shortcuts.unpin.mockResolvedValue(null);
    localStorage.setItem("roll.sidebar.projects", "1");
    render(<Sidebar onSearch={() => {}} />);
    // The org's project waits behind "1 more" until the person shows the org there.
    fireEvent.click(await screen.findByRole("button", { name: "1 more" }));
    fireEvent.click(await screen.findByRole("button", { name: "Choose what shows here" }));
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: /All its projects/ }));
    expect(shortcuts.pin).toHaveBeenCalledWith("org", "org_1");
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    // Still their own view, with their own projects over the org's, which has a place of its own now.
    await waitFor(() => expect(screen.queryByRole("button", { name: "Show fewer" })).toBeNull());
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared", "/dashboard/projects/platform"]);

    await waitFor(() => expect(screen.queryByRole("menuitemcheckbox")).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "platform: more" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Unpin all of roll HQ" }));
    expect(shortcuts.unpin).toHaveBeenCalledWith("org", "org_1");
  });
});
