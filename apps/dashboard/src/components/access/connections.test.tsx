import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Checkup, Grant, Rule, TokenPage, TokenQuery } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
import { Connections } from "./connections";
import { WorthALook } from "./overview";

const checkup: Checkup[] = [
  {
    grant: { id: "tok_old", name: "old-ci", kind: "token", last_used_at: null, expires_at: null, created_at: 0 },
    findings: [{ kind: "unused", why: "it never made a request in 90 days", fix: "revoke" }],
  },
  {
    grant: { id: "tok_root", name: "root", kind: "token", last_used_at: Date.now(), expires_at: null, created_at: 0 },
    findings: [
      { kind: "review_due", why: "it's due a review", fix: "edit" },
    ],
  },
  {
    grant: { id: "tok_agent", name: "my-agent", kind: "token", last_used_at: Date.now(), expires_at: null, created_at: 0 },
    // Full access is what its person chose: it isn't brought up.
    findings: [{ kind: "everything", why: "it may delete, reveal or administer every product's resources without asking", fix: "tighten" }],
  },
];
const READS: Rule[] = [{ product: "*", resources: "*", actions: { read: "allow" } }];
const update = vi.fn(async (_id: string, _patch: unknown) => ({}));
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
    catalog: async () => ({ products: ["postgres", "redis", "apps", "access"], actions: [], presets: [{ id: "read-only", name: "Read-only", description: "", rules: READS }], routes: [], operator_only: [], api_url: "" }),
    revoke: (id: string) => revoke(id),
    update: (id: string, patch: unknown) => update(id, patch),
    audit: async () => [],
    activity: async () => ({ calls: 0, tools: [], connections: [], days_asked: 7 }),
    latestAlerts: () => alerts(),
    machineClients: async () => [],
    workloads: async () => ({ tokens: [], next: null }),
  },
}));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ projects: [] }), workspaceState: () => ({ projects: [] }) }));
vi.mock("./use-waiting", () => ({ useWaiting: () => ({ requests: [], secrets: [], previews: [], count: 0, known: true, again: async () => {} }) }));
vi.mock("../link", () => ({ Link: ({ children, href, className }: { children: React.ReactNode; href: string; className?: string }) => <a href={href} className={className}>{children}</a> }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));

/** Above the log: what's worth a look about every connection, most serious first, fixed right there. */
it("leads with what needs attention, and ends an unused key there", async () => {
  render(<WorthALook />);
  const panel = (await screen.findByText(/Needs attention \(2\)/)).closest("section") ?? document.body;
  const names = within(panel as HTMLElement).getAllByRole("link").map((a) => a.textContent);
  expect(names.indexOf("root")).toBeLessThan(names.indexOf("old-ci"));
  const asked = vi.spyOn(window, "confirm").mockReturnValue(true);
  await userEvent.click(within(panel as HTMLElement).getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_old"));
  expect(asked).toHaveBeenCalledWith(expect.stringContaining("It was never used"));
});

/** Setting a client up by hand narrows the MCP URL it is given. */
it("gives clients set up by hand a narrowed URL", async () => {
  render(<Connections />);
  await userEvent.click(screen.getByRole("button", { name: /^Set it up by hand/ }));
  // Every client starts in search mode, and its checkbox turns it off.
  await userEvent.click(await screen.findByRole("tab", { name: "VS Code" }));
  await waitFor(() => expect(screen.getAllByText(/tools=search/).length).toBeGreaterThan(0));
  await userEvent.click(screen.getByRole("tab", { name: "Claude Code" }));
  await userEvent.click(screen.getByRole("checkbox", { name: /^Look tools up/ }));
  await waitFor(() => expect(screen.queryAllByText(/tools=search/)).toHaveLength(0));
  await userEvent.click(await screen.findByRole("button", { name: "Redis" }));
  expect(screen.getAllByText(/\/v1\/mcp\?toolsets=redis/).length).toBeGreaterThan(0);
  // Apps splits into areas: picking one narrows the URL to it.
  await userEvent.click(screen.getByRole("button", { name: "Apps" }));
  await userEvent.click(within(screen.getByRole("group", { name: "Apps areas" })).getByRole("button", { name: "Observe" }));
  expect(screen.getAllByText(/toolsets=apps\.observe,redis/).length).toBeGreaterThan(0);
});

/**
 * The list pages and searches on the server: Older asks for the next page by its cursor, a typed
 * word is the server's `q`, and a pasted key is sent as its hint, never itself.
 */
it("pages and searches on the server, sending a pasted key's hint only", async () => {
  render(<Connections />);
  expect(await screen.findByText("ci-1")).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Older" }));
  expect(await screen.findByText("ci-3")).toBeTruthy();
  expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ after: "p2", status: ["live", "suspended"] }));

  const search = screen.getByRole("textbox", { name: "Find a connection" });
  await userEvent.type(search, "deploy");
  await waitFor(() => expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ q: "deploy", after: undefined })));
  const secret = "rlt_abcdefghijklmnopqrstuvwxyz234567wxyz";
  await userEvent.clear(search);
  await userEvent.click(search);
  await userEvent.paste(secret);
  await waitFor(() => expect(tokens).toHaveBeenCalledWith(expect.objectContaining({ hint: "rlt_…wxyz" })));
  expect(await screen.findByText("ci-7")).toBeTruthy();
  expect(JSON.stringify(tokens.mock.calls)).not.toContain(secret);
});

/** A row opens to how much it may do, changed in one click, and to removing it, which is asked about first. */
it("changes how much a connection may do, and removes it, in its row", async () => {
  render(<Connections />);
  await userEvent.click((await screen.findByText("ci-2")).closest("button") as HTMLElement);
  const row = within(screen.getByText("ci-2").closest("li") as HTMLElement);
  await userEvent.click(await row.findByRole("radio", { name: "Read only" }));
  await waitFor(() => expect(update).toHaveBeenCalledWith("tok_2", { rules: READS }));
  vi.spyOn(window, "confirm").mockReturnValue(true);
  await userEvent.click(row.getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_2"));
});

/** A list that failed is said in words, never as the code that arrived, and one press reads it again. */
it("says what couldn't be read, and reads it again", async () => {
  alerts.mockRejectedValueOnce(new ApiError("internal_error", 500));
  render(<WorthALook />);
  const note = await screen.findByText(/Couldn't load alerts/);
  await userEvent.click(within(note.closest("[role=alert]") as HTMLElement).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText(/Couldn't load alerts/)).toBeNull());
});
