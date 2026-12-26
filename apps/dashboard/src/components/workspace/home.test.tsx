import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { Home } from "./home";

const now = vi.hoisted(() => ({ ws: {} as object, projects: [] as object[] }));
const heard = { at: 1, again: async () => {} };
vi.mock("../app-shell", () => ({ AppShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));
vi.mock("../on-demand", () => ({ onDemand: () => () => null }));
vi.mock("./home-bar", () => ({ HomeCrumb: () => null, HomeActions: () => null }));
vi.mock("./agents", () => ({ useAgentsSaid: () => ({ data: null, said: "here" }), useAgents: () => null, threadsOf: () => [], liveThreads: () => [] }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<object>()), useWorkspace: () => now.ws, workspaceState: () => now.ws }));
vi.mock("@/lib/project-list", () => ({ useProjectList: () => ({ projects: now.projects.map((project) => ({ project })) }) }));
vi.mock("@/lib/accounts-session", async (orig) => {
  const session = { status: "signed_in", user: { id: "usr_maya", handle: "maya", admin: false } };
  return { ...(await orig<object>()), useSession: () => session };
});
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "signed_in", user: { id: "usr_maya" }, handle: "maya", admin: false, info: null }), isViewerAdmin: () => false }));
vi.mock("@/lib/bots-roster", () => ({ useRoster: () => ({ bots: [], placed: true, read: true }) }));
vi.mock("@/lib/billing-summary", () => ({ useContextBilling: () => ({ status: "none", why: "off" }) }));
vi.mock("@/lib/home-numbers", async (orig) => ({ ...(await orig<object>()), useNumbers: () => ({ ...heard, value: null }), useBotDays: () => [] }));
vi.mock("@/lib/home-money", async (orig) => ({ ...(await orig<object>()), useMoney: () => ({ ...heard, value: null, byDay: null, lost: false, expects: { products: [], split: [], outside: [], unread: [], whose: null } }) }));

/** Somebody comes to Home with one project. `late` gives the answer that's still out, and `said` is every sentence that stood at the top. `changed`: more projects, each with a change to deploy. */
function visit(project: string, out: string, changed: string[] = []) {
  forgetKnown();
  let late = (_: Response) => {};
  const slow = new Promise<Response>((done) => (late = done));
  vi.stubGlobal("fetch", async (url: string | URL | Request) => {
    const path = String(url instanceof Request ? url.url : url);
    if (path.includes(out)) return (await slow).clone();
    return /\/alerts|\/previews|\/findings|approvals|elevations|invites|review-requests|\/environments/.test(path) ? Response.json([]) : Response.json({ error: "no" }, { status: 404 });
  });
  const shop = { id: project, name: "shop", description: "", icon: null, created_at: 1, role: "owner", owner: "usr_maya", resources: [{ kind: "service", ref: "svc_api", x: 0, y: 0, added_at: 1 }] };
  const more = changed.map((name) => ({ ...shop, id: `${project}_${name}`, name, resources: [{ ...shop.resources[0], ref: `svc_${name}` }] }));
  const api = { kind: "service", ref: "svc_api", name: "api", state: "online", stateLabel: "Running", project, facts: [], stats: [] };
  now.projects = [shop, ...more];
  now.ws = { status: "ready", projects: now.projects, inventory: new Map([["service:svc_api", api], ...changed.map((name) => [`service:svc_${name}`, { ...api, ref: `svc_${name}`, project: `${project}_${name}`, toDeploy: ["production"] }] as const)]), kinds: new Set(["service"]), days: null };
  const said = new Set<string>();
  const { unmount } = render(<Home />);
  const title = () => screen.getByRole("heading", { level: 1 }).textContent!;
  const see = () => void said.add(title());
  see();
  const watch = new MutationObserver(see);
  watch.observe(document.body, { subtree: true, childList: true, characterData: true });
  return { late, title, said, leave: () => (watch.disconnect(), unmount()) };
}
const leaked = [{ project: "prj_1", project_name: "shop", findings: [{ environment: "production", path: "/", key: "STRIPE_KEY", issue: "leaked", level: "critical", detail: "" }] }];
/** Time enough for all that isn't late. */
const rest = () => new Promise((done) => setTimeout(done, 100));

test("nothing is called working before everything that's counted was heard, and what couldn't be read is named", async () => {
  // Findings that come late, and have something in them.
  let home = visit("prj_1", "/v1/secrets/findings");
  await rest();
  expect(home.title()).toBe("Checking…");
  home.late(Response.json(leaked));
  await waitFor(() => expect(home.title()).toMatch(/needs you/));
  expect([...home.said].join()).not.toMatch(/working/);
  home.leave();
  // Alerts that come late, and have none.
  home = visit("prj_2", "/alerts");
  await rest();
  expect([...home.said].join()).not.toMatch(/working/);
  home.late(Response.json([]));
  await waitFor(() => expect(home.title()).toBe("Everything is working"));
  home.leave();
  // Alerts that couldn't be read.
  home = visit("prj_3", "/alerts");
  home.late(Response.json({ error: "try again" }, { status: 503 }));
  await waitFor(() => expect(home.title()).toBe("Alerts couldn't be read"));
  expect([...home.said].join()).not.toMatch(/working/);
  home.leave();
  vi.unstubAllGlobals();
});

test("three of what needs somebody stand at the top, and one press shows the rest there", async () => {
  const home = visit("prj_5", "/alerts", ["blog", "docs", "shipping", "stock", "mail"]);
  home.late(Response.json([]));
  const there = () => screen.queryAllByRole("link", { name: /^1 change to deploy in/ }).map((a) => a.textContent!.split(" ").pop());
  await waitFor(() => expect(home.title()).toBe("5 things need you"));
  expect(there()).toEqual(["blog", "docs", "shipping"]);
  fireEvent.click(screen.getByRole("button", { name: "2 more" }));
  expect(there()).toEqual(["blog", "docs", "shipping", "stock", "mail"]);
  fireEvent.click(screen.getByRole("button", { name: "Show fewer" }));
  expect(there()).toHaveLength(3);
  home.leave();
  vi.unstubAllGlobals();
});
