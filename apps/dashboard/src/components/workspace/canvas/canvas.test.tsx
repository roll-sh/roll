import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { NoticeHost } from "@/components/notice-host";
import { appsApi } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import { redisApi } from "@/lib/redis-api";
import { workspaceApi, type RoleRules, type WorkspaceProject } from "@/lib/workspace-api";
import { workspace, type WorkspaceState } from "@/lib/workspace-store";
import { ProjectPage } from "../project-page";
import { Canvas } from ".";
import type { Card } from "./cards";
import { drawnAt } from "./place";

const view = (kind: string, ref: string, name: string) => ({ kind, ref, name, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [["memory", "512 MB"], ["CPU", "0.5 vCPU"], ["limit", "256 MB"]], facts: [] });
const at = { api: { x: 48, y: 48 }, cache: { x: 500, y: 48 } };
const project = (role: string, id: string) =>
  ({ id, name: "shop", description: "", icon: null, role, resources: [{ kind: "service", ref: "svc_api", ...at.api }, { kind: "redis", ref: "rdb_cache", ...at.cache }] }) as unknown as WorkspaceProject;
const began = () => ({
  status: "ready",
  projects: [project("admin", "prj_mine"), project("developer", "prj_ours"), project("viewer", "prj_seen")],
  inventory: new Map([["service:svc_api", view("service", "svc_api", "api")], ["redis:rdb_cache", view("redis", "rdb_cache", "cache")]]),
  kinds: new Set(["service", "redis"]),
  spend: new Map(),
  staged: {},
}) as unknown as WorkspaceState;
const ws = began();
const links = vi.hoisted(() => [] as { kind: string; ref: string }[]);
const environments = vi.hoisted(() => [] as { name: string }[]);
/** The kinds an app can be let only read, as the server says. */
const takes = vi.hoisted(() => [] as string[]);
/** Whether the project has its app. */
const has = vi.hoisted(() => ({ app: true }));

vi.mock("@/lib/workspace-store", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-store")>();
  return { ...real, useWorkspace: () => ws, workspace: { ...real.workspace, arrange: vi.fn(async () => []), place: vi.fn(async () => {}), unplace: vi.fn(async () => {}) } };
});
// What the server says each may do: a developer moves what's there and adds nothing.
vi.mock("@/lib/workspace-api", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-api")>();
  const can = async (id: string) => {
    const role = id === "prj_mine" ? "admin" : id === "prj_ours" ? "developer" : "viewer";
    const may = { can: role === "admin" ? ["read", "write", "reveal", "admin"] : ["read"], ask: [] };
    return { project: { ...may, arrange: role !== "viewer", create: role === "admin" ? ["redis", "service"] : [] }, resources: { "service:svc_api": may, "redis:rdb_cache": may, "tasks:tsk_jobs": may }, until: null, next: null };
  };
  return { ...real, workspaceApi: { ...real.workspaceApi, can: vi.fn(can) } };
});
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, link: vi.fn(async () => {}), unlink: vi.fn(async () => {}), links: async () => [{ kind: "redis", ref: "rdb_cache", vars: ["REDIS_URL"] }], variables: vi.fn(async () => ({ vars: [{ name: "PORT" }] })) } };
});
// The page's frame and what's beside the canvas: not what's under test.
vi.mock("../../app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => <div>{children}</div> }));
vi.mock("../../apps/live", async (orig) => ({
  ...(await orig<typeof import("../../apps/live")>()),
  useProjectServices: () => ({ services: has.app ? [{ id: "svc_api", name: "api", source: { kind: "image" }, environments, links, link_access: takes }] : [], refresh: () => {} }),
  useProjectTraffic: () => null,
}));
vi.mock("../../resource/pages", () => ({ ResourcePages: ({ address }: { address: { close: () => void } }) => <button onClick={address.close}>Close the page</button> }));
vi.mock("../../apps/project-drift", () => ({ ProjectDrift: () => null, useProjectDrift: () => [] }));
vi.mock("../team", () => ({ ChangedSince: () => null, HaltedLine: () => null, PeopleButton: () => null, Team: () => null, TeamColumn: () => null, openTeam: () => {}, inColumn: () => false, useTeamOpen: () => null, useProjectPeople: () => ({ unseen: [] }), useTeamOnCards: () => ({ marks: new Map([["redis:rdb_cache", { corner: <i title="Changed since your last visit" /> }]]) }) }));
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/secrets-api")>()),
  secretsApi: () => ({ overview: async () => Promise.reject(new Error("off")), health: async () => [] }),
}));

const card = (key: string) => document.querySelector<HTMLElement>(`[data-card-key="${key}"]`)!;
const face = (key: string) => within(card(key)).getAllByRole("button")[0];
/** A press on a card, moved by this much of the screen and let go of over `over`. */
function drag(from: Element, by: { x: number; y: number }, over: Element | null = null) {
  document.elementFromPoint = () => over;
  fireEvent.pointerDown(from, { button: 0, clientX: 100, clientY: 100, pointerId: 1 });
  fireEvent.pointerMove(from, { clientX: 100 + by.x, clientY: 100 + by.y, pointerId: 1 });
  fireEvent.pointerUp(from, { button: 0, clientX: 100 + by.x, clientY: 100 + by.y, pointerId: 1 });
}

beforeEach(() => {
  // One that ran out of time never put these back.
  vi.useRealTimers();
  delete ws.coming;
  Object.assign(ws, began());
  has.app = true;
  links.length = 0;
  environments.length = 0;
  takes.length = 0;
  vi.clearAllMocks();
  Element.prototype.setPointerCapture = () => {};
  // Life-size, so a pixel of the screen is one of the canvas.
  for (const id of ["prj_mine", "prj_ours"]) localStorage.setItem(`roll.canvas.${id}.view`, JSON.stringify({ x: 0, y: 0, k: 1 }));
});

describe("the project's canvas", () => {
  it("draws a card where it's kept, keeps where it's dragged to, and ⌘Z puts it back", () => {
    render(<ProjectPage id="prj_mine" />);
    const { x, y } = drawnAt(at.cache, { w: 308, h: 140 });
    expect(card("redis:rdb_cache").style).toMatchObject({ left: `${x - 154}px`, top: `${y - 70}px` });
    drag(face("redis:rdb_cache"), { x: 0, y: 400 });
    expect(vi.mocked(workspace.arrange).mock.calls).toHaveLength(1);
    const [id, to] = vi.mocked(workspace.arrange).mock.calls[0];
    expect([id, Object.keys(to)]).toEqual(["prj_mine", ["redis:rdb_cache"]]);
    // Within a step of the grid: it lines up with the others.
    expect(Math.abs(to["redis:rdb_cache"].x - at.cache.x)).toBeLessThan(23);
    expect(Math.abs(to["redis:rdb_cache"].y - (at.cache.y + 400 / 1.25))).toBeLessThan(23);
    fireEvent.keyDown(window, { key: "z", metaKey: true });
    expect(vi.mocked(workspace.arrange)).toHaveBeenLastCalledWith("prj_mine", { "redis:rdb_cache": at.cache });
  });

  it("keeps cards that were put on each other where they're seen, so none moves by itself when one goes", async () => {
    vi.useFakeTimers();
    const was = ws.projects[0].resources;
    ws.projects[0].resources = was.map((r) => ({ ...r, x: 0, y: 0 }));
    render(<ProjectPage id="prj_mine" />);
    await act(() => vi.advanceTimersByTimeAsync(4000));
    // Whoever makes one now is about to say where it goes.
    expect(vi.mocked(workspace.arrange)).not.toHaveBeenCalled();
    await act(() => vi.advanceTimersByTimeAsync(2000));
    vi.useRealTimers();
    ws.projects[0].resources = was;
    expect(vi.mocked(workspace.arrange).mock.calls).toEqual([["prj_mine", { "service:svc_api": { x: 48, y: 48 }, "redis:rdb_cache": { x: 352, y: 48 } }]]);
  });

  it("says so when a move isn't kept, and leaves nothing to undo", async () => {
    vi.mocked(workspace.arrange).mockRejectedValueOnce(new Error("You may only look at this project"));
    render(<><ProjectPage id="prj_mine" /><NoticeHost /></>);
    drag(face("redis:rdb_cache"), { x: 0, y: 400 });
    expect(await screen.findByText(/cache is back where it was/)).toBeTruthy();
    fireEvent.keyDown(window, { key: "z", metaKey: true });
    expect(vi.mocked(workspace.arrange)).toHaveBeenCalledTimes(1);
  });

  it("says what didn't happen before why, when a card isn't taken off, connected or let go", async () => {
    const no = new Error("internal error (ref k3v9)"), why = "something went wrong on roll's side (ref k3v9)";
    render(<><ProjectPage id="prj_mine" /><ConfirmHost /><NoticeHost /></>);
    vi.mocked(workspace.unplace).mockRejectedValueOnce(no);
    fireEvent.contextMenu(face("redis:rdb_cache"));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Take off the canvas" }));
    expect(await screen.findByText(`cache is still on the canvas: ${why}`)).toBeTruthy();
    vi.mocked(appsApi.link).mockRejectedValueOnce(no);
    const connect = () => drag(screen.getByRole("button", { name: "Connect cache" }), { x: 300, y: 0 }, face("service:svc_api"));
    connect();
    expect(await screen.findByText(`api isn't connected to cache: ${why}`)).toBeTruthy();
    vi.mocked(appsApi.unlink).mockRejectedValueOnce(no);
    connect();
    fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
    expect(await screen.findByText(`api is still connected to cache: ${why}`)).toBeTruthy();
  });

  it("lets a developer move cards, and offers nothing that adds one or takes one off", async () => {
    render(<ProjectPage id="prj_ours" />);
    expect(await screen.findByRole("button", { name: /^Tidy/ })).toBeTruthy();
    drag(face("redis:rdb_cache"), { x: 0, y: 400 });
    expect(vi.mocked(workspace.arrange)).toHaveBeenCalledWith("prj_ours", { "redis:rdb_cache": expect.anything() });
    expect(screen.queryByRole("button", { name: /^Add/ })).toBeNull();
    await act(async () => fireEvent.contextMenu(face("redis:rdb_cache")));
    expect(await screen.findByRole("menuitem", { name: "Open" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: /Take off/ })).toBeNull();
  });

  it("copies how to sign in for whoever may see the password, and only the address for everybody else", async () => {
    const written = vi.fn(async (_: string) => {});
    // Put on the real navigator: what loads meanwhile may ask it for the browser.
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: written } });
    const cache = ws.inventory.get("redis:rdb_cache")!;
    const url = (password: string) => `rediss://default:${password}@cache.redis.roll.sh:6379`;
    vi.spyOn(redisApi, "get").mockResolvedValue({ id: "rdb_cache", replicas: [], redis_url: url("s3cret"), rest_url: "https://cache", rest_token: "t" } as unknown as Awaited<ReturnType<typeof redisApi.get>>);
    // What the server gives somebody who may not see it.
    ws.inventory.set("redis:rdb_cache", { ...cache, connect: url("redacted"), copy: url("redacted") });
    try {
      for (const [id, name, copied] of [["prj_seen", "Copy address", "cache.redis.roll.sh:6379"], ["prj_mine", "Copy connection", url("s3cret")]]) {
        const { unmount } = render(<ProjectPage id={id} />);
        await act(async () => fireEvent.contextMenu(face("redis:rdb_cache")));
        await act(async () => fireEvent.click(await screen.findByRole("menuitem", { name })));
        await waitFor(() => expect(written).toHaveBeenLastCalledWith(copied));
        unmount();
      }
    } finally {
      ws.inventory.set("redis:rdb_cache", cache);
      Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("connects a card dropped on another, says so and under which name, and Undo ends it", async () => {
    render(<ProjectPage id="prj_mine" />);
    drag(screen.getByRole("button", { name: "Connect cache" }), { x: 300, y: 0 }, face("service:svc_api"));
    // Whichever of the two was dragged, the app is the one that uses the other.
    expect(vi.mocked(appsApi.link)).toHaveBeenCalledWith("svc_api", "redis", "rdb_cache");
    expect((await screen.findByText(/^api is connected to cache/)).textContent).toContain("REDIS_URL");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(vi.mocked(appsApi.unlink)).toHaveBeenCalledWith("svc_api", "redis", "rdb_cache");
  });

  it("says what an app can do with the Tasks server it was joined to, once its key is a small one", async () => {
    const [mine] = ws.projects;
    Object.assign(ws, { projects: [{ ...mine, resources: [...mine.resources, { kind: "tasks", ref: "tsk_jobs", x: 500, y: 300 }] }, ...ws.projects.slice(1)] });
    ws.inventory.set("tasks:tsk_jobs", view("tasks", "tsk_jobs", "jobs") as never);
    const roles = vi.spyOn(workspaceApi, "roles").mockResolvedValueOnce({ products: ["tasks"] } as unknown as RoleRules).mockResolvedValueOnce({ products: [] } as unknown as RoleRules);
    render(<ProjectPage id="prj_mine" />);
    const join = () => drag(screen.getByRole("button", { name: "Connect jobs" }), { x: 300, y: 0 }, face("service:svc_api"));
    join();
    expect((await screen.findByText(/^api can start and stop its own work/)).textContent).toContain("take from every queue there");
    // Before roll opens Tasks to a project's people the key opens everything.
    join();
    await waitFor(() => expect(roles).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByText(/can start and stop/)).toBeNull());
    Object.assign(ws, { projects: [mine, ...ws.projects.slice(1)] });
    ws.inventory.delete("tasks:tsk_jobs");
  });

  it("connects an app to a bucket for the bucket's admins only where it writes and deletes there, and to only read for whoever sees its files", async () => {
    const was = ws.projects;
    const cards = [...was[0].resources, { kind: "bucket", ref: "assets", x: 500, y: 300 }] as typeof was[0]["resources"];
    Object.assign(ws, { projects: [{ ...was[0], id: "prj_files", resources: cards }, { ...was[1], id: "prj_theirs", resources: cards }] });
    ws.inventory.set("bucket:assets", view("bucket", "assets", "assets") as never);
    const says = (can: string[]) => ({ can, ask: [] });
    const all = ["read", "write", "reveal", "admin"];
    // A developer sees what's in both and may change the app, but the app's key would delete files.
    const usual = vi.mocked(workspaceApi.can).getMockImplementation()!;
    vi.mocked(workspaceApi.can).mockImplementation(async (id) => {
      const may = says(id === "prj_files" ? all : ["read", "write", "reveal"]);
      return { project: { ...may, arrange: true, create: [] }, resources: { "service:svc_api": may, "redis:rdb_cache": may, "bucket:assets": may }, until: null, next: null } as never;
    });
    const theirs = render(<ProjectPage id="prj_theirs" />);
    expect(await screen.findByRole("button", { name: "Connect cache" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Connect assets" })).toBeNull();
    theirs.unmount();
    render(<ProjectPage id="prj_files" />);
    drag(await screen.findByRole("button", { name: "Connect assets" }), { x: 300, y: 0 }, face("service:svc_api"));
    expect(vi.mocked(appsApi.link)).toHaveBeenCalledWith("svc_api", "bucket", "assets");
    expect(await screen.findByText("api can read, write and delete files in assets.")).toBeTruthy();
    cleanup();

    // Where an app can be let only read, that's what a line does, and it takes no admin. More is theirs to give.
    takes.push("bucket");
    const link = { kind: "bucket", ref: "assets", prefix: "FILES", vars: ["FILES_BUCKET"], access: "read" };
    const read = vi.spyOn(appsApi, "links").mockImplementation(async () => [link] as never);
    const join = async (id: string) => {
      const { unmount } = render(<ProjectPage id={id} />);
      drag(await screen.findByRole("button", { name: "Connect assets" }), { x: 300, y: 0 }, face("service:svc_api"));
      expect(vi.mocked(appsApi.link)).toHaveBeenLastCalledWith("svc_api", "bucket", "assets", undefined, undefined, "read");
      expect(await screen.findByText("api can read files in assets.")).toBeTruthy();
      return unmount;
    };
    const done = await join("prj_theirs");
    expect(screen.queryByRole("button", { name: "Let it add and delete too" })).toBeNull();
    done();
    // Before there's an app the server says it itself, so whoever may make one can start it from the bucket.
    has.app = false;
    ws.projects[1].resources = cards.filter((c) => c.kind !== "service");
    vi.spyOn(appsApi, "regions").mockResolvedValueOnce([{ id: "eu", link_access: ["bucket"] }] as never);
    vi.mocked(workspaceApi.can).mockResolvedValueOnce({ project: { can: ["read", "write"], ask: [], arrange: true, create: ["service"] }, resources: { "bucket:assets": says(["read", "write", "reveal"]) }, until: null, next: null } as never);
    forgetKnown();
    const first = render(<ProjectPage id="prj_theirs" />);
    expect(await screen.findByRole("button", { name: "Connect assets" })).toBeTruthy();
    first.unmount();
    has.app = true;
    forgetKnown();
    await join("prj_files");
    link.access = "write";
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Let it add and delete too" })));
    // What its variables are called stays.
    expect(vi.mocked(appsApi.link)).toHaveBeenLastCalledWith("svc_api", "bucket", "assets", "FILES", undefined, "write");
    expect(await screen.findByText("api can read, add and delete files in assets.")).toBeTruthy();
    // Undo takes back that press alone: it stays connected, and it's said when what runs lost its key by it.
    vi.spyOn(appsApi, "service").mockResolvedValueOnce({ environments: [] } as never);
    vi.mocked(appsApi.link).mockResolvedValueOnce({ ...link, access: "read", cut_off: ["production"] } as never);
    vi.mocked(appsApi.unlink).mockClear();
    render(<NoticeHost />);
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(await screen.findByText("api only reads files in assets. It's without the bucket until its next deploy")).toBeTruthy();
    expect(vi.mocked(appsApi.link)).toHaveBeenLastCalledWith("svc_api", "bucket", "assets", "FILES", undefined, "read");
    expect(vi.mocked(appsApi.unlink)).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
    read.mockRestore();
    Object.assign(ws, { projects: was });
    ws.inventory.delete("bucket:assets");
    vi.mocked(workspaceApi.can).mockImplementation(usual);
  });

  it("says that nothing connects an app and the database beside it, until that's closed for good", async () => {
    environments.push({ name: "production" });
    const said = "api isn't connected to cache yet";
    const { unmount } = render(<ProjectPage id="prj_mine" />);
    fireEvent.click(within((await screen.findByText(said)).parentElement!).getByRole("button", { name: "Connect" }));
    expect(vi.mocked(appsApi.link)).toHaveBeenCalledWith("svc_api", "redis", "rdb_cache");
    unmount();
    // Whoever may only look can't do anything about it.
    const seen = render(<ProjectPage id="prj_seen" />);
    expect(screen.queryByText(said)).toBeNull();
    seen.unmount();
    const again = render(<ProjectPage id="prj_mine" />);
    fireEvent.click(within(screen.getByText(said).parentElement!).getByRole("button", { name: "Close" }));
    expect(screen.queryByText(said)).toBeNull();
    again.unmount();
    render(<ProjectPage id="prj_mine" />);
    expect(screen.queryByText(said)).toBeNull();
  });

  it("asks before it takes off what something uses, deletes nothing, and Undo puts it back where it was", async () => {
    links.push({ kind: "redis", ref: "rdb_cache" });
    render(<><ProjectPage id="prj_mine" /><ConfirmHost /></>);
    fireEvent.contextMenu(face("redis:rdb_cache"));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Take off the canvas" }));
    const ask = await screen.findByRole("dialog");
    expect(ask.textContent).toContain("api uses it");
    expect(vi.mocked(workspace.unplace)).not.toHaveBeenCalled();
    fireEvent.click(within(ask).getByRole("button", { name: "Take off" }));
    await waitFor(() => expect(vi.mocked(workspace.unplace)).toHaveBeenCalledWith("prj_mine", "redis", "rdb_cache"));
    fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
    expect(vi.mocked(workspace.place)).toHaveBeenCalledWith("prj_mine", "redis", "rdb_cache", at.cache.x, at.cache.y);
    // Or ⌘Z, once for each time.
    const back = () => fireEvent.keyDown(window, { key: "z", metaKey: true });
    back();
    expect(vi.mocked(workspace.place)).toHaveBeenCalledTimes(1);
    fireEvent.contextMenu(face("redis:rdb_cache"));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Take off the canvas" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Take off" }));
    // The first notice may still be on its way out, so its Undo says nothing about the second.
    await waitFor(() => (back(), expect(vi.mocked(workspace.place)).toHaveBeenCalledTimes(2)));
  });

  it("lists on a phone what's wrong before everything else", () => {
    const cache = ws.inventory.get("redis:rdb_cache")!;
    const order = () => [...document.querySelectorAll<HTMLElement>("[data-card-key]")].map((c) => c.dataset.cardKey);
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("max-width"), media: query, addEventListener: () => {}, removeEventListener: () => {} }));
    try {
      const { unmount } = render(<ProjectPage id="prj_mine" />);
      expect(order()).toEqual(["service:svc_api", "redis:rdb_cache"]);
      unmount();
      ws.inventory.set("redis:rdb_cache", { ...cache, state: "failed", stateLabel: "Down" });
      render(<ProjectPage id="prj_mine" />);
      expect(order()).toEqual(["redis:rdb_cache", "service:svc_api"]);
    } finally {
      ws.inventory.set("redis:rdb_cache", cache);
      vi.unstubAllGlobals();
    }
  });

  it("leaves what fails while it's made in front of whoever made it, on a phone", () => {
    const view = ws.inventory.get("redis:rdb_cache")!;
    const staged = (phase: "creating" | "failed"): Card => ({ type: "staged", key: "new", x: 0, y: 400, staged: { id: "new", kind: "redis", name: "queue", x: 0, y: 400, phase, ...(phase === "failed" && { error: "not_found" }) } });
    const props = { project: "prj_mine", name: "mine", edges: [], traffic: [], secrets: null, spend: new Map(), busy: false, cover: 0, selected: null, moves: true, removes: true, connects: () => false, open: () => {}, clear: () => {}, move: async () => true, joins: () => false, link: () => {}, unlink: () => {}, connect: () => {}, make: () => {}, drop: () => {}, forget: () => {}, hands: { current: null }, menu: {} as never };
    const of = (phase: "creating" | "failed"): Card[] => [{ type: "placed", key: "redis:rdb_cache", x: 0, y: 0, view }, staged(phase)];
    const order = () => [...document.querySelectorAll<HTMLElement>("[data-card-key]")].map((c) => c.dataset.cardKey);
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("max-width"), media: query, addEventListener: () => {}, removeEventListener: () => {} }));
    try {
      const { rerender, unmount } = render(<Canvas {...props} cards={of("creating")} />);
      rerender(<Canvas {...props} cards={of("creating")} asked={{ key: "new", n: 1 }} />);
      rerender(<Canvas {...props} cards={of("failed")} asked={{ key: "new", n: 1 }} />);
      expect(order()).toEqual(["redis:rdb_cache", "new"]);
      unmount();
      // Whoever comes back later finds it first.
      render(<Canvas {...props} cards={of("failed")} />);
      expect(order()).toEqual(["new", "redis:rdb_cache"]);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("takes the keyboard along when what was being made is made, and nothing stays dim for a card that's gone", () => {
    const { rerender } = render(<ProjectPage id="prj_mine" />);
    fireEvent.keyDown(window, { key: "ArrowRight" });
    act(() => face("redis:rdb_cache").focus());
    const [mine] = ws.projects;
    const was = mine.resources;
    Object.assign(ws, { projects: [{ ...mine, resources: was.map((r) => (r.kind === "redis" ? { ...r, ref: "rdb_made" } : r)) }, ...ws.projects.slice(1)] });
    ws.inventory.set("redis:rdb_made", { ...ws.inventory.get("redis:rdb_cache")!, ref: "rdb_made" });
    rerender(<ProjectPage id="prj_mine" />);
    expect(document.activeElement).toBe(face("redis:rdb_made"));
    Object.assign(ws, { projects: [{ ...mine, resources: was.filter((r) => r.kind !== "redis") }, ...ws.projects.slice(1)] });
    rerender(<ProjectPage id="prj_mine" />);
    expect(document.querySelector(".quiet")).toBeNull();
    Object.assign(ws, { projects: [mine, ...ws.projects.slice(1)] });
  });

  it("opens a card from anywhere on it that's no button of its own, a name under Uses too", async () => {
    links.push({ kind: "redis", ref: "rdb_cache" });
    render(<ProjectPage id="prj_mine" />);
    /** The canvas is out of reach under a card's page. */
    const open = () => document.querySelector("[data-canvas]")!.hasAttribute("inert");
    fireEvent.click(screen.getByRole("button", { name: "More for cache" }));
    await act(async () => {});
    expect(open()).toBe(false);
    for (const [key, spot] of [["redis:rdb_cache", ".pc-title strong"], ["redis:rdb_cache", ".pc-marks i"], ["service:svc_api", '[data-to="redis:rdb_cache"]']]) {
      fireEvent.click(card(key).querySelector(spot)!);
      await waitFor(() => expect(open()).toBe(true));
      // The browser's own address is a moment behind.
      await waitFor(() => expect(window.location.search).toBe(`?card=${key}`));
      fireEvent.click(screen.getByRole("button", { name: "Close the page" }));
      await waitFor(() => expect(open()).toBe(false));
      await waitFor(() => expect(window.location.search).toBe(""));
    }
  });

  it("opens the page of a card whose product hasn't answered yet, and offers nothing that needs the answer", async () => {
    const cache = ws.inventory.get("redis:rdb_cache")!;
    ws.inventory.delete("redis:rdb_cache");
    ws.coming = new Set(["redis"]);
    try {
      render(<ProjectPage id="prj_mine" />);
      expect(screen.queryByRole("button", { name: "Tidy" })).toBeNull();
      expect(screen.queryByRole("button", { name: "Connect Redis" })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "More for Redis" }));
      const open = await screen.findByRole("menuitem", { name: "Open" });
      expect(screen.queryByRole("menuitem", { name: "Take off the canvas" })).toBeNull();
      fireEvent.click(open);
      await waitFor(() => expect(document.querySelector("[data-canvas]")!.hasAttribute("inert")).toBe(true));
      await waitFor(() => expect(window.location.search).toBe("?card=redis:rdb_cache"));
      fireEvent.click(screen.getByRole("button", { name: "Close the page" }));
      await waitFor(() => expect(document.querySelector("[data-canvas]")!.hasAttribute("inert")).toBe(false));
      await waitFor(() => expect(window.location.search).toBe(""));
    } finally {
      ws.inventory.set("redis:rdb_cache", cache);
      delete ws.coming;
    }
  });

  it("opens a card's menu on every other press of its button, also where the open menu takes the press that closes it", async () => {
    render(<ProjectPage id="prj_mine" />);
    const more = screen.getByRole("button", { name: "More for cache" });
    const press = async (on: Element) => {
      fireEvent.pointerDown(on, { button: 0, clientX: 0, clientY: 0, pointerType: "mouse" });
      fireEvent.mouseDown(on, { button: 0 });
      fireEvent.click(on, { detail: 1 });
      await act(async () => {});
    };
    const opened = () => !!screen.queryByRole("menuitem", { name: "Open" });
    await press(more);
    await waitFor(() => expect(opened()).toBe(true));
    for (let i = 0; i < 2; i++) {
      await press(document.body);
      await waitFor(() => expect(opened()).toBe(false));
      await press(more);
      await waitFor(() => expect(opened()).toBe(true));
    }
  });

  it("is one press of Tab a card, and M opens the menu of the one it's at", async () => {
    render(<ProjectPage id="prj_mine" />);
    const stops = [...card("redis:rdb_cache").querySelectorAll("button")].filter((b) => b.tabIndex >= 0);
    expect(stops).toEqual([face("redis:rdb_cache")]);
    act(() => face("redis:rdb_cache").focus());
    fireEvent.keyDown(document.activeElement!, { key: "m" });
    // What its "+" does is in there.
    // What the menu opens has the keyboard, also once the menu is gone.
    const media = window.matchMedia;
    vi.spyOn(window, "matchMedia").mockImplementation((q) => ({ ...media(q), matches: q === "(pointer: fine)" }));
    const faded = new Promise((r) => setTimeout(r, 100));
    Element.prototype.getAnimations = () => [{ finished: faded, effect: null }] as unknown as Animation[];
    fireEvent.click(await screen.findByRole("menuitem", { name: "Connect to…" }));
    const field = await screen.findByPlaceholderText(/^Connect /);
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    await act(() => new Promise((r) => setTimeout(r, 50)));
    expect(field).toHaveFocus();
    vi.mocked(window.matchMedia).mockRestore();
    delete (Element.prototype as Partial<Element>).getAnimations;
  });

  it("is out of the keyboard's reach while a card's page is open, and back when it closes", async () => {
    window.history.replaceState(null, "", "?card=redis:rdb_cache");
    render(<ProjectPage id="prj_mine" />);
    window.history.replaceState(null, "", "/");
    const canvas = document.querySelector("[data-canvas]")!;
    expect(canvas.hasAttribute("inert")).toBe(true);
    fireEvent.click(await screen.findByRole("button", { name: "Close the page" }));
    expect(canvas.hasAttribute("inert")).toBe(false);
  });

  it("offers at once to take a card off only where what it stood for is surely gone, and only to who may", async () => {
    const cache = ws.inventory.get("redis:rdb_cache")!;
    const [mine, ours] = ws.projects;
    const was = mine.resources;
    const home = (at?: "here") => (mine.resources = ours.resources = was.map((r) => (r.kind === "redis" ? { ...r, home: at } : r)));
    ws.inventory.delete("redis:rdb_cache");
    const off = () => within(card("redis:rdb_cache")).queryByRole("button", { name: "Take it off" });
    const page = (id: string) => render(<><ProjectPage id={id} /><ConfirmHost /></>);
    try {
      // Another project's, or nobody's: it may well be there, for others.
      home();
      const first = page("prj_mine");
      expect(card("redis:rdb_cache").textContent).toContain("It was deleted, or you can't see it");
      expect(off()).toBeNull();
      await act(async () => fireEvent.contextMenu(face("redis:rdb_cache")));
      fireEvent.click(await screen.findByRole("menuitem", { name: "Take off the canvas" }));
      const ask = await screen.findByRole("dialog");
      expect(ask.textContent).toContain("It may be there without you being let in");
      fireEvent.click(within(ask).getByRole("button", { name: "Cancel" }));
      first.unmount();
      home("here");
      const developer = page("prj_ours");
      expect(card("redis:rdb_cache").textContent).toContain("It was deleted");
      expect(off()).toBeNull();
      developer.unmount();
      page("prj_mine");
      fireEvent.click(off()!);
      expect(vi.mocked(workspace.unplace)).not.toHaveBeenCalled();
      fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Take it off" }));
      await waitFor(() => expect(vi.mocked(workspace.unplace)).toHaveBeenCalledWith("prj_mine", "redis", "rdb_cache"));
    } finally {
      ws.inventory.set("redis:rdb_cache", cache);
      mine.resources = ours.resources = was;
    }
  });

  it("changes nothing for somebody who may only look", async () => {
    render(<ProjectPage id="prj_seen" />);
    drag(face("redis:rdb_cache"), { x: 0, y: 400 });
    expect(vi.mocked(workspace.arrange)).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: /^Connect|^Tidy|^Add/ })).toBeNull();
    await act(async () => fireEvent.contextMenu(face("redis:rdb_cache")));
    expect(await screen.findByRole("menuitem", { name: "Open" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: /Take off|Connect/ })).toBeNull();
  });
});
