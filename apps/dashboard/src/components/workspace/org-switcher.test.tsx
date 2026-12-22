import { fireEvent, render, renderHook, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { orgsState, resetOrgs, useFollowScope } from "@/lib/org-scope";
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

  it("shows an org whole in the person's own view, and takes it out again", async () => {
    const org = { id: rollhq.id, name: rollhq.name, display_name: rollhq.display_name };
    shortcuts.pin.mockImplementation(async (kind: Shortcut["kind"], ref: string): Promise<Shortcut> => ({ kind, ref, project: null, org, added_at: 1 }));
    shortcuts.unpin.mockResolvedValue(null);
    render(<Sidebar onSearch={() => {}} />);

    fireEvent.click(await screen.findByRole("button", { name: /Show your organisations' projects here/ }));
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: /All its projects/ }));
    expect(shortcuts.pin).toHaveBeenCalledWith("org", "org_1");
    const theirs = screen.getByRole("region", { name: "From your organisations" });
    expect(await within(theirs).findByRole("link", { name: /platform/ })).toHaveAttribute("href", "/dashboard/projects/platform");
    // Still their own view, with their own projects over the org's.
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared", "/dashboard/projects/platform"]);

    fireEvent.click(within(theirs).getByRole("button", { name: "Unpin roll HQ" }));
    expect(projects()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/shared"]);
  });
});

/** An org's project opens in the org's context, unless the person shows it in their own view: then
 *  they stay there, and nothing moves until that's known. */
it("stays in the person's own view for an org's project they show there", () => {
  resetOrgs({ status: "ready", orgs: [rollhq] });
  const { rerender } = renderHook(({ shown }: { shown: boolean | null }) => useFollowScope("org_1", shown), { initialProps: { shown: null as boolean | null } });
  expect(orgsState().scope).toBe("personal");
  rerender({ shown: true });
  expect(orgsState().scope).toBe("personal");
  rerender({ shown: false });
  expect(orgsState().scope).toBe("org_1");
});
