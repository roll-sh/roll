import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { onDeskKey } from "@/lib/desk-keys";
import { deskHere, dropOn, removeDesk } from "@/lib/desk-switch";
import { changeDesk, changeSwitcher, DAY_MS, desksState, endDesks, enter, makeDesk, NEW, openDesks, placeOn, projectOn, putOn, resetDesks } from "@/lib/desks";
import { loadOrgs, orgsState, resetOrgs, whoseProject } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useProjectList } from "@/lib/project-list";
import { Sidebar } from "../workspace/sidebar";
import { Showing } from "./showing";

const { list } = vi.hoisted(() => ({ list: vi.fn() }));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: { list } }));
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_ada", handle: "ada" } }),
}));
vi.mock("@/lib/workspace-store", async (orig) => {
  const project = (id: string, owner: string): WorkspaceProject => ({ id, name: id, owner, description: "", icon: null, created_at: 0, resources: [] });
  const ws = { status: "ready", projects: [project("blog", "usr_ada"), project("platform", "org_1"), project("site", "org_1")], inventory: new Map(), kinds: new Set(), spend: new Map(), staged: {} };
  return { ...(await orig()), useWorkspace: () => ws, workspaceState: () => ws, loadWorkspace: vi.fn() };
});
// The sidebar's other rows read the agents' relay and the session's elevations: not this test's.
vi.mock("../workspace/agents", () => ({ useAgents: () => null, liveThreads: () => [], threadsOf: () => [] }));
vi.mock("../workspace/account", () => ({ AccountMenu: () => null }));
vi.mock("../workspace/elevation-notes", () => ({ ActiveElevations: () => null, ElevationOfferNote: () => null }));

const org = (id: string, name: string): Org => ({ id, name, display_name: name, kind: "org", base_repo_permission: "read", base_project_role: "viewer", created_by: "usr_ada", created_at: 0, role: "owner", members: 3 });
const ids = () => desksState().desks.map((d) => d.id);
const projects = () => screen.getAllByRole("link").map((a) => a.getAttribute("href")).filter((h) => h?.startsWith("/dashboard/projects/"));
const marks = () => within(screen.getByRole("navigation", { name: "Spaces" }));

beforeEach(async () => {
  resetDesks();
  localStorage.clear();
  sessionStorage.clear();
  resetOrgs();
  resetDesks("usr_ada");
  list.mockResolvedValue([org("org_1", "acme")]);
  await loadOrgs();
});

describe("desks", () => {
  it("shows what's on the desk and nothing else, and goes to another by its mark or its key", async () => {
    render(<Sidebar />);
    expect(projects()).toEqual(["/dashboard/projects/blog"]);
    fireEvent.click(marks().getByRole("button", { name: "acme" }));
    await waitFor(() => expect(projects()).toEqual(["/dashboard/projects/platform", "/dashboard/projects/site"]));
    // Whose billing shows and where a new project goes are the desk's too.
    expect(orgsState().scope).toBe("org_1");
    expect(onDeskKey(new KeyboardEvent("keydown", { code: "Digit1", altKey: true }))).toBe(true);
    await waitFor(() => expect(projects()).toEqual(["/dashboard/projects/blog"]));
  });

  it("keeps the order somebody put a desk's projects in", () => {
    act(() => enter("org_1"));
    const { unmount } = render(<Sidebar />);
    fireEvent.keyDown(screen.getByRole("link", { name: /^site/ }), { key: "ArrowUp", altKey: true });
    expect(projects()).toEqual(["/dashboard/projects/site", "/dashboard/projects/platform"]);
    unmount();
    render(<Sidebar />);
    expect(projects()).toEqual(["/dashboard/projects/site", "/dashboard/projects/platform"]);
  });

  it("has a project that's shared with an organisation on its desk, and the sharer's own where it was", () => {
    const shared_with = [{ id: "org_1", name: "acme", display_name: "acme", role: "viewer" as const, by: "bob" }];
    const on = (p: { owner: string; role: "owner" | "viewer" }) => desksState().desks.filter((d) => projectOn(d, { id: "shop", shared_with, ...p }, orgsState())).map((d) => d.id);
    expect(on({ owner: "usr_ada", role: "owner" })).toEqual(["personal", "org_1"]);
    expect(on({ owner: "usr_bob", role: "viewer" })).toEqual(["org_1"]);
    expect(whoseProject({ owner: "usr_bob", shared_with }, { orgs: [], scope: "org_1" }, { id: "usr_ada", handle: "ada" })).toEqual({ kind: "person", name: "bob", label: "Shared by bob" });
  });

  it("holds single projects of several owners, and a project opened from elsewhere moves to a desk it's on", () => {
    enter(NEW);
    putOn(NEW, "projects", "blog", "personal", true);
    putOn(NEW, "projects", "platform", "org_1", true);
    const id = makeDesk();
    act(() => enter(id));
    render(<Sidebar />);
    expect(projects().sort()).toEqual(["/dashboard/projects/blog", "/dashboard/projects/platform"]);
    act(() => deskHere("/dashboard/projects/site"));
    expect(desksState().current).toBe("org_1");
    expect(placeOn("org_1")?.href).toBe("/dashboard/projects/site");
  });

  it("makes an org's desk once: a deleted one stays gone, and one of an org they left goes", async () => {
    const acme = desksState().desks.find((d) => d.id === "org_1")!;
    expect(ids()).toEqual(["personal", "org_1"]);
    removeDesk(acme);
    list.mockResolvedValue([org("org_1", "acme"), org("org_2", "north")]);
    await loadOrgs();
    expect(ids()).toEqual(["personal", "org_2"]);
    // As it was kept, for the next visit.
    resetDesks("usr_ada");
    await loadOrgs();
    expect(ids()).toEqual(["personal", "org_2"]);
    list.mockResolvedValue([org("org_1", "acme")]);
    await loadOrgs();
    expect(ids()).toEqual(["personal"]);
  });

  it("takes a temporary desk away when its time is up, and the way back keeps it for good", () => {
    enter(NEW);
    putOn(NEW, "projects", "blog", "personal", true);
    changeDesk(NEW, { name: "Launch", life: { from: 0, to: DAY_MS } });
    const id = makeDesk();
    enter(id);
    expect(endDesks(Date.now() + DAY_MS - 60_000)).toEqual([]);
    const [over] = endDesks(Date.now() + DAY_MS + 60_000);
    expect([ids().includes(id), desksState().current === id]).toEqual([false, false]);
    over.back();
    expect(desksState().desks.find((d) => d.id === id)).toMatchObject({ name: "Launch", life: undefined });
  });

  it("keeps each account's desks apart", () => {
    changeDesk("personal", { name: "Mine" });
    openDesks("usr_grace");
    expect(desksState().desks[0].name).toBe("");
    openDesks("usr_ada");
    expect(desksState().desks[0].name).toBe("Mine");
  });

  it("stays on the space they came from while a new one is empty, then goes by what's picked for it", () => {
    act(() => enter("org_1"));
    act(() => deskHere("/dashboard/spaces/new"));
    render(<Sidebar />);
    const name = () => screen.getByRole("button", { name: /All spaces$/ }).getAttribute("aria-label");
    expect(name()).toBe("acme. All spaces");
    expect(projects().sort()).toEqual(["/dashboard/projects/platform", "/dashboard/projects/site"]);
    act(() => putOn(NEW, "projects", "blog", "personal", true));
    expect(name()).toBe("blog. All spaces");
    expect(projects()).toEqual(["/dashboard/projects/blog"]);
  });

  it("makes and edits a space from the button beside the marks, and has a mark for a new one only on it", async () => {
    act(() => enter("org_1"));
    render(<Sidebar />);
    expect(marks().queryByRole("button", { name: "New space" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "New space or organisation" }));
    expect(await screen.findByRole("menuitem", { name: /^New organisation/ })).toBeTruthy();
    fireEvent.click(await screen.findByRole("menuitem", { name: /^New space/ }));
    await waitFor(() => expect(desksState().current).toBe(NEW));
    expect(marks().getByRole("button", { name: "New space" }).getAttribute("aria-current")).toBe("true");
    act(() => enter("org_1"));
    fireEvent.click(screen.getByRole("button", { name: "New space or organisation" }));
    expect(await screen.findByRole("menuitem", { name: "Edit acme" })).toBeTruthy();
  });

  it("gives a space an icon, an emoji or the one it had, from the +, and keeps it", async () => {
    act(() => enter("org_1"));
    render(<Sidebar />);
    const acme = () => desksState().desks.find((d) => d.id === "org_1")!;
    fireEvent.click(screen.getByRole("button", { name: "New space or organisation" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Change acme's icon" }));
    const find = await screen.findByRole("textbox", { name: /^Find an icon/ });
    fireEvent.change(find, { target: { value: "animal" } });
    expect(screen.queryByRole("button", { name: "rocket" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "rabbit" }));
    expect(acme().icon).toBe("rabbit");
    fireEvent.change(find, { target: { value: "🇭🇺" } });
    expect(acme()).toMatchObject({ icon: null, emoji: "🇭🇺" });
    resetDesks("usr_ada");
    expect(acme().emoji).toBe("🇭🇺");
    fireEvent.click(await screen.findByRole("button", { name: "Default" }));
    expect(acme().emoji).toBeUndefined();
  });

  it("says whose Home, inbox and Workspaces a space has, and has each of several under the one name", async () => {
    const Whose = () => <p>{useProjectList().projects.map((p) => p.project.id).join()}</p>;
    render(
      <>
        <Sidebar />
        <Showing page="home">
          <Whose />
        </Showing>
      </>,
    );
    expect(screen.getByText("blog", { selector: "p" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Home shows Personal. Change it" }));
    const row = (name: string) => screen.findByRole("menuitemcheckbox", { name });
    // One always stays. The rest are ticked in the same menu, and it stays open.
    expect((await row("Personal")).getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(await row("acme"));
    const homes = () => screen.getAllByRole("link", { name: /^Home, / }).map((a) => `${a.getAttribute("aria-label")} ${a.getAttribute("href")}`);
    expect(homes()).toEqual(["Home, Personal /dashboard", "Home, acme /dashboard?of=org_1"]);
    expect(screen.getAllByRole("link", { name: "Home" })).toHaveLength(1);
    fireEvent.click(await row("Personal"));
    expect(screen.getByText("platform,site", { selector: "p" })).toBeTruthy();
    // Only that page: the space, its lists and its other pages are as they were.
    expect(screen.queryByRole("link", { name: /^Home, / })).toBeNull();
    expect(projects()).toEqual(["/dashboard/projects/blog"]);
    expect(orgsState().scope).toBe("personal");
    // Kept for the next visit, until they leave the organisation.
    resetDesks("usr_ada");
    expect(desksState().desks[0].shows).toEqual({ home: ["org_1"] });
    list.mockResolvedValue([]);
    await act(loadOrgs);
    expect(desksState().desks[0].shows).toBeUndefined();
  });

  it("puts a project in another space where it's dropped, and keeps how the switcher looks", async () => {
    dropOn("org_1", "projects", "blog", "personal", "blog");
    act(() => enter("org_1"));
    changeSwitcher({ look: "names", round: true });
    resetDesks("usr_ada");
    await loadOrgs();
    expect(desksState().switcher).toEqual({ look: "names", round: true, top: false });
    render(<Sidebar />);
    expect(marks().getByText("acme")).toBeTruthy();
    expect(projects()).toContain("/dashboard/projects/blog");
  });
});
