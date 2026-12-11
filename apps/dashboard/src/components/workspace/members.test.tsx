import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { Member, WorkspaceProject } from "@/lib/workspace-api";
import { NoticeHost } from "../notice-host";
import { ProjectMembers } from "./members";

const { workspace } = vi.hoisted(() => ({
  workspace: { members: vi.fn(), invites: vi.fn(), roles: vi.fn(), setRole: vi.fn(), events: vi.fn() },
}));
vi.mock("@/lib/workspace-api", async (orig) => ({ ...(await orig()), workspaceApi: workspace }));
vi.mock("@/lib/secrets-api", () => ({
  secretsApi: () => ({
    environments: async () => [
      { slug: "staging", kind: "standard", protected: false },
      { slug: "production", kind: "standard", protected: true },
    ],
  }),
}));
// The page's other sections read their own APIs.
vi.mock("./groups", () => ({ ProjectGroups: () => null }));
vi.mock("./elevation", () => ({ ProjectElevation: () => null }));
vi.mock("@/lib/accounts-api", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_ada", handle: "ada", admin: false } }),
}));

const member = (user: string, role: Member["role"], environments: string[] | null = null): Member => ({ project: "prj_1", user, handle: user.slice(4), role, environments, added_by: "usr_ada", added_at: 0 });

/** An admin picks a developer's environments from the project's own and saves them; the notice
 *  takes it back. */
it("picks a developer's environments, saves them, and undoes it", async () => {
  workspace.members.mockResolvedValue([member("usr_ada", "owner"), member("usr_bob", "developer")]);
  workspace.invites.mockResolvedValue([]);
  workspace.roles.mockResolvedValue({ roles: [], products: [], developer_default: "unprotected" });
  workspace.events.mockResolvedValue({ events: [], next: 0 });
  workspace.setRole.mockResolvedValue({});
  render(
    <>
      <ProjectMembers project={{ id: "prj_1", role: "owner" } as WorkspaceProject} />
      <NoticeHost />
    </>,
  );
  await userEvent.click(await screen.findByRole("button", { name: /^bob's environments: unprotected/ }));
  await userEvent.click(await screen.findByRole("button", { name: /^staging/ }));
  expect(screen.getByRole("button", { name: /^staging/ })).toHaveAttribute("aria-pressed", "true");
  // Nothing is saved until Save.
  expect(workspace.setRole).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(workspace.setRole).toHaveBeenCalledWith("prj_1", "usr_bob", "developer", ["staging"]);
  await userEvent.click(await screen.findByRole("button", { name: "Undo" }));
  expect(workspace.setRole).toHaveBeenLastCalledWith("prj_1", "usr_bob", "developer", null);
});
