import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Sidebar } from "./sidebar";

const { list } = vi.hoisted(() => ({ list: vi.fn() }));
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
vi.mock("./agents", () => ({ SidebarAgents: () => null, useAgents: () => null, liveThreads: () => [], threadsOf: () => [] }));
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
    list.mockResolvedValue([rollhq]);
  });

  it("scopes the projects to the person's own or to an org's, and remembers the choice", async () => {
    render(<Sidebar onSearch={() => {}} />);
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
});
