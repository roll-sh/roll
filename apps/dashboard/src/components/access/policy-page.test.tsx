import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { CheckupAnswer, Policy, Simulation } from "@/lib/access-api";
import { AccessPolicy } from "./policy-page";

// The what-if answers when the test says so; a save answers with what it was given.
let replayed: (s: Simulation) => void = () => {};
const simulate = vi.fn((_change: unknown) => new Promise<Simulation>((answer) => (replayed = answer)));
const setPolicy = vi.fn(async (p: Policy) => p);
const policy = vi.fn(async (): Promise<Policy> => ({ max_days: null, require_expiry: false, max_idle_days: null }));
const checkup = vi.fn(async (): Promise<CheckupAnswer> => ({ computed_at: null, tokens: [] }));
const whoCan = vi.fn(async (_q: unknown) => ({ lines: [], total: 0, next: null, seen: "everyone" }));

vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: {
    me: async () => ({ kind: "operator", locked: true }),
    catalog: async () => ({ products: ["postgres", "redis", "secrets", "workspace"], actions: [], presets: [], routes: [], operator_only: [], api_url: "" }),
    policy: () => policy(),
    checkup: () => checkup(),
    simulate: (change: unknown) => simulate(change),
    setPolicy: (p: Policy) => setPolicy(p),
    whoCan: (q: unknown) => whoCan(q),
  },
}));
const view = (kind: string, ref: string, name: string) => [`${kind}:${ref}`, { kind, ref, name }] as const;
const shop = { id: "prj_shop", name: "shop", resources: [{ kind: "postgres", ref: "pg_1" }] };
const workspace = { projects: [shop], inventory: new Map([view("postgres", "pg_1", "orders"), view("redis", "rdb_1", "orders")]) };
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => workspace }));
vi.mock("./enterprise", () => ({ EnterprisePanel: () => null }));
vi.mock("../link", () => ({ Link: ({ children, href }: { children: React.ReactNode; href: string }) => <a href={href}>{children}</a> }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));

/** "Who can…" takes a thing by its name, two of one name told apart by kind and project; a pasted id works too. */
it("asks who can do something to what's picked by name, or to a pasted id", async () => {
  render(<AccessPolicy />);
  const what = await screen.findByRole("combobox", { name: "What" });
  const ask = screen.getByRole("button", { name: "Ask" });
  await userEvent.type(what, "orders");
  expect(ask).toBeDisabled();
  await userEvent.click(screen.getByRole("option", { name: /orders.*Postgres in shop/ }));
  await userEvent.click(ask);
  expect(whoCan).toHaveBeenLastCalledWith({ product: "postgres", resource: "pg_1", action: "write", environment: undefined, after: undefined });

  await userEvent.clear(what);
  await userEvent.type(what, "rdb_1{Enter}");
  expect(whoCan).toHaveBeenLastCalledWith(expect.objectContaining({ product: "redis", resource: "rdb_1" }));

  // One nobody listed: its kind has to be said.
  await userEvent.clear(what);
  await userEvent.type(what, "rdb_elsewhere");
  expect(ask).toBeDisabled();
  await userEvent.selectOptions(screen.getByRole("combobox", { name: "Kind" }), "redis");
  await userEvent.click(ask);
  expect(whoCan).toHaveBeenLastCalledWith(expect.objectContaining({ product: "redis", resource: "rdb_elsewhere" }));
});

/**
 * An edit to the policy (here the flow guard) isn't saved where it's made: the review shows what it
 * changes and replays it against the last week's requests, and Save waits for that answer.
 */
it("a policy edit is saved only from its review, once the what-if has answered", async () => {
  render(<AccessPolicy />);
  await userEvent.click(await screen.findByRole("radio", { name: "Is refused" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/asks →/)).toBeTruthy();
  expect(simulate).toHaveBeenCalledWith({ policy: { flow_guard: "refuse" }, replace: true });
  const save = within(dialog).getByRole("button", { name: "Save" });
  expect((save as HTMLButtonElement).disabled).toBe(true);
  expect(setPolicy).not.toHaveBeenCalled();

  replayed({ days: 7, since: 0, rows: [], totals: { replayed: 3, changed: 1, gained: 0, lost: 1, may: 0, skipped: 0 }, capped: false });
  await within(dialog).findByText(/1 that went through would be refused or asked/);
  await userEvent.click(save);
  await waitFor(() => expect(setPolicy).toHaveBeenCalledWith(expect.objectContaining({ flow_guard: "refuse" })));
});

/**
 * The policy is saved whole. Somebody saved it while the review was open: nothing is saved yet, the
 * review comes again with the policy as it is now, and what's saved then keeps their change.
 */
it("reviews a policy edit again on top of what somebody saved meanwhile", async () => {
  setPolicy.mockClear();
  policy.mockResolvedValueOnce({ max_days: 30, oauth_clients: ["claude.ai", "old.example"], version: "v1" });
  policy.mockResolvedValue({ max_days: 7, oauth_clients: ["claude.ai"], version: "v2" });
  render(<AccessPolicy />);
  await userEvent.click(await screen.findByRole("switch", { name: "Every token expires" }));
  const dialog = await screen.findByRole("dialog");
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  expect(await within(dialog).findByText(/Somebody changed the policy while this was open/)).toBeInTheDocument();
  expect(setPolicy).not.toHaveBeenCalled();
  expect(screen.getByRole("textbox", { name: "Longest lifetime in days", hidden: true })).toHaveValue("7");
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  await waitFor(() => expect(setPolicy).toHaveBeenCalledExactlyOnceWith({ max_days: 7, oauth_clients: ["claude.ai"], version: "v2", require_expiry: true }));
});

/**
 * A line of the policy that no request can meet protects nothing: it's marked, with why. A new
 * one can't be written that way: only what has environments is asked about them.
 */
it("marks a guardrail that matches nothing, and asks for an environment only where there are any", async () => {
  policy.mockResolvedValue({ never: [{ product: "secrets", actions: ["delete"], environments: ["pv-12"] }, { product: "redis", actions: ["delete"] }] });
  checkup.mockResolvedValue({ computed_at: null, tokens: [], policy: [{ list: "never", index: 0, why: '"pv-12" never matches a preview' }] });
  render(<AccessPolicy />);
  const marked = (await screen.findByText("Doesn't do what it says.")).closest("li")!;
  expect(marked).toHaveTextContent(/pv-12/);
  expect(screen.getAllByText("Doesn't do what it says.")).toHaveLength(1);

  await userEvent.click(screen.getByRole("button", { name: "Add something nobody may do" }));
  expect(screen.getByRole("textbox", { name: "Environments" })).toHaveValue("production");
  await userEvent.click(screen.getByRole("button", { name: "Kind" }));
  await userEvent.click(await screen.findByRole("menuitem", { name: "Postgres" }));
  expect(screen.queryByRole("textbox", { name: "Environments" })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Add" }));
  await screen.findByRole("dialog");
  expect(simulate).toHaveBeenLastCalledWith(expect.objectContaining({ policy: { never: expect.arrayContaining([{ product: "postgres", actions: ["delete"] }]) } }));
});
