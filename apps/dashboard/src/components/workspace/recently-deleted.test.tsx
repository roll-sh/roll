import { auto, desksState } from "@/lib/desks";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { resetOrgs } from "@/lib/org-scope";
import { RecentlyDeleted } from "./recently-deleted";

const H = 3_600_000;
const here = vi.hoisted(() => ({ projects: [] as object[], kinds: new Set<string>() }));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<object>()), useNavigate: () => vi.fn() }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<object>()), loadWorkspace: vi.fn(async () => {}), useWorkspace: () => here }));
vi.mock("../link", () => ({ Link: ({ children, href }: { children: React.ReactNode; href: string }) => <a href={href}>{children}</a> }));

type Answer = { status?: number; body: unknown };
/** A server that answers these, and 404 to anything else. What was written to it, in order. */
function server(answers: Record<string, () => Answer>) {
  const wrote: string[] = [];
  vi.stubGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const { method = "GET", body } = input instanceof Request ? input : (init ?? {});
    const path = `${method} ${new URL(input instanceof Request ? input.url : String(input), "http://roll.test").pathname}`;
    if (method !== "GET") wrote.push(`${path} ${body ?? ""}`.trim());
    const { status = 200, body: says } = answers[path]?.() ?? { status: 404, body: { error: "not found" } };
    return new Response(JSON.stringify(says), { status, headers: { "content-type": "application/json" } });
  });
  return wrote;
}
afterEach(() => {
  cleanup();
  forgetKnown();
  resetOrgs();
  here.projects = [];
  here.kinds = new Set();
  vi.unstubAllGlobals();
});

it("brings a deleted project back, under a new name when another one has its own", async () => {
  const gone = { id: "prj_1", name: "shop", icon: null, owner: "usr_1", deleted_at: Date.now() - 3.5 * H, deleted_by: "usr_2", deleted_by_name: "iris", until: Date.now() + 100 * H, members: 2, cards: 0, holds: "3 secrets", tokens: { count: 3, named: [{ id: "tok_1", name: "ci" }] } };
  let taken = true;
  const wrote = server({
    "GET /v1/workspace/deleted": () => ({ body: { days: 7, projects: [gone] } }),
    // The same project as roll secrets has it: it's listed once.
    "GET /v1/secrets/deleted": () => ({ body: [{ project: "prj_1", name: "shop", deleted_at: gone.deleted_at, deleted_by: "usr_2", purge_at: gone.until }] }),
    "POST /v1/workspace/projects/prj_1/restore": () => (taken ? { status: 409, body: { error: "a project named shop is there already", code: "name_taken" } } : { body: { project: { id: "prj_1", name: "shop-old" }, rotation_failed: [] } }),
  });
  render(<RecentlyDeleted desk={desksState().desks[0]} />);
  expect(await screen.findByText(/Deleted by iris 3 hours ago\. Gone for good in 4 days\. Comes back with its 2 people, its Secrets \(3 secrets\) and an empty canvas\./)).toHaveTextContent("3 access tokens open it again: ci and 2 more.");
  expect(screen.getByRole("link", { name: "ci" })).toHaveAttribute("href", "/dashboard/access/tokens/tok_1");

  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  const name = await screen.findByRole("textbox", { name: "A new name" });
  fireEvent.change(name, { target: { value: "shop-old" } });
  taken = false;
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(wrote).toEqual(["POST /v1/workspace/projects/prj_1/restore {}", 'POST /v1/workspace/projects/prj_1/restore {"name":"shop-old"}']));
  await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
});

it("still brings one back on a server that doesn't know /v1/workspace/deleted, the way roll secrets has", async () => {
  let left = [{ project: "prj_1", name: "shop", deleted_at: Date.now() - 3.5 * H, deleted_by: "usr_2", purge_at: Date.now() + 100 * H }];
  const wrote = server({
    "GET /v1/secrets/deleted": () => ({ body: left }),
    "POST /v1/secrets/projects/prj_1/recover": () => ((left = []), { body: { project: "prj_1", name: "shop", recovered_at: Date.now(), rotated: 0, rotation_failed: [] } }),
  });
  render(<RecentlyDeleted desk={desksState().desks[0]} />);
  expect(await screen.findByText(/Gone for good in 4 days\. Comes back with its people, its Secrets and the cards that were still on its canvas\./)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(screen.queryByText("Recently deleted")).toBeNull());
  expect(wrote).toEqual(["POST /v1/secrets/projects/prj_1/recover"]);
});

it("brings a deleted database back, says which project's it is, and asks nothing of a product that isn't run", async () => {
  here.kinds = new Set(["sqlite"]);
  here.projects = [{ id: "prj_1", name: "shop", owner: "org_1", resources: [{ kind: "sqlite", ref: "sq-1" }] }];
  let left = ["orders", "alone"].map((name, i) => ({ id: `sq-${i + 1}`, name, deleted_ms: Date.now() - 3.5 * H, purge_ms: Date.now() + 100 * H }));
  const mysql = vi.fn(() => ({ body: [] }));
  const wrote = server({
    "GET /v1/sqlite/databases": () => ({ body: left }),
    "GET /v1/mysql/databases": mysql,
    "POST /v1/sqlite/databases/sq-1/undelete": () => ((left = left.slice(1)), { body: {} }),
  });
  resetOrgs({ status: "ready", orgs: [{ id: "org_1", name: "acme", role: "owner" }] as never });
  // An organisation's space has its projects' alone.
  const org = render(<RecentlyDeleted desk={auto("org_1")} />);
  expect(await screen.findByText("orders in shop")).toBeInTheDocument();
  expect(screen.queryByText("alone")).toBeNull();
  org.unmount();
  render(<RecentlyDeleted desk={{ ...auto("personal"), all: ["personal", "org_1"] }} />);
  expect(await screen.findByText("alone")).toBeInTheDocument();
  expect(screen.getAllByText("SQLite database, deleted 3 hours ago. Gone for good in 4 days.")).toHaveLength(2);
  fireEvent.click(screen.getAllByRole("button", { name: "Bring it back" })[0]);
  await waitFor(() => expect(screen.queryByText("orders in shop")).toBeNull());
  expect(wrote).toEqual(["POST /v1/sqlite/databases/sq-1/undelete"]);
  expect(mysql).not.toHaveBeenCalled();
});
