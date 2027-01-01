import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { orgsState, resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { api, resetApi } from "@/test/api";
import { NewOrg } from "./new-org";

const { create, proveName, affiliated, createAffiliated } = vi.hoisted(() => ({ create: vi.fn(), proveName: vi.fn(), affiliated: vi.fn(), createAffiliated: vi.fn() }));
vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/orgs-api", async (orig) => {
  const real = await orig<typeof import("@/lib/orgs-api")>();
  return { ...real, orgsApi: { ...real.orgsApi, create, proveName, affiliated, createAffiliated } };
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
    [create, proveName, affiliated, createAffiliated].forEach((f) => f.mockReset());
    affiliated.mockResolvedValue({ parent: null, orgs: [], asks: [] });
  });

  it("asks for a name, takes its address from it, and asks for another only where that one's taken", async () => {
    api.checkName.mockImplementation(async (name: string) => (name === "acme-inc" ? { name, available: false, reason: "taken", message: null } : { name, available: true, reason: null, message: null }));
    create.mockResolvedValue(acme);
    const made = vi.fn();
    render(<NewOrg onMade={made} />);
    const button = screen.getByRole("button", { name: "Make organisation" });
    expect(screen.queryByLabelText("Address")).toBeNull();

    fireEvent.change(screen.getByLabelText("Organisation name"), { target: { value: "Acme, Inc." } });
    const address = await screen.findByLabelText("Address");
    expect(address).toHaveValue("acme-inc");
    expect(button).toBeDisabled();

    fireEvent.change(address, { target: { value: "acme" } });
    // This install's own address (lib/site.ts), never roll.sh on a self-hosted one.
    expect(await screen.findByText(`${window.location.host}/acme is free`)).toBeInTheDocument();
    fireEvent.click(button);

    await vi.waitFor(() => expect(made).toHaveBeenCalledWith(acme));
    expect(create).toHaveBeenCalledWith("acme", "Acme, Inc.");
    expect(orgsState().orgs.map((o) => o.name)).toEqual(["acme"]);
  });

  it("gives a well-known name to whoever adds the record at its domain", async () => {
    let proved = false;
    api.checkName.mockImplementation(async (name: string) => (proved ? { name, available: true, reason: null, message: null } : { name, available: false, reason: "kept_for", message: "", domain: "stripe.com" }));
    const record = { name: "stripe", domain: "stripe.com", dns: { name: "_roll-name.stripe.com", value: "roll-name=abc" } };
    proveName.mockImplementation(async () => ({ ...record, proved }));
    render(<NewOrg onMade={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Organisation name"), { target: { value: "Stripe" } });
    fireEvent.click(await screen.findByRole("button", { name: "It's ours" }));
    expect(await screen.findByText("roll-name=abc")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    expect(await screen.findByText(/It isn't there yet/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Make organisation" })).toBeDisabled();
    proved = true;
    fireEvent.click(await screen.findByRole("button", { name: "Check" }));
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Make organisation" })).toBeEnabled());
  });

  it("makes one affiliated with an organisation they manage: paid for and open to its people, and not said publicly", async () => {
    resetOrgs({ status: "ready", orgs: [acme] });
    api.checkName.mockImplementation(async (name: string) => ({ name, available: true, reason: null, message: null }));
    createAffiliated.mockResolvedValue({ ...acme, id: "org_2", name: "rocket", display_name: "Rocket" });
    const made = vi.fn();
    render(<NewOrg onMade={made} under={acme} />);
    fireEvent.change(screen.getByLabelText("Organisation name"), { target: { value: "Rocket" } });
    expect(await screen.findByText(`${window.location.host}/rocket is free`)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("switch", { name: "Members too" }));
    fireEvent.click(screen.getByRole("button", { name: "Make organisation" }));

    await vi.waitFor(() => expect(made).toHaveBeenCalled());
    expect(createAffiliated).toHaveBeenCalledWith("org_1", "rocket", "Rocket", { public: false, pays: true, access: "admins" });
    expect(create).not.toHaveBeenCalled();
  });
});
