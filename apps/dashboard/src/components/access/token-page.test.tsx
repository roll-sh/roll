import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { AuditEvent, Grant } from "@/lib/access-api";
import { TokenPage } from "./token-page";

const workspace = vi.hoisted(() => ({ projects: [], inventory: new Map([["w", { kind: "postgres", ref: "prj_billing", name: "billing" }]]) }));
const grant: Grant = {
  id: "tok_1",
  name: "cursor",
  kind: "token",
  rules: [{ product: "postgres", resources: [{ id: "prj_billing" }], actions: { read: "allow" } }],
  temporary: [{ rule: { product: "postgres", resources: [{ id: "prj_billing" }], actions: { write: "allow" } }, until: Date.now() + 3600_000, approval: "apr_9" }],
  expires_at: null,
  ip_allow: [],
  created_by: "operator",
  created_at: 0,
  last_used_at: null,
  last_used_ip: null,
  revoked_at: null,
};
const event = { id: "ev_1", at: Date.now(), grant_id: "tok_1", grant_name: "ci", product: "postgres", action: "delete", decision: "deny", method: "DELETE", route: "/v1/projects/{id}", tool: null, resource: "prj_logs", status: 403 } as AuditEvent;
const revoke = vi.fn(async (_id: string) => ({ ...grant, revoked_at: Date.now() }));
const narrowed = [{ product: "postgres", resources: [{ id: "prj_billing" }], actions: { read: "allow" as const } }];
const update = vi.fn(async (_id: string, _patch: unknown) => grant);
const forget = vi.fn(async (_id: string, _approval: string) => grant);

vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: {
    token: async () => ({ ...grant }),
    audit: async () => [event],
    approvals: async () => [],
    networks: async () => [{ network: "203.0.113.0/24", first_at: 0, last_at: Date.now() }],
    agentSees: async () => ({
      live: true,
      context_tokens: 900,
      prompts: [],
      tools: [
        { name: "postgres_query", title: "Query", product: "postgres", read_only: true, destructive: false },
        { name: "postgres_execute", title: "Execute", product: "postgres", read_only: false, destructive: true },
      ],
    }),
    revoke: (id: string) => revoke(id),
    tighten: async () => ({ since: 0, days: 30, used: [{ product: "postgres", action: "read", resource: "prj_billing", count: 12, last_at: 0 }], rules: narrowed, from: grant.rules, narrower: true }),
    applyTighten: (id: string, from: unknown) => update(id, from),
    update: (id: string, patch: Partial<Grant>) => update(id, patch).then(() => Object.assign(grant, patch)),
    forget: (id: string, approval: string) => forget(id, approval),
    policy: async () => null,
    catalog: async () => ({ presets: [] }),
  },
}));
vi.mock("@/lib/workspace-resources", () => ({
  KIND_PRODUCT: { postgres: "postgres" },
  loadInventory: async () => ({ views: new Map(), kinds: new Set() }),
  resourcesByProduct: () => ({ postgres: [{ id: "prj_billing", name: "billing" }] }),
}));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => workspace }));
vi.mock("../link", () => ({ Link: ({ children, href }: { children: React.ReactNode; href: string }) => <a href={href}>{children}</a> }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));

/** A connection's page: what it may do and for a while by name (taking a while back), what it did lately, and removing it there. */
describe("the token page", () => {
  it("shows the token's rules and what it did, and removes it", async () => {
    render(<TokenPage id="tok_1" />);
    expect((await screen.findAllByText("Reads billing.")).length).toBeGreaterThan(0);
    expect(await screen.findByText("Changes billing. Reading isn't part of it.")).toBeTruthy();
    expect((await screen.findByText("Refused")).parentElement?.textContent).toBe("Tried to delete a Postgres database. Refused");
    // What an agent with it is offered over MCP.
    await userEvent.click(screen.getByRole("button", { name: /^Details/ }));
    expect(await screen.findByText(/offered 2 tools \(1 that change things\)/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Everything it did" }).getAttribute("href")).toBe("/dashboard/access/audit?grant=tok_1");
    vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
    await userEvent.click(screen.getByRole("button", { name: "Take back" }));
    await waitFor(() => expect(forget).toHaveBeenCalledWith("tok_1", "apr_9"));
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    expect(revoke).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(revoke).toHaveBeenCalledWith("tok_1"));
  });

  it("saves a limit as it's changed, and takes it back", async () => {
    render(<TokenPage id="tok_1" />);
    await userEvent.type(await screen.findByRole("textbox", { name: "Requests a minute" }), "60{Enter}");
    await waitFor(() => expect(update).toHaveBeenLastCalledWith("tok_1", { rate_per_minute: 60 }));
    await userEvent.click(await screen.findByRole("button", { name: "Undo" }));
    await waitFor(() => expect(update).toHaveBeenLastCalledWith("tok_1", { rate_per_minute: null }));
    // What isn't an address is said, and nothing is sent.
    const sent = update.mock.calls.length;
    await userEvent.type(screen.getByRole("textbox", { name: "Addresses it works from" }), "the office{Enter}");
    expect(await screen.findByText("the isn't an address or CIDR")).toBeTruthy();
    expect(update.mock.calls.length).toBe(sent);
  });

  it("tightens the token to what it used, in one click", async () => {
    render(<TokenPage id="tok_1" />);
    await userEvent.click(await screen.findByRole("button", { name: /^Details/ }));
    await userEvent.click(await screen.findByRole("button", { name: "See what it used" }));
    expect(await screen.findByText(/From 12 requests over 30 days/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Apply these rules" }));
    await waitFor(() => expect(update).toHaveBeenCalledWith("tok_1", grant.rules));
  });
});
