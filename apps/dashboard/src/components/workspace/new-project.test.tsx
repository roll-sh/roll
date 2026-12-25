import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Org } from "@/lib/orgs-api";
import { orgsState, resetOrgs } from "@/lib/org-scope";
import type { WorkspaceState } from "@/lib/workspace-store";
import { api, resetApi } from "@/test/api";
import { NewProjectDialog } from "./new-project";
import { setNewProjectOpen } from "./new-project-open";

const { orgs, ws, navigate } = vi.hoisted(() => ({
  orgs: { list: vi.fn(), create: vi.fn() },
  ws: { createProject: vi.fn(), stage: vi.fn(), deploy: vi.fn() },
  navigate: vi.fn(),
}));
vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig<typeof import("@/lib/orgs-api")>()), orgsApi: orgs }));
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig<typeof import("@/lib/accounts-session")>()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_ada", handle: "ada" } }),
}));
vi.mock("@/lib/workspace-store", async (orig) => ({
  ...(await orig<typeof import("@/lib/workspace-store")>()),
  useWorkspace: () => ({ projects: [], inventory: new Map(), kinds: new Set(["repo", "service", "postgres"]), staged: {} }) as unknown as WorkspaceState,
  workspace: ws,
}));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate }));
vi.mock("../agents/use-connection", async (orig) => ({ ...(await orig<typeof import("../agents/use-connection")>()), shownOwner: async () => "ada" }));

const acme: Org = { id: "org_acme", name: "acme", display_name: "", kind: "org", base_repo_permission: "read", base_project_role: "viewer", created_by: "usr_ada", created_at: 0, role: "owner", members: 1 };

beforeEach(() => {
  resetApi();
  resetOrgs({ status: "ready", orgs: [], scope: "personal" });
  Object.values(orgs).forEach((f) => f.mockReset());
  Object.values(ws).forEach((f) => f.mockReset());
  navigate.mockReset();
  orgs.list.mockResolvedValue([]);
  api.owners.mockResolvedValue([{ name: "ada", kind: "user", display_name: "ada" } as never]);
  api.info.mockResolvedValue({ auth: { required: true, caller: { kind: "user" } } } as never);
  api.checkName.mockResolvedValue({ available: true } as never);
});

describe("a new project's owner", () => {
  // A new org picked while making a project was made, and the project was left in the person's
  // own namespace. The org now comes first, and the project is made in it.
  it("makes a new organisation first and the project in it, then opens it there", async () => {
    const u = userEvent.setup();
    orgs.create.mockResolvedValue(acme);
    ws.createProject.mockResolvedValue({ id: "prj_1", owner: "org_acme", name: "shop", description: "", icon: null, created_at: 0, resources: [] });
    setNewProjectOpen(true);
    render(<NewProjectDialog />);

    await u.type(await screen.findByPlaceholderText("my-app"), "shop");
    await u.click(screen.getByRole("combobox", { name: "Project owner" }));
    await u.click(await screen.findByRole("option", { name: /New organisation/ }));
    await u.type(screen.getByRole("textbox", { name: "Organisation name" }), "acme");
    expect(await screen.findByText(/acme is free/)).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Create project" }));

    await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/projects/prj_1" }));
    expect(orgs.create).toHaveBeenCalledWith("acme");
    expect(ws.createProject).toHaveBeenCalledWith("shop", expect.objectContaining({ org: "org_acme" }));
    expect(orgs.create.mock.invocationCallOrder[0]).toBeLessThan(ws.createProject.mock.invocationCallOrder[0]);
    expect(orgsState().scope).toBe("org_acme");
  });
});

it("makes the database it starts with, and asks for the code on the canvas", async () => {
  const u = userEvent.setup();
  ws.createProject.mockResolvedValue({ id: "prj_1", owner: "usr_ada", name: "shop", description: "", icon: null, created_at: 0, resources: [] });
  ws.stage.mockReturnValue({ name: "shop-db" });
  setNewProjectOpen(true);
  render(<NewProjectDialog />);

  await u.click(await screen.findByRole("button", { name: /Postgres/ }));
  await u.click(screen.getByRole("button", { name: "Your code" }));
  await u.type(screen.getByRole("textbox", { name: "Name" }), "shop{Enter}");

  await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/dashboard/projects/prj_1?add=service" }));
  expect(ws.createProject).toHaveBeenCalledWith("shop", { org: undefined });
  expect(ws.stage.mock.calls).toEqual([["prj_1", "postgres", "shop-db"]]);
  expect(ws.deploy).toHaveBeenCalledWith("prj_1");
});
