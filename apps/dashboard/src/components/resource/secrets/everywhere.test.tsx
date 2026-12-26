import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { unfinished } from "@/lib/whose-tab";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Project } from "./data";
import { Everywhere } from "./everywhere";

const KEY = "STRIPE_SECRET_KEY";
/** What the server has: Production needs somebody's yes, Development doesn't. */
const server = vi.hoisted(() => ({ batch: vi.fn(), openRequest: vi.fn(), requests: [] as object[], changes: [] as { seq: number; path: string; message: string; at: number }[] }));
vi.mock("@/lib/secrets-api", async (all) => ({
  ...(await all<typeof import("@/lib/secrets-api")>()),
  findSecret: async (key: string) => ({ truncated: false, places: ["development", "production"].map((environment) => ({ project: "prj_1", project_name: "shop", environment, path: "/", key, version: 3, updated_at: 1, linked: false })) }),
  secretsApi: () => server,
}));
vi.mock("./read", async (all) => ({
  ...(await all<typeof import("./read")>()),
  read: async (path: string) => {
    if (path.includes("/requests?")) return { requests: path.includes("/production/") ? server.requests : [] };
    if (path.includes("/changes?")) return path.includes("/development/") || server.changes.some((c) => c.seq === 5) ? server.changes : [];
    if (path.endsWith("/members")) return [{ user: "usr_1", handle: "maya", role: "owner" }, { user: "usr_2", handle: "iris", role: "admin" }];
    return path.includes("/versions?") ? [] : null;
  },
}));
vi.mock("../address", () => ({ usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("./came", () => ({ useCame: () => ({ name: () => "" }) }));

const request = (state: string) => ({ id: "req_1", message: `replaced ${KEY} everywhere, 2026-12-24 04:52`, author: "usr_1", yours: true, waiting_on_you: false, at: Date.now(), state, reviews: [], gates: [{ approvals: 1, approved: 0 }], items: [{ key: KEY, path: "/", what: ["changed"], from_fp: "old", to_fp: "new" }] });
const cell = { fp: "old", version: 3 };
const of = {
  envs: [{ slug: "development", name: "Development" }, { slug: "production", name: "Production" }],
  secrets: [{ id: `/${KEY}`, key: KEY, path: "/", cells: { development: cell, production: cell } }],
  health: { at: 1, value: [], again: async () => {} },
  may: () => true,
  changed: () => {},
} as unknown as Project;
let shows = 0;
const show = () => render(<Everywhere name={KEY} of={of} project={{ id: "prj_1", name: "shop", resources: [] } as unknown as WorkspaceProject} close={() => {}} key={++shows} />);

beforeEach(async () => {
  const { SecretsError } = await import("@/lib/secrets-api");
  server.requests = [];
  server.changes = [];
  server.batch.mockImplementation(async (env: string) => {
    if (env === "production") throw new SecretsError("production is protected", 409, "approval_required");
    server.changes = [{ seq: 4, path: "/", message: `replaced ${KEY} everywhere, 2026-12-24 04:52`, at: Date.now() }];
  });
  server.openRequest.mockImplementation(async () => (server.requests = [request("open")])[0]);
});

it("says to end the old key only once no place waits for its new one", async () => {
  const { unmount } = show();
  fireEvent.change(await screen.findByLabelText("New value"), { target: { value: "example-new" } });
  expect(unfinished()).toBe(true);
  fireEvent.click(screen.getByText("Replace in 2 places"));
  await screen.findByText("Don't end the old one yet.");
  await screen.findByText("iris can approve it");
  expect(unfinished()).toBe(false);
  expect(document.body.textContent).not.toContain("end the old one where it came from");
  unmount();

  // Somebody who comes back finds it again, and hears when it was turned down.
  server.requests = [request("rejected")];
  forgetKnown();
  const again = show();
  await screen.findByText("Turned down, so it keeps the old one");
  expect(document.body.textContent).not.toContain("end the old one where it came from");
  again.unmount();

  server.requests = [request("applied")];
  server.changes = [{ seq: 5, path: "/", message: `replaced ${KEY} everywhere, 2026-12-24 04:52 (req_1)`, at: Date.now() }];
  forgetKnown();
  show();
  await screen.findByText(/end the old one where it came from/);
});
