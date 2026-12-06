import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { orgsState, resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { api, resetApi } from "@/test/api";
import { NewOrg } from "./new-org";

const { navigate, create } = vi.hoisted(() => ({ navigate: vi.fn(), create: vi.fn() }));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate }));
vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/orgs-api", async (orig) => {
  const real = await orig<typeof import("@/lib/orgs-api")>();
  return { ...real, orgsApi: { ...real.orgsApi, create } };
});

const acme: Org = {
  id: "org_1",
  name: "acme",
  display_name: "Acme",
  kind: "org",
  base_repo_permission: "read",
  base_project_role: "viewer",
  created_by: "usr_ada",
  created_at: 0,
  role: "owner",
  members: 1,
};

describe("making an organisation", () => {
  beforeEach(() => {
    resetApi();
    resetOrgs({ status: "ready" });
    navigate.mockReset();
    create.mockReset();
  });

  it("checks the name as it's typed, makes the org, switches to it and opens its settings", async () => {
    api.checkName.mockImplementation(async (name: string) =>
      name === "roll" ? { name, available: false, reason: "reserved", message: "reserved by roll.sh" } : { name, available: true, reason: null, message: null },
    );
    create.mockResolvedValue(acme);
    render(<NewOrg />);
    const button = screen.getByRole("button", { name: "Create organisation" });

    fireEvent.change(screen.getByLabelText("Organisation name"), { target: { value: "roll" } });
    expect(await screen.findByText("reserved")).toBeInTheDocument();
    expect(button).toBeDisabled();

    fireEvent.change(screen.getByLabelText("Organisation name"), { target: { value: "Acme" } });
    // This install's own address (lib/site.ts), never roll.sh on a self-hosted one.
    expect(await screen.findByText(`${window.location.host}/acme is free`)).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: "Acme, Inc." } });
    fireEvent.click(button);

    await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith({ href: "/acme?tab=settings" }));
    expect(create).toHaveBeenCalledWith("acme", "Acme, Inc.");
    expect(orgsState().orgs.map((o) => o.name)).toEqual(["acme"]);
    expect(orgsState().scope).toBe("org_1");
  });
});
