import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { askLine } from "@/lib/access-about";
import type { Approval } from "@/lib/access-api";
import { answerHref, asksToBe } from "@/lib/access-approvals";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceState } from "@/lib/workspace-store";
import { Approvals } from "./approvals";
import { useCounted, WaitingApprovals } from "./waiting";

const pending = vi.hoisted(() => ({ list: [] as object[] }));
const approve = vi.fn(async (_id: string) => ({}));
const deny = vi.fn(async (_id: string) => ({}));
vi.mock("@/lib/access-approvals", async (orig) => ({ ...(await orig<typeof import("@/lib/access-approvals")>()), approvalsApi: { approvals: async () => pending.list, approve: (id: string) => approve(id), deny: (id: string) => deny(id) } }));
const at = vi.hoisted(() => ({ pathname: "/dashboard" }));
vi.mock("@tanstack/react-router", () => ({ useLocation: ({ select }: { select: (l: typeof at) => unknown }) => select(at) }));
vi.mock("../link", () => ({ Link: ({ children, href }: { children: React.ReactNode; href: string }) => <a href={href}>{children}</a> }));
vi.mock("../app-shell", () => ({ AppShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));
vi.mock("./use-admin", () => ({ useIsAdmin: () => true }));
vi.mock("../agents/use-connection", () => ({ useShownOwner: () => null }));

const shop = { id: "prj_shop", name: "shop", resources: [{ kind: "redis", ref: "rdb_cache", home: "here" }, { kind: "service", ref: "svc_api" }] };
const cache = { kind: "redis", ref: "rdb_cache", name: "cache", bytes: 148 * 1024 ** 2 };
const ws = vi.hoisted(() => ({ state: {} as object }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), useWorkspace: () => ws.state, workspaceState: () => ws.state }));

const waiting = (id: string, action: string, over: object = {}): Approval =>
  ({ id, grant_id: "tok_1", grant_name: "cursor", product: "redis", action, resource: "rdb_cache", method: action === "delete" ? "DELETE" : "PATCH", route: "/v1/redis/databases/{id}", state: "pending", args: null, ...over }) as Approval;
const who = vi.hoisted(() => ({ session: { status: "signed_out" } as object }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-session")>()), useSession: () => who.session }));
const elevations = vi.hoisted(() => [] as object[]);
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async () => pending.list, callQuiet: async (path: string) => (path.endsWith("/members") ? [{ user: "usr_lee", handle: "lee" }] : elevations) }));
const there = vi.hoisted(() => ({ secrets: [] as object[], previews: [] as object[] }));
vi.mock("@/lib/home-waiting", async (orig) => ({ ...(await orig<typeof import("@/lib/home-waiting")>()), useSecretAsks: () => there.secrets, usePreviewAsks: () => there.previews }));

const start = () => {
  ws.state = { status: "ready", projects: [shop], inventory: new Map<string, object>([["redis:rdb_cache", cache], ["service:svc_api", { kind: "service", ref: "svc_api", name: "api", project: "prj_shop", uses: ["redis:rdb_cache"] }]]) };
  pending.list = [waiting("apr_1", "delete"), waiting("apr_2", "write", { asked_because: { kind: "over_quota" } })];
};
start();
afterEach(() => {
  start();
  at.pathname = "/dashboard";
  who.session = { status: "signed_out" };
  there.secrets = [];
  there.previews = [];
  elevations.length = 0;
  approve.mockClear();
  forgetKnown();
});
const iris = { status: "signed_in", user: { id: "usr_iris", admin: false } };
const lee = { handle: "lee", user: "usr_lee", project: "prj_shop", role: "admin", environment: "production", for: "1h", reason: "", approved_by: [], state: "pending" };
const secrets = [{ env: "production", id: "req_1", by: "usr_lee", does: "change", what: "STRIPE_KEY", where: "Production", at: 1 }, { env: "staging", id: "rvl_1", by: "tok_ci", does: "see", what: "3 secrets", where: "Staging", at: 1 }];
/** The button, once it says this many. */
const hand = (n: number) => screen.findByRole("button", { name: new RegExp(`^${n}\\s*to approve`) });

/** The top bar's waiting badge opens the requests, to approve or deny them right there. */
describe("waiting approvals", () => {
  it("tells Home the ones it counts, without the one that was just answered", async () => {
    const Home = () => <p>{useCounted().map((a) => a.id).join()} on Home</p>;
    render(<><WaitingApprovals /><Home /></>);
    expect(await screen.findByText("apr_1,apr_2 on Home")).toBeTruthy();
    await userEvent.click(await hand(2));
    await userEvent.click((await screen.findAllByRole("button", { name: "Approve" }))[0]);
    expect(approve).toHaveBeenCalledWith("apr_1");
    expect(await screen.findByText("apr_2 on Home")).toBeTruthy();
    await hand(1);
    await userEvent.click(screen.getByRole("button", { name: "Deny" }));
    expect(deny).toHaveBeenCalledWith("apr_2");
  });

  /** "Claude Code wants to delete cache" could be approved without knowing what cache is. */
  it("says what a request is about, who uses it and what goes with it, wherever one is shown", async () => {
    render(<WaitingApprovals />);
    await userEvent.click(await hand(2));
    const [first, second] = await screen.findAllByRole("listitem");
    expect(first.textContent).toContain("cursor wants to delete cacheA Redis database in shop. api uses it. Its 148 MB and its history go with it.");
    expect(within(first).getByRole("link", { name: "cache" })).toHaveAttribute("href", "/dashboard/projects/prj_shop?card=redis:rdb_cache");
    expect(within(first).getByRole("link", { name: "api" })).toHaveAttribute("href", "/dashboard/projects/prj_shop?card=service:svc_api");
    // Nothing is lost by a change.
    expect(second.textContent).not.toContain("go with it");
    expect(second.textContent).toContain("Asked because the token used its daily quota for this");
    const known = ws.state as WorkspaceState;
    expect(askLine(waiting("apr_1", "delete"), known)).toBe("cursor wants to delete cache · a Redis database in shop · api uses it");
    // One that's on no canvas has only its id to tell it by.
    expect(askLine(waiting("apr_1", "delete", { resource: "rdb_old" }), known)).toBe("cursor wants to delete a Redis database · a Redis database, rdb_old, in no project you see");
    // Its product hasn't answered: that isn't the same.
    expect(askLine(waiting("apr_1", "delete", { resource: "rdb_old" }), { ...known, coming: new Set(["redis"]) })).toBe("cursor wants to delete a Redis database · a Redis database, roll is still reading which one");
  });

  /** The top bar said 4 and the page it opens showed 2. */
  it("shows on the approvals page as many as the top bar counts, those a project decides with the way there", async () => {
    there.secrets = [{ project: shop, asks: secrets }];
    there.previews = [{ project: shop, asks: [{ id: "pv_1", title: "Gift cards", number: 7, wants: "run" }] }];
    const top = render(<WaitingApprovals />);
    await hand(5);
    top.unmount();
    at.pathname = "/dashboard/access/approvals";
    render(<Approvals />);
    const list = await screen.findByRole("region", { name: "Waiting for you" });
    expect(await within(list).findByText("lee")).toBeTruthy();
    expect(within(list).getAllByRole("article")).toHaveLength(5);
    expect(screen.getByRole("link", { name: /^Approvals\s*5$/ })).toBeTruthy();
    expect(within(list).getAllByRole("link", { name: "Open in shop" }).map((l) => l.getAttribute("href"))).toEqual([
      "/dashboard/projects/prj_shop?card=secrets&place=approvals&ask=production%3Areq_1",
      "/dashboard/projects/prj_shop?card=secrets&place=approvals&ask=staging%3Arvl_1",
      "/dashboard/projects/prj_shop/previews?preview=pv_1",
    ]);
  });

  /** Nothing told a project's admin on any other page that somebody waits for them. */
  it("counts a project's asks for a role for whoever runs it and isn't roll's admin, but not their own or one they said yes to", async () => {
    who.session = iris;
    pending.list = [];
    elevations.push({ ...lee, id: "apr_1" }, { ...lee, id: "apr_2", user: "usr_iris", handle: "iris" }, { ...lee, id: "apr_3", approved_by: ["usr_iris"] });
    render(<WaitingApprovals />);
    await userEvent.click(await hand(1));
    expect(await screen.findByText(/asks to be an admin in Production of shop/)).toBeTruthy();
  });

  /** A new project somebody was just invited to said "3 to approve", of requests in another one. */
  it("counts only the open project's, while Home still names them all", async () => {
    who.session = iris;
    pending.list = [];
    elevations.push({ ...lee, id: "apr_1" });
    there.secrets = [{ project: shop, asks: secrets }];
    const Home = () => <p>{useCounted().length} on Home</p>;
    at.pathname = "/dashboard/projects/prj_loyalty";
    const loyalty = render(<><WaitingApprovals /><Home /></>);
    expect(await screen.findByText("1 on Home")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /to approve/ })).toBeNull();
    loyalty.unmount();
    at.pathname = "/dashboard/projects/prj_shop";
    render(<WaitingApprovals />);
    await hand(3);
  });

  it("leads to a role's ask in its project, and to the approvals page for whoever can't open that", () => {
    const a = { id: "apr_9", method: "ELEVATE", resource: "prj_shop" };
    expect(answerHref(a, () => true)).toBe("/dashboard/projects/prj_shop?team=ask/apr_9");
    expect(answerHref(a, () => false)).toBe("/dashboard/access/approvals?id=apr_9");
    expect(answerHref({ ...a, method: "DELETE" }, () => true)).toBe("/dashboard/access/approvals?id=apr_9");
  });

  it("says a role's ask with its place, and nothing about a project it can't name", () => {
    const a = { method: "ELEVATE", action: "admin", environment: "production" } as never;
    expect(asksToBe(a, "shop")).toBe("asks to be an admin in Production of shop");
    expect(asksToBe({ method: "ELEVATE", action: "developer", environment: null } as never)).toBe("asks to be a developer in every environment");
  });
});
