import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Service } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { promotes } from "./environments";
import type { May } from "./may";
import type { Deploy } from "../resource/service/data";
import { bringsOf, Promote } from "./promote";

vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, promote: vi.fn() } };
});
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), callQuiet: vi.fn() }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), refreshInventory: vi.fn(async () => {}) }));

beforeEach(forgetKnown);

const live = (id: string | null, revision = id) => (id ? { id, revision, created_at: Date.now() - 7_200_000 } : null);
const app = (name: string, staging: string | null, production: string | null) =>
  ({ id: "svc_" + name, name, run: {}, source: { kind: "repo", repo: "acme/shop" }, environments: [{ name: "staging", active: live(staging && "dep_" + name, staging) }, { name: "production", active: live(production && "dep_old", production) }] }) as unknown as Service;
const services = [app("api", "d81f0a4", "a41c9e2"), app("web", "bbbbbbb", null), app("jobs", "ccccccc", "ccccccc"), app("cron", null, "ddddddd")];
const all = { on: () => true, deploys: () => true, again: () => {} } as unknown as May;

it("puts what's listed live and nothing newer, leaves out what runs there already, and says which one didn't go", async () => {
  // The one that fails comes first: the others still go after it.
  vi.mocked(appsApi.promote).mockImplementation(async (id) => {
    if (id === "svc_api") throw new ApiError("staging runs dep_new now, not dep_api: look at it again before promoting", 409, "stale");
    return { id: "dep_new_" + id, status: "queued" } as never;
  });
  // How they go: one fails, the other is live the next time it's asked.
  let api = "deploying";
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path.endsWith("/deploys/dep_new_svc_web")) return { id: "dep_new_svc_web", status: "failed", error: "it didn't answer on port 3000" } as never;
    if (path.endsWith("/deploys/dep_new_svc_api")) return { id: "dep_new_svc_api", status: api } as never;
    if (path.endsWith("/variables")) return { vars: [] } as never;
    return [] as never;
  });
  const follow = vi.fn();
  render(<Promote project={{ id: "prj", name: "shop" } as WorkspaceProject} services={services} may={all} open onClose={() => {}} onChanged={() => {}} look={follow} set={() => {}} />);
  const line = async (name: string) => within((await screen.findByText(name)).closest("li")!);
  expect((await line("cron")).getByText("Nothing runs in Staging")).toBeTruthy();
  expect((await line("cron")).getByRole<HTMLInputElement>("checkbox").disabled).toBe(true);
  expect((await line("jobs")).getByRole<HTMLInputElement>("checkbox").checked).toBe(false);
  fireEvent.click(screen.getByRole("button", { name: "Promote 2 apps" }));
  await waitFor(() => expect(appsApi.promote).toHaveBeenCalledTimes(2));
  expect(appsApi.promote).toHaveBeenCalledWith("svc_api", "production", "staging", "dep_api");
  expect(appsApi.promote).toHaveBeenCalledWith("svc_web", "production", "staging", "dep_web");
  expect(await (await line("api")).findByText(/Something newer went live in Staging/)).toBeTruthy();
  expect(await (await line("web")).findByText("It didn't answer on port 3000.")).toBeTruthy();
  fireEvent.click((await line("web")).getByRole("button", { name: "See why" }));
  expect(follow).toHaveBeenCalledWith("svc_web", "production", "dep_new_svc_web");
  // Only what wasn't sent is sent again.
  vi.mocked(appsApi.promote).mockResolvedValue({ id: "dep_new_svc_api", status: "queued" } as never);
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  await waitFor(() => expect(appsApi.promote).toHaveBeenCalledTimes(3));
  expect(vi.mocked(appsApi.promote).mock.lastCall![0]).toBe("svc_api");
  // It's followed until each one answered, and never called live before that.
  expect(await screen.findByRole("heading", { name: "On its way to Production" })).toBeTruthy();
  api = "active";
  expect(await screen.findByRole("heading", { name: "1 of 2 didn't go live in Production" }, { timeout: 4000 })).toBeTruthy();
  expect((await line("api")).getByText("Live")).toBeTruthy();
});

it("says which variables it would go live without before it goes, even when somebody presses first", async () => {
  vi.mocked(appsApi.promote).mockReset().mockResolvedValue({ id: "dep_new", status: "queued" } as never);
  let answer = () => {};
  const read = new Promise<void>((done) => (answer = done));
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path.endsWith("/deploys/dep_new")) return { id: "dep_new", status: "queued" } as never;
    if (!path.endsWith("/variables")) return [] as never;
    await read;
    if (path.includes("svc_web")) return { vars: [{ name: "SAME", source: "service" }] } as never;
    const there = [{ name: "SAME", source: "service" }, { name: "CACHE_URL", source: "link" }, { name: "STRIPE_KEY", source: "secret" }, { name: "MAIL_FROM", source: "service" }];
    return { vars: path.includes("/staging/") ? there : there.slice(0, 1) } as never;
  });
  const [set, close] = [vi.fn(), vi.fn()];
  render(<Promote project={{ id: "prj", name: "shop" } as WorkspaceProject} services={services} may={all} open onClose={close} onChanged={() => {}} look={() => {}} set={set} />);
  fireEvent.click(screen.getByRole("button", { name: "Promote 2 apps" }));
  answer();
  // A link gives each environment its own, so its name isn't missing.
  expect(await screen.findByText((_, e) => e?.tagName === "P" && !!e.textContent?.startsWith("Production lacks STRIPE_KEY and MAIL_FROM, which Staging has."))).toBeTruthy();
  expect(appsApi.promote).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Set them" }));
  expect(set).toHaveBeenCalledWith("svc_api", "production", "STRIPE_KEY");
  fireEvent.click(screen.getByRole("button", { name: "Promote 2 apps" }));
  await waitFor(() => expect(appsApi.promote).toHaveBeenCalledTimes(2));
});

/** Whoever opened it from the keyboard has Enter under their finger still. */
it("starts on Cancel when it goes to Production, and on Promote anywhere else", async () => {
  vi.mocked(appsApi.promote).mockReset();
  vi.mocked(callQuiet).mockImplementation(async (path) => (path.endsWith("/variables") ? { vars: [] } : []) as never);
  const at = (from: string, to: string) => <Promote project={{ id: "prj", name: "shop" } as WorkspaceProject} services={services} may={all} from={from} to={to} open onClose={() => {}} onChanged={() => {}} look={() => {}} set={() => {}} />;
  const { unmount } = render(at("staging", "production"));
  await waitFor(() => expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus());
  unmount();
  render(at("production", "staging"));
  await waitFor(() => expect(screen.getByRole("button", { name: /^Promote/ })).toHaveFocus());
  expect(appsApi.promote).not.toHaveBeenCalled();
});

it("says what changes there: every version since the one that runs there, once", () => {
  const d = (id: string, revision: string, trigger = "push") => ({ id, revision, trigger }) as unknown as Deploy;
  const all = [d("dep_6", "f"), d("dep_5", "e", "settings"), d("dep_4", "e"), d("dep_3", "c"), d("dep_2", "b"), d("dep_1", "a")];
  const ids = (next: string, now?: string) => bringsOf(all, next, now).map((x) => x.id);
  expect(ids("dep_5", "b")).toEqual(["dep_4", "dep_3"]);
  // Not known what runs there, or it's older than what was read: only what goes itself.
  expect(ids("dep_5")).toEqual(["dep_5"]);
  expect(ids("dep_5", "z")).toEqual(["dep_5"]);
  // Gone back: what came between isn't in it.
  expect(bringsOf([d("dep_7", "b", "rollback"), ...all], "dep_7", "a").map((x) => x.id)).toEqual(["dep_7"]);
});

it("goes to Production, or as near to it as somebody may deploy", () => {
  const more = [...services, { ...app("docs", null, null), environments: [{ name: "development", active: live("dep_docs") }, { name: "staging" }] } as unknown as Service];
  const ways = (deploys: (key: string, env: string) => boolean) => promotes(more, { ...all, deploys }).map((w) => `${w.from} to ${w.to}${w.up ? "" : ", back"}`);
  expect(ways(() => true)).toEqual(["staging to production", "development to staging", "production to staging, back"]);
  expect(ways((_, env) => env !== "production")).toEqual(["development to staging", "production to staging, back"]);
  expect(ways(() => false)).toEqual([]);
});
