import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { BillingSummary, Plan, PlansAndPrices, Statement } from "@/lib/billing-api";
import type { Org, OrgRole } from "@/lib/orgs-api";
import { orgsState } from "@/lib/org-scope";
import { BillingPage, leave } from "./billing-page";

const { billing, orgs, sandboxes } = vi.hoisted(() => ({
  billing: { plans: vi.fn(), summary: vi.fn(), days: vi.fn(), statement: vi.fn(), setCap: vi.fn(), checkout: vi.fn(), portal: vi.fn() },
  orgs: { get: vi.fn(), list: vi.fn() },
  // The owner's sandboxes name its machines on the bill; one it no longer has stays its id.
  sandboxes: { list: vi.fn(async () => ({ sandboxes: [{ machine: "mch_web", name: "web-sandbox" }] })) },
}));
vi.mock("@/lib/billing-api", async (orig) => ({ ...(await orig()), billingApi: billing }));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: orgs }));
vi.mock("@/lib/sandboxes-api", async (orig) => ({ ...(await orig()), sandboxesApi: sandboxes }));
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_grace", handle: "grace" } }),
}));

const plan = (id: string, name: string, price: string, included: string, checkout = true): Plan => ({
  id,
  name,
  price_usd: price,
  included_usd: included,
  asleep_free_gb: 40,
  cap: id === "free" ? "included" : id === "enterprise" ? "none" : "twice_price",
  checkout,
  quotas: { awake: 2, machines: 10 },
  ci: { free_minutes: 2000, vcpus: 16 },
  affiliated_orgs: id === "free" ? 2 : 50,
});
const plans: PlansAndPrices = {
  plans: [
    plan("free", "Free", "0.000000000", "5.000000000", false),
    plan("pro", "Pro", "20.000000000", "20.000000000"),
    plan("team", "Team", "100.000000000", "100.000000000"),
    plan("scale", "Scale", "500.000000000", "500.000000000"),
    plan("enterprise", "Enterprise", "0.000000000", "0.000000000", false),
  ],
  machines: {
    per: "second",
    shared: { vcpu_usd: "0", memory_gb_usd: "0", disk_gb_usd: "0" },
    vm: { vcpu_usd: "0", memory_gb_usd: "0", disk_gb_usd: "0" },
    premium: [],
    minimum_per_start_minutes: 1,
    minimum_from_memory_gb: 1,
  },
  ci: { per: "minute", vcpu_usd: "0.000600000", memory_gb_per_vcpu: 4 },
};
const summary = (p: "free" | "team", over: Partial<BillingSummary> = {}): BillingSummary => ({
  account: "org_1",
  kind: "org",
  paid_for: false,
  paid_by: null,
  orgs: [],
  plan: p,
  plan_name: p === "free" ? "Free" : "Team",
  price_usd: p === "free" ? "0.000000000" : "100.000000000",
  included_usd: p === "free" ? "5.000000000" : "100.000000000",
  asleep_free_gb: 40,
  period: "2026-12",
  usage_usd: "42.123456789",
  included_applied_usd: "42.123456789",
  overage_usd: "0.000000000",
  cap_usd: p === "free" ? "0.000000000" : "200.000000000",
  cap_default: true,
  capped: false,
  charged_usd: "0.000000000",
  charged_every_usd: p === "free" ? null : "100.000000000",
  subscribed: p !== "free",
  past_due_since: null,
  on_free_limits: false,
  starts: null,
  big_vms: false,
  custom: false,
  internal: null,
  internal_mark: null,
  ci: { free_minutes: 2000, vcpus: 16, used_minutes: 1240.4 },
  ...over,
});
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
const november: Statement = {
  account: "org_1",
  period: "2026-11",
  plan: "team",
  state: "settled",
  lines: [
    { product: "machines", resource: "mch_web", description: "shared-1x, 512 MB", quantity: 2_592_000, unit: "second", amount_usd: "96.330000001", free_usd: "0.000000000" },
    { product: "machines", resource: "mch_db", description: "vm-2x, 4 GB", quantity: 1_296_000, unit: "second", amount_usd: "31.001234567", free_usd: "1.500000000" },
  ],
  asleep_free_gb: 200,
  asleep_free_usd: "1.500000000",
  usage_usd: "127.331234568",
  price_usd: "100.000000000",
  included_usd: "100.000000000",
  included_applied_usd: "100.000000000",
  overage_usd: "27.331234568",
  cap_usd: "200.000000000",
  capped: false,
  overage_due_usd: "27.330000000",
  total_due_usd: "127.330000000",
  charged_usd: "27.330000000",
  invoice: { state: "charged" },
};
const empty = (period: string): Statement => ({ ...november, period, state: "open", lines: [], asleep_free_usd: "0", usage_usd: "0", overage_usd: "0", overage_due_usd: "0", total_due_usd: "0" });

const show = () =>
  render(
    <MarkStateProvider>
      <BillingPage owner={{ org: "rollhq" }} />
    </MarkStateProvider>,
  );

describe("an org's billing page", () => {
  beforeEach(() => {
    [...Object.values(billing), ...Object.values(orgs)].forEach((f) => f.mockReset());
    billing.plans.mockResolvedValue(plans);
    billing.days.mockResolvedValue({ account: "org_1", start: 20_786, usd: Array(30).fill("0.000000000") });
    orgs.list.mockResolvedValue([org("admin")]);
    billing.statement.mockImplementation(async (_o: unknown, p: string) => (p === "2026-11" ? november : empty(p)));
  });

  it("says who pays for an org that's paid for, with nothing to buy or cap", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    billing.summary.mockResolvedValue(summary("team", { paid_for: true, paid_by: { account: "org_9", name: "acme", display_name: "Acme" }, subscribed: false, cap_usd: null }));
    show();
    expect((await screen.findAllByText("Acme pays")).length).toBeGreaterThan(0);
    expect(screen.queryByRole("button", { name: /Choose|Change the cap/ })).toBeNull();
    expect(screen.queryByText("Spend cap")).toBeNull();
  });

  it("splits the month of an org that pays for others by who used it", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    const used = [
      { account: "org_1", name: "rollhq", display_name: "roll HQ", usage_usd: "30.000000000" },
      { account: "org_2", name: "rocket", display_name: "Rocket", usage_usd: "12.120000000" },
      { account: null, name: null, display_name: null, usage_usd: "0.003456789" },
    ];
    billing.summary.mockResolvedValue(summary("team", { orgs: used }));
    show();
    expect(await screen.findByRole("link", { name: /Rocket\s*\$12\.12/ })).toHaveAttribute("href", "/dashboard/orgs/rocket/billing");
    // One they may not know of is counted, without a name or a way to it.
    expect(screen.getByText("Others")).toBeInTheDocument();
  });

  it("sends an admin on free to Checkout for the plan they choose", async () => {
    orgs.get.mockResolvedValue(org("admin"));
    billing.summary.mockResolvedValue(summary("free"));
    billing.checkout.mockResolvedValue({ url: "http://127.0.0.1:12111/checkout/cs_1" });
    const to = vi.spyOn(leave, "to").mockImplementation(() => {});

    show();
    await userEvent.click(await screen.findByRole("button", { name: "Choose Team" }));
    // The org's billing is the org's context: the sidebar's spend card follows it.
    await vi.waitFor(() => expect(orgsState().scope).toBe("org_1"));
    await vi.waitFor(() => expect(to).toHaveBeenCalledWith("http://127.0.0.1:12111/checkout/cs_1"));
    expect(billing.checkout).toHaveBeenCalledWith({ org: "rollhq" }, "team");
    to.mockRestore();
  });

  // Back from Checkout before Stripe's webhook: it says so, reads the plan again until it's
  // subscribed, then says the plan; the parameter leaves the address bar.
  it("says where the plan stands when Checkout comes back", async () => {
    orgs.get.mockResolvedValue(org("admin"));
    billing.summary.mockResolvedValueOnce(summary("free")).mockResolvedValue(summary("team"));
    window.history.replaceState(null, "", "/dashboard/orgs/rollhq/billing?checkout=done");

    show();
    expect(await screen.findByText(/^Payment taken\. The plan changes here as soon as Stripe tells roll/)).toBeInTheDocument();
    // Taken out by an effect after that render: waited for, not read at once (CI's slower shards
    // read it in between).
    await vi.waitFor(() => expect(window.location.search).toBe(""));
    expect(await screen.findByText("You're on Team now.", {}, { timeout: 5000 })).toBeInTheDocument();
  });

  it("lets an admin change the cap, and shows a member the cap without the editor", async () => {
    orgs.get.mockResolvedValue(org("admin"));
    billing.summary.mockResolvedValue(summary("team"));
    billing.setCap.mockResolvedValue(summary("team", { cap_usd: "250.000000000", cap_default: false }));
    const admin = show();
    await userEvent.click(await screen.findByRole("button", { name: "Change the cap" }));
    const field = screen.getByRole("textbox", { name: "Spend cap in dollars" });
    await userEvent.clear(field);
    await userEvent.type(field, "250");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await vi.waitFor(() => expect(billing.setCap).toHaveBeenCalledWith({ org: "rollhq" }, "250"));
    admin.unmount();

    billing.statement.mockClear();
    orgs.get.mockResolvedValue(org("member"));
    show();
    expect(await screen.findByText("Owners and admins change the cap.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Change the cap" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Choose / })).toBeNull();
    // A member reads the summary only: statements are the admins' (the API's 403).
    expect(billing.statement).not.toHaveBeenCalled();
  });

  // Free stops at its included usage: there's no cap to raise, so it says what's used up and offers a plan.
  it("tells a free account at its included usage to upgrade, not to raise a cap", async () => {
    orgs.get.mockResolvedValue(org("admin"));
    billing.summary.mockResolvedValue(summary("free", { capped: true }));
    show();
    expect(await screen.findByText(/Free's included usage is used up/)).toBeInTheDocument();
    expect(screen.getAllByRole("link", { name: "Upgrade" }).some((l) => l.getAttribute("href") === "#plans")).toBe(true);
    expect(screen.queryByText("Raise the cap")).toBeNull();
    // What its free CI minutes have left, beside the plan's other limits.
    expect(screen.getByText("1,240 of 2,000")).toBeInTheDocument();
  });

  it("says a payment failed and how to pay it, not that a cap was reached", async () => {
    orgs.get.mockResolvedValue(org("admin"));
    billing.summary.mockResolvedValue(summary("team", { past_due_since: Date.now(), on_free_limits: true, capped: true }));
    show();
    expect(await screen.findByText(/^A payment failed/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Pay in the portal/ })).toBeInTheDocument();
    expect(screen.queryByText(/^At the spend cap/)).toBeNull();
  });

  // roll's own (plan `internal`): free, its usage shown with $0 due; nothing to buy, pay or cap.
  it("shows roll's own account as free, with no upgrade, payment or cap", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    billing.summary.mockResolvedValue(
      summary("free", { plan: "internal", plan_name: "Internal", included_usd: "0.000000000", cap_usd: null, capped: false, subscribed: false, internal: "roll" }),
    );
    show();
    expect(await screen.findByText("Internal · free")).toBeInTheDocument();
    expect(screen.getByText("used at list price, none of it charged")).toBeInTheDocument();
    expect(screen.getByText("$42.12")).toBeInTheDocument();
    for (const name of [/^Choose /, /Upgrade|Change plan/, /Payment and invoices/, /Change the cap/]) expect(screen.queryByRole("button", { name })).toBeNull();
    expect(screen.queryByRole("link", { name: /Upgrade|Change plan/ })).toBeNull();
    expect(screen.queryByText("Spend cap")).toBeNull();
  });

  it("opens a past month to the API's lines and totals, to the cent", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    billing.summary.mockResolvedValue(summary("team"));
    show();
    await userEvent.click(await screen.findByRole("button", { name: /November 2026/ }));
    expect(await screen.findByText("mch_web")).toBeInTheDocument();
    expect(screen.getByText("mch_db")).toBeInTheDocument();
    // A machine the owner's sandbox runs as is named by it, its id under the name.
    expect(screen.getAllByText("web-sandbox").length).toBeGreaterThan(0);
    expect(screen.getByText(/Sleeping machines kept \$1\.50 of disk for free/)).toBeInTheDocument();
    const total = (label: string) => document.querySelector(`[data-total="${label}"]`) as HTMLElement;
    // Each figure is the API's own amount (in its title) shown rounded to the cent, never re-added.
    expect(total("Usage")).toHaveAttribute("title", "$127.331234568");
    expect(total("Usage")).toHaveTextContent("$127.33");
    expect(total("Included usage")).toHaveTextContent("−$100.00");
    expect(total("Overage")).toHaveAttribute("title", "$27.331234568");
    expect(total("Overage due")).toHaveTextContent("$27.33");
    expect(total("Plan (team)")).toHaveTextContent("$100.00");
    expect(total("Total due")).toHaveAttribute("title", "$127.330000000");
    expect(total("Total due")).toHaveTextContent("$127.33");
  });

  // Nobody reads ids: a bill has a repository's and a machine's, and this month says them by name.
  it("says where this month's money went by name", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    billing.summary.mockResolvedValue(summary("team"));
    const line = (product: string, resource: string, description: string, amount_usd: string) => ({ product, resource, description, quantity: 1, unit: "hours", amount_usd, free_usd: "0.000000000" });
    billing.statement.mockImplementation(async (_o: unknown, p: string) => ({
      ...empty(p),
      lines: p === "2026-12" ? [line("machines", "mch_web", "shared-1x, 512 MB", "8.400000000"), line("machines", "mch_gone", "vm-2x, 4 GB", "1.100000000"), line("ci", "repo_7", "checks of rollhq/shop", "3.000000000"), line("ci", "", "free CI minutes", "-2.500000000")] : [],
    }));
    show();
    const went = (await screen.findByRole("heading", { name: "Where it went" })).closest("section")!;
    expect(went).toHaveTextContent(/web-sandboxshared-1x, 512 MB\$8\.40/);
    expect(went).toHaveTextContent("1 that isn't in your list$1.10");
    expect(went).toHaveTextContent("CI$0.50rollhq/shop$3.00Free minutes−$2.50");
    expect(went).not.toHaveTextContent(/mch_|repo_/);
  });

  it("says a statement it couldn't read, never an empty month, and reads it again", async () => {
    orgs.get.mockResolvedValue(org("owner"));
    billing.summary.mockResolvedValue(summary("team"));
    const ok = billing.statement.getMockImplementation()!;
    billing.statement.mockRejectedValue(new Error("Can't reach roll"));
    show();
    expect(await screen.findByText("This month's spend didn't load")).toBeInTheDocument();
    expect(await screen.findByText("Past months didn't load")).toBeInTheDocument();
    expect(screen.queryByText(/No past months yet/)).not.toBeInTheDocument();
    billing.statement.mockImplementation(ok);
    await userEvent.click(screen.getAllByRole("button", { name: "Try again" })[0]);
    expect(await screen.findByRole("button", { name: /November 2026/ })).toBeInTheDocument();
    expect(screen.queryByText("This month's spend didn't load")).not.toBeInTheDocument();
  });
});
