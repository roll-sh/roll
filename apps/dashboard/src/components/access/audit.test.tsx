import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { AuditEvent, AuditFilter } from "@/lib/access-api";
import { Audit } from "./audit";

/** The log: events numbered down from `top`, one a second, newest first, a page of 100 at most. */
let top = 300;
const event = (n: number) => ({ id: `ev_${n}`, at: n * 1000, grant_id: null, grant_name: null, source: "api", tool: null, method: "GET", route: "/v1/projects/{id}", product: "postgres", action: "read", resource: `main-${n}`, decision: "allow", approval: null, status: 200, args: {}, ip: null, duration_ms: 1 }) as unknown as AuditEvent;
const audit = vi.fn(async (q: AuditFilter & { limit?: number }) => {
  const from = q.before === undefined ? top : Math.min(top, q.before / 1000 - 1);
  return Array.from({ length: Math.max(0, Math.min(q.limit ?? 100, from)) }, (_, i) => event(from - i));
});

vi.mock("@/lib/access-api", async (orig) => ({ ...(await orig<typeof import("@/lib/access-api")>()), accessApi: { audit: (q: AuditFilter) => audit(q), tokens: async () => ({ tokens: [] }), me: async () => ({ kind: "operator", locked: true }) }, approvalsApi: { approvals: async () => [] } }));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ projects: [], inventory: new Map() }) }));
vi.mock("./use-products", () => ({ useProducts: () => ["postgres"] }));
vi.mock("@/lib/accounts-api", () => ({ accountsApi: { users: async () => [] } }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: ReactNode }) => <>{children}</>, relative: () => "now" }));
vi.mock("./sinks", () => ({ Sinks: () => null }));

afterEach(() => {
  vi.useRealTimers();
  top = 300;
});

/** Paging back through an incident: the 15-second refresh adds what's new on top and keeps every
 *  older page that was opened (it replaced the list with the newest 100). */
it("keeps the older pages it opened when it refreshes", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  render(<Audit />);
  expect(await screen.findByText("main-300")).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Older" }));
  expect(await screen.findByText("main-150")).toBeTruthy();
  top = 305;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(15_000);
  });
  expect(await screen.findByText("main-305")).toBeTruthy();
  expect(screen.getByText("main-150")).toBeTruthy();
  // Nothing twice, nothing missing between the newest page and the older one.
  expect(screen.getAllByText(/^main-\d+$/).length).toBe(205);
});

/** A view of several kinds of rows asks for each and shows them as one list, and what's typed narrows it by its id. */
it("puts a view's kinds together, and narrows by an id that isn't on a canvas", async () => {
  render(<Audit />);
  await screen.findByText("main-300");
  audit.mockImplementation(async (q) => (q.decision === "ask" ? [event(8), event(3)] : q.decision === "ask (unusual)" ? [event(5)] : []));
  await userEvent.click(screen.getByRole("button", { name: "Asked" }));
  await waitFor(() => expect(screen.getAllByText(/^main-\d+$/).map((x) => x.textContent)).toEqual(["main-8", "main-5", "main-3"]));
  await userEvent.type(screen.getByRole("combobox", { name: "Search the log" }), "proj_gone{Enter}");
  await waitFor(() => expect(audit).toHaveBeenLastCalledWith(expect.objectContaining({ resource: "proj_gone" })));
  await userEvent.click(screen.getByRole("button", { name: "Stop narrowing to proj_gone" }));
  await waitFor(() => expect(audit.mock.lastCall?.[0]).not.toHaveProperty("resource"));
});
