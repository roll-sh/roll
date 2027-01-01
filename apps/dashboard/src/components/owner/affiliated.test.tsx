import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { MarkStateProvider } from "@/components/mark-state";
import type { Affiliated, Affiliation, AffiliationAsk, Org } from "@/lib/orgs-api";
import { AffiliatedOrgs } from "./affiliated";

const { orgs } = vi.hoisted(() => ({
  orgs: { list: vi.fn(async () => []), affiliated: vi.fn(), affiliate: vi.fn(), unaffiliate: vi.fn(), acceptAffiliation: vi.fn(), dropAffiliationAsk: vi.fn() },
}));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig<object>()), orgsApi: orgs }));
vi.mock("@/components/link", () => ({ Link: (p: React.ComponentProps<"a">) => <a {...p} /> }));

const acme = { id: "org_1", name: "acme", display_name: "Acme", role: "owner", members: 9 } as Org;
const rocket: Affiliation = { org: "org_2", name: "rocket", display_name: "Rocket", members: 4, role: "owner", public: false, pays: true, access: "admins", since: 0 };
const ask: AffiliationAsk = { id: "oaf_1", org: "org_3", name: "nimbus", display_name: "Nimbus", as: "child", sent: false, linked: false, by: "grace", public: true, pays: true, access: "none", created_at: 0, expires_at: 1 };
const show = (at: Partial<Affiliated>, org = acme) => {
  orgs.affiliated.mockResolvedValue({ parent: null, orgs: [], asks: [], most: 50, ...at });
  render(
    <MarkStateProvider>
      <ConfirmHost />
      <AffiliatedOrgs org={org} />
    </MarkStateProvider>,
  );
};

beforeEach(() => Object.values(orgs).forEach((f) => f.mockClear()));

it("turns something on at once, and asks first where somebody loses something by it", async () => {
  orgs.affiliate.mockResolvedValue({ affiliation: rocket, ask: null });
  show({ orgs: [rocket] });
  await userEvent.click(await screen.findByRole("button", { name: /Rocket/ }));
  await userEvent.click(screen.getByRole("switch", { name: "Show it publicly" }));
  await vi.waitFor(() => expect(orgs.affiliate).toHaveBeenCalledWith("org_1", "org_2", { public: true }));

  await userEvent.click(screen.getByRole("switch", { name: "Acme pays" }));
  const question = await screen.findByRole("dialog", { name: /Stop paying for Rocket/ });
  expect(orgs.affiliate).toHaveBeenCalledTimes(1);
  await userEvent.click(within(question).getByRole("button", { name: "Stop paying" }));
  await vi.waitFor(() => expect(orgs.affiliate).toHaveBeenLastCalledWith("org_1", "org_2", { pays: false }));
});

it("shows what the other org's owners haven't answered yet at its own switch, off", async () => {
  show({ orgs: [{ ...rocket, pays: false }], asks: [{ ...ask, org: "org_2", name: "rocket", display_name: "Rocket", sent: true, linked: true, public: false }] });
  await userEvent.click(await screen.findByRole("button", { name: /Rocket/ }));
  expect(screen.getByRole("switch", { name: "Acme pays" })).not.toBeChecked();
  expect(screen.getByText("Waiting for an owner of Rocket to say yes")).toBeInTheDocument();
});

it("an owner answers what another org asks; an admin reads it", async () => {
  orgs.acceptAffiliation.mockResolvedValue({});
  show({ asks: [ask] });
  expect(await screen.findByText(/Acme pays for what Nimbus uses/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Say yes" }));
  await vi.waitFor(() => expect(orgs.acceptAffiliation).toHaveBeenCalledWith("org_1", "oaf_1"));
});

it("an admin changes nothing of it", async () => {
  show({ orgs: [rocket], asks: [ask] }, { ...acme, role: "admin" });
  expect(await screen.findByText("An owner of Acme answers this.")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Say yes" })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: /Rocket/ }));
  screen.getAllByRole("switch").forEach((s) => expect(s).toBeDisabled());
  expect(screen.queryByRole("button", { name: "End affiliation" })).toBeNull();
});
