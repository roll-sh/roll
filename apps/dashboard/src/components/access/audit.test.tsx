import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { AuditEvent, AuditFilter } from "@/lib/access-api";
import { Audit } from "./audit";

/** The log: events numbered down from `top`, one a second, newest first, a page of 100 at most. */
let top = 300;
const event = (n: number) => ({ id: `ev_${n}`, at: n * 1000, grant_id: null, grant_name: null, source: "api", tool: null, method: "GET", route: `/v1/route-${n}`, product: "postgres", action: "read", resource: null, decision: "allow", approval: null, status: 200, args: {}, ip: null, duration_ms: 1 }) as unknown as AuditEvent;
const audit = vi.fn(async (q: AuditFilter & { limit?: number }) => {
  const from = q.before === undefined ? top : Math.min(top, q.before / 1000 - 1);
  return Array.from({ length: Math.max(0, Math.min(q.limit ?? 100, from)) }, (_, i) => event(from - i));
});

vi.mock("@/lib/access-api", async (orig) => ({ ...(await orig<typeof import("@/lib/access-api")>()), accessApi: { audit: (q: AuditFilter) => audit(q), tokens: async () => ({ tokens: [] }) } }));
vi.mock("@/lib/accounts-api", () => ({ accountsApi: { users: async () => [] } }));
vi.mock("./shell", () => ({ AccessShell: ({ children }: { children: ReactNode }) => <>{children}</>, relative: () => "now" }));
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
  expect(await screen.findByText("/v1/route-300", { exact: false })).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Older" }));
  expect(await screen.findByText("/v1/route-150", { exact: false })).toBeTruthy();
  top = 305;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(15_000);
  });
  expect(await screen.findByText("/v1/route-305", { exact: false })).toBeTruthy();
  expect(screen.getByText("/v1/route-150", { exact: false })).toBeTruthy();
  // Nothing twice, nothing missing between the newest page and the older one.
  expect(screen.getAllByText(/\/v1\/route-\d+/).length).toBe(205);
});
