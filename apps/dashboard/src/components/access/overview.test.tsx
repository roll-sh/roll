import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Checkup, Grant, TokenPage, TokenQuery } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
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
const alerts = vi.fn(async (): Promise<unknown[]> => []);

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
    activity: async () => ({ calls: 0, tools: [], connections: [], days_asked: 7 }),
    latestAlerts: () => alerts(),
    machineClients: async () => [],
    workloads: async () => ({ tokens: [], next: null }),
  },
}));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ projects: [] }), workspaceState: () => ({ projects: [] }) }));
vi.mock("./use-waiting", () => ({ useWaiting: () => ({ requests: [], secrets: [], previews: [], count: 0 }) }));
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
    const asked = vi.spyOn(window, "confirm").mockReturnValue(true);
    await userEvent.click(within(panel as HTMLElement).getByRole("button", { name: "Revoke" }));
    await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_old"));
    expect(asked).toHaveBeenCalledWith(expect.stringContaining("It was never used"));

    // Every client starts in search mode, and its checkbox turns it off.
    await userEvent.click(await screen.findByRole("tab", { name: "VS Code" }));
    await waitFor(() => expect(screen.getAllByText(/tools=search/).length).toBeGreaterThan(0));
    await userEvent.click(screen.getByRole("tab", { name: "Claude Code" }));
    await waitFor(() => expect(screen.getAllByText(/tools=search/).length).toBeGreaterThan(0));
    await userEvent.click(screen.getByRole("checkbox", { name: /^Look tools up/ }));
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

/** A row's buttons are Edit and what the token needs now (a suspended one's Resume); the rest is behind "…", ending it too. */
it("keeps what a token doesn't need now behind its row's menu", async () => {
  tokens.mockResolvedValueOnce({ tokens: [{ ...grant(1), suspended: { at: 1, why: "admin", by: "operator" } }, grant(2)], next: null });
  render(<AccessOverview />);
  const row = (name: string) => within(screen.getByRole("link", { name }).closest("li") as HTMLElement);
  await screen.findByRole("link", { name: "ci-1" });
  expect(row("ci-1").getByRole("button", { name: "Resume" })).toBeTruthy();
  expect(row("ci-2").getAllByRole("button").map((b) => b.getAttribute("aria-label") ?? b.textContent)).toEqual(["Show details", "Edit", "More for ci-2"]);
  vi.spyOn(window, "confirm").mockReturnValue(true);
  await userEvent.click(row("ci-2").getByRole("button", { name: "More for ci-2" }));
  await userEvent.click(await screen.findByRole("menuitem", { name: /^Revoke/ }));
  await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_2"));
});

/** A list that failed is said in words, never as the code that arrived, and one press reads it again. */
it("says what couldn't be read, and reads it again", async () => {
  alerts.mockRejectedValueOnce(new ApiError("internal_error", 500));
  render(<AccessOverview />);
  const note = await screen.findByText(/Couldn't load alerts/);
  await userEvent.click(within(note.closest("[role=alert]") as HTMLElement).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText(/Couldn't load alerts/)).toBeNull());
});
