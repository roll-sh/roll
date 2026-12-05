import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { orgsState, resetOrgs } from "@/lib/org-scope";
import type { Org, OrgInvite } from "@/lib/orgs-api";
import { Invites } from "./invites";

const { orgs, workspace } = vi.hoisted(() => ({
  orgs: { myInvites: vi.fn(), accept: vi.fn(), decline: vi.fn(), get: vi.fn(), list: vi.fn() },
  workspace: { myInvites: vi.fn(), accept: vi.fn(), decline: vi.fn() },
}));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: orgs }));
vi.mock("@/lib/workspace-api", async (orig) => ({ ...(await orig()), workspaceApi: workspace }));
vi.mock("@/lib/workspace-store", () => ({ loadWorkspace: vi.fn(async () => {}) }));
vi.mock("@/lib/accounts-api", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_linus", handle: "linus", email: "linus@example.com" } }),
}));

const rollhq: Org = {
  id: "org_1",
  name: "rollhq",
  display_name: "roll HQ",
  kind: "org",
  base_repo_permission: "read",
  base_project_role: "viewer",
  created_by: "usr_ada",
  created_at: 0,
  role: "member",
  members: 3,
};
const invite: OrgInvite = { id: "oin_1", org: "org_1", org_name: "rollhq", handle: "linus", email: null, role: "member", state: "pending", created_by: "usr_ada", created_at: 0, expires_at: Date.UTC(2026, 11, 12) };

describe("an organisation invite", () => {
  beforeEach(() => {
    resetOrgs({ status: "ready" });
    for (const f of [...Object.values(orgs), ...Object.values(workspace)]) f.mockReset();
    workspace.myInvites.mockResolvedValue([]);
  });

  it("accepted from its link joins the org, which becomes the app's context", async () => {
    orgs.myInvites.mockResolvedValue([invite]);
    orgs.accept.mockResolvedValue({ org: "org_1", user: "usr_linus", handle: "linus", role: "member", added_by: "usr_ada", added_at: 1 });
    orgs.get.mockResolvedValue(rollhq);
    render(<Invites orgToken="rlv_secret" />);

    // The link's invite comes first, above the list of those waiting.
    fireEvent.click((await screen.findAllByRole("button", { name: "Accept" }))[0]);
    expect(await screen.findByRole("status")).toHaveTextContent("You're in rollhq.");
    expect(orgs.accept).toHaveBeenCalledWith("rlv_secret");
    expect(screen.getByRole("link", { name: "Open rollhq" })).toHaveAttribute("href", "/rollhq");
    expect(orgsState().scope).toBe("org_1");
    // The link's token is out of the address bar as soon as it's read.
    expect(window.location.search).not.toContain("rlv_secret");
  });
});
