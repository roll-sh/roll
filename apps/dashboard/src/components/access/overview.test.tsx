import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Checkup, Grant, Policy, Simulation, TokenPage, TokenQuery } from "@/lib/access-api";
import { AccessOverview } from "./overview";

const checkup: Checkup[] = [
  {
    grant: { id: "tok_old", name: "old-ci", kind: "token", last_used_at: null, expires_at: null, created_at: 0 },
    findings: [{ kind: "unused", why: "it never made a request in 90 days", fix: "revoke" }],
  },
  {
    grant: { id: "tok_root", name: "root", kind: "token", last_used_at: Date.now(), expires_at: null, created_at: 0 },
    findings: [
      { kind: "everything", why: "it may delete, reveal or administer every product's resources without asking", fix: "tighten" },
      { kind: "never_expires", why: "it never expires", fix: "expire" },
    ],
  },
];
const revoke = vi.fn(async (_id: string) => ({}));
// The server's token list: two pages of live ones; a hint finds one.
const grant = (n: number): Grant => ({ id: `tok_${n}`, name: `ci-${n}`, kind: "token", rules: [], expires_at: null, ip_allow: [], created_by: "operator", created_at: 1000 - n, last_used_at: null, last_used_ip: null, revoked_at: null, hint: `rlt_…${String(n).padStart(4, "0")}` });
const tokens = vi.fn(async (q: TokenQuery = {}): Promise<TokenPage> => {
  if (q.hint) return { tokens: [grant(7)], next: null };
  if (q.q) return { tokens: [], next: null };
  return q.after === "p2" ? { tokens: [grant(3)], next: null } : { tokens: [grant(1), grant(2)], next: "p2" };
});
// The what-if answers when the test says so; a save answers with what it was given.
let replayed: (s: Simulation) => void = () => {};
const simulate = vi.fn((_change: unknown) => new Promise<Simulation>((answer) => (replayed = answer)));
const setPolicy = vi.fn(async (p: Policy) => p);

vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: {
    // Every product on: past VS Code's and Cursor's limits.
    toolsetCosts: async () => ({
      products: [{ product: "postgres", tools: 200, read_only: 80, context_tokens: 20000 }, { product: "apps", tools: 89, read_only: 50, context_tokens: 12000 }, { product: "access", tools: 5, read_only: 3, context_tokens: 400 }],
      areas: [{ toolset: "apps.observe", tools: 19, read_only: 15, context_tokens: 2900 }, { toolset: "apps.deploy", tools: 38, read_only: 12, context_tokens: 5700 }],
      search: { tools: 3, read_only: 2, context_tokens: 900 },
    }),
    tokens: (q?: TokenQuery) => tokens(q),
    me: async () => ({ kind: "operator", locked: true }),
    checkup: async () => ({ computed_at: Date.now(), tokens: checkup }),
    catalog: async () => ({ products: ["postgres", "redis", "apps", "access"], actions: [], presets: [], routes: [], operator_only: [], api_url: "" }),
    revoke: (id: string) => revoke(id),
    policy: async () => ({ max_days: null, require_expiry: false, max_idle_days: null }),
    simulate: (change: unknown) => simulate(change),
    setPolicy: (p: Policy) => setPolicy(p),
    notify: async () => ({ chat: null }),
  },
}));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ projects: [] }) }));
vi.mock("../link", () => ({ Link: ({ children, href, className }: { children: React.ReactNode; href: string; className?: string }) => <a href={href} className={className}>{children}</a> }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));

/**
 * The access page: what needs attention comes first, most serious first, and an unused token is
 * revoked right there; the connect panel's toolsets narrow the MCP URL a client is given.
 */
describe("the access page", () => {
  it("leads with what needs attention, and gives clients a narrowed URL", async () => {
    render(<AccessOverview />);
    const panel = (await screen.findByText(/Needs attention \(2\)/)).closest("section") ?? document.body;
    const names = within(panel as HTMLElement).getAllByRole("link").map((a) => a.textContent);
    expect(names.indexOf("root")).toBeLessThan(names.indexOf("old-ci"));
    await userEvent.click(within(panel as HTMLElement).getByRole("button", { name: "Revoke" }));
    await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_old"));

    // Every client starts in search mode, and its checkbox turns it off.
    await userEvent.click(await screen.findByRole("tab", { name: "VS Code" }));
    await waitFor(() => expect(screen.getAllByText(/tools=search/).length).toBeGreaterThan(0));
    await userEvent.click(screen.getByRole("tab", { name: "Claude Code" }));
    await waitFor(() => expect(screen.getAllByText(/tools=search/).length).toBeGreaterThan(0));
    await userEvent.click(screen.getByRole("checkbox", { name: /^Search:/ }));
    await waitFor(() => expect(screen.queryAllByText(/tools=search/)).toHaveLength(0));
    await userEvent.click(await screen.findByRole("button", { name: "Redis" }));
    expect(screen.getAllByText(/\/v1\/mcp\?toolsets=redis/).length).toBeGreaterThan(0);
    // Apps splits into areas: picking one narrows the URL to it.
    await userEvent.click(screen.getByRole("button", { name: "Apps" }));
    await userEvent.click(within(screen.getByRole("group", { name: "Apps areas" })).getByRole("button", { name: "Observe" }));
    expect(screen.getAllByText(/toolsets=apps\.observe,redis/).length).toBeGreaterThan(0);
  });
});

/**
 * An edit to the policy (here the flow guard) isn't saved where it's made: the review shows what it
 * changes and replays it against the last week's requests, and Save waits for that answer.
 */
it("a policy edit is saved only from its review, once the what-if has answered", async () => {
  render(<AccessOverview />);
  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "Flow guard" }), "refuse");
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/ask a person →/)).toBeTruthy();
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
 * The token list pages and searches on the server: Older asks for the next page by its cursor, a
 * typed word is the server's `q`, and a pasted token is sent as its hint, never itself.
 */
it("pages and searches the token list on the server, sending a pasted token's hint only", async () => {
  render(<AccessOverview />);
  expect(await screen.findByRole("link", { name: "ci-1" })).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Older" }));
  expect(await screen.findByRole("link", { name: "ci-3" })).toBeTruthy();
  expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ after: "p2", status: ["live", "suspended"] }));

  const search = screen.getByRole("textbox", { name: "Search tokens" });
  await userEvent.type(search, "deploy");
  await waitFor(() => expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ q: "deploy", after: undefined })));
  const secret = "rlt_abcdefghijklmnopqrstuvwxyz234567wxyz";
  await userEvent.clear(search);
  await userEvent.click(search);
  await userEvent.paste(secret);
  await waitFor(() => expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ hint: "rlt_…wxyz" })));
  expect(await screen.findByRole("link", { name: "ci-7" })).toBeTruthy();
  expect(JSON.stringify(tokens.mock.calls)).not.toContain(secret);
});
