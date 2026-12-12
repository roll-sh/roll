import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { ChangeRequest, Environment, RequestState } from "@/lib/secrets-api";
import { RequestsPanel } from "./requests";

const request = (id: string, state: RequestState, at: number): ChangeRequest => ({
  id,
  environment: "production",
  path: "/",
  message: `${id}'s change`,
  by: "usr_ann",
  author: "usr_ann",
  yours: false,
  waiting_on_you: false,
  may_review: false,
  at,
  state,
  items: [{ key: "DATABASE_URL", path: "/", type: "shared", what: ["changed"], from_fp: null, to_fp: null }],
  reviews: [],
  approvals: state === "open" ? 0 : 1,
  approvals_needed: 1,
  gates: [{ approvals: 1, approval_ttl_days: 7, approved: state === "open" ? 0 : 1 }],
  applied_seq: state === "applied" ? 9 : null,
});

const all = [request("req_open", "open", 3), request("req_approved", "approved", 2), request("req_applied", "applied", 1)];
const api = {
  requests: vi.fn(async (_env: string, state?: RequestState) => all.filter((r) => !state || r.state === state)),
  request: vi.fn(async (_env: string, id: string) => all.find((r) => r.id === id)!),
  // The All tab's pages: two newest, then the oldest one.
  requestsPage: vi.fn(async (_env: string, q: { before?: string }) => (q.before ? { requests: all.slice(2) } : { requests: all.slice(0, 2), next: "req_approved" })),
};
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api, project: { id: "prj_1", name: "shop" } }) }));
vi.mock("@/lib/workspace-api", () => ({ workspaceApi: { members: async () => [] } }));

const env = { slug: "production", name: "Production", protected: true, approvals: 1 } as Environment;

describe("the change requests panel", () => {
  it("opens the request a link names whatever its state, and its Open tab holds approved ones waiting for Apply", async () => {
    render(<RequestsPanel env={env} focus="req_applied" onChanged={() => {}} />);

    // The mail's link, to a request applied since: shown, picked out, on the Open tab.
    const linked = await screen.findByText("req_applied's change");
    expect(linked.closest("article")?.getAttribute("aria-current")).toBe("true");

    const approved = (await screen.findByText("req_approved's change")).closest("article")!;
    expect(within(approved).getByRole("button", { name: "Apply" })).toBeTruthy();
    expect(screen.getByText("req_open's change")).toBeTruthy();
    // Nobody here may review: no Approve on the open one.
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
  });

  it("reads the All tab a page at a time, Older going back until the first", async () => {
    render(<RequestsPanel env={env} onChanged={() => {}} />);
    const tab = await screen.findByRole("button", { name: "All" });
    await act(async () => void fireEvent.click(tab));
    await screen.findByText("req_approved's change");
    expect(screen.queryByText("req_applied's change")).toBeNull();
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Older" })));
    expect(api.requestsPage).toHaveBeenLastCalledWith("production", { limit: 50, before: "req_approved" });
    expect(await screen.findByText("req_applied's change")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Older" })).toBeNull();
  });
});
