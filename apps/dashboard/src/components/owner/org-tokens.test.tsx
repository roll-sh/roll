import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Grant } from "@/lib/access-api";
import type { Org } from "@/lib/orgs-api";
import { OrgTokens } from "./org-tokens";

const { access } = vi.hoisted(() => ({ access: { tokens: vi.fn(), suspend: vi.fn(), revoke: vi.fn(), resume: vi.fn() } }));
vi.mock("@/lib/access-api", async (orig) => ({ ...(await orig()), accessApi: access }));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: { members: async () => [{ user: "usr_linus", handle: "linus" }] } }));

const org: Org = { id: "org_1", name: "rollhq", display_name: "roll HQ", kind: "org", base_repo_permission: "read", base_project_role: "viewer", created_by: "usr_ada", created_at: 0, role: "admin", members: 3 };
const grant = (id: string, name: string, suspended = false) =>
  ({ id, name, kind: "token", user: "usr_linus", hint: `rlt_…${id.slice(-4)}`, last_used_at: null, suspended: suspended ? { at: 0, why: "org_admin", by: "usr_grace" } : null }) as unknown as Grant;

describe("tokens in an org", () => {
  it("lists the org's tokens and stops them, never resuming one", async () => {
    access.tokens.mockResolvedValue({ tokens: [grant("tok_live", "ci"), grant("tok_held", "deploy", true)], next: null });
    access.suspend.mockResolvedValue(grant("tok_live", "ci", true));
    render(
      <MarkStateProvider>
        <OrgTokens org={org} />
      </MarkStateProvider>,
    );
    const row = (name: string) => screen.getByText(name).closest("li") as HTMLElement;
    await screen.findByText("ci");
    expect(access.tokens).toHaveBeenCalledWith(expect.objectContaining({ org: "org_1" }));
    // Whose it is, by handle, never the account id.
    expect(await within(row("ci")).findByText(/@linus/)).toBeTruthy();
    expect(screen.queryByText(/usr_linus/)).toBeNull();
    // A suspended one: Revoke, no Suspend and never Resume (its owner's or a roll admin's).
    expect(within(row("deploy")).queryByRole("button", { name: /Suspend/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Resume/ })).toBeNull();
    await userEvent.click(within(row("ci")).getByRole("button", { name: /Suspend/ }));
    await vi.waitFor(() => expect(access.suspend).toHaveBeenCalledWith("tok_live"));
  });
});
