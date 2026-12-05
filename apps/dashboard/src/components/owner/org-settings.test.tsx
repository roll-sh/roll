import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Org, OrgMember, OrgRole } from "@/lib/orgs-api";
import { Members } from "./org-settings";

const { orgs } = vi.hoisted(() => ({ orgs: { setRole: vi.fn(), removeMember: vi.fn(), leave: vi.fn() } }));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: orgs }));
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_grace", handle: "grace" } }),
}));

const org = (role: OrgRole): Org => ({
  id: "org_1",
  name: "rollhq",
  display_name: "roll HQ",
  kind: "org",
  base_repo_permission: "read",
  base_project_role: "viewer",
  created_by: "usr_ada",
  created_at: 0,
  role,
  members: 3,
});
const member = (handle: string, role: OrgRole): OrgMember => ({ org: "org_1", user: `usr_${handle}`, handle, role, added_by: "usr_ada", added_at: 0 });
const people = [member("ada", "owner"), member("grace", "admin"), member("linus", "member")];
const row = (handle: string) => screen.getByRole("link", { name: new RegExp(`^${handle}`) }).closest("li") as HTMLElement;

describe("changing roles in an org", () => {
  beforeEach(() => Object.values(orgs).forEach((f) => f.mockReset()));

  it("offers an admin what the API lets an admin do: roles up to admin, never an owner's row", async () => {
    orgs.setRole.mockResolvedValue(member("linus", "admin"));
    const reload = vi.fn(async () => {});
    render(
      <MarkStateProvider>
        <Members org={org("admin")} members={people} reload={reload} />
      </MarkStateProvider>,
    );
    // The owner: no role to change and no remove (the API's 403); their own row: only Leave.
    expect(within(row("ada")).queryByRole("combobox")).toBeNull();
    expect(within(row("ada")).queryByRole("button", { name: /Remove/ })).toBeNull();
    expect(within(row("grace")).queryByRole("combobox")).toBeNull();
    expect(within(row("grace")).getByRole("button", { name: "Leave" })).toBeInTheDocument();

    // The shared Select, never a native one: its list holds what the viewer may give.
    await userEvent.click(within(row("linus")).getByRole("combobox", { name: "linus's role" }));
    expect(await screen.findAllByRole("option")).toHaveLength(2);
    expect(screen.queryByRole("option", { name: /^owner/ })).toBeNull();
    await userEvent.click(screen.getByRole("option", { name: /^admin/ }));
    await vi.waitFor(() => expect(orgs.setRole).toHaveBeenCalledWith("org_1", "usr_linus", "admin"));
    expect(reload).toHaveBeenCalled();
  });

  it("offers an owner every role, on every row but their own", async () => {
    render(
      <MarkStateProvider>
        <Members org={org("owner")} members={people} reload={async () => {}} />
      </MarkStateProvider>,
    );
    await userEvent.click(within(row("ada")).getByRole("combobox", { name: "ada's role" }));
    expect(await screen.findAllByRole("option")).toHaveLength(3);
    expect(screen.getByRole("option", { name: /^owner/ })).toBeInTheDocument();
    expect(within(row("linus")).getByRole("button", { name: "Remove linus" })).toBeInTheDocument();
  });
});
