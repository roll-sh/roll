import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PanelView } from "@/lib/bots-panel";

// The real router (the shared setup stubs its links and location): pages and links move for real here.
vi.mock("@tanstack/react-router", async (orig) => await orig());
// The panel's contents are their own tests' (bots-app, bots-conversation): here only what it shows.
vi.mock("./teammate-panel", () => ({ TeammatePanel: ({ view }: { view: PanelView }) => <p>panel on {view.kind === "bot" ? `@${view.handle}` : "Needs you"}</p> }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "ada" }) }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig()), useOrgs: () => ({ orgs: [], status: "ready" }) }));
vi.mock("@/lib/bots-team", async (orig) => ({ ...(await orig()), useTeamFollow: () => {} }));

const { Link } = await import("@/components/link");
const { PanelLinks, panelViewOf, resetTeammatePanel, teammatePanel, useHostsPanel } = await import("@/lib/bots-panel");
const { TeammateHost } = await import("./teammate-host");
const { TeammateResize } = await import("./teammate-resize");

/** A page in its frame, as `AppShell` hosts the panel (each page mounts a frame of its own). */
function Page({ name }: { name: string }) {
  useHostsPanel();
  return (
    <PanelLinks.Provider value={true}>
      <h1>{name}</h1>
      <Link href="/dashboard/bots/acme/rev">Rev</Link>
      <Link href="/b">Elsewhere</Link>
    </PanelLinks.Provider>
  );
}

function app(at: string) {
  const root = createRootRoute({
    component: () => (
      <>
        <Outlet />
        <TeammateHost />
      </>
    ),
  });
  const page = (path: string, name: string) => createRoute({ getParentRoute: () => root, path, component: () => <Page name={name} /> });
  const router = createRouter({ routeTree: root.addChildren([page("/a", "Home"), page("/b", "A repo"), page("/dashboard/bots/acme/rev", "Rev, expanded")]), history: createMemoryHistory({ initialEntries: [at] }) });
  render(<RouterProvider router={router} />);
  return router;
}

beforeEach(() => resetTeammatePanel());

describe("the teammate panel", () => {
  it("remembers a drag across closing, also resizes from the keyboard and resets", () => {
    const first = render(<TeammateResize />);
    const grip = () => screen.getByRole("separator", { name: "Resize teammate panel" });
    const value = () => Number(grip().getAttribute("aria-valuenow"));
    const initial = value();
    grip().setPointerCapture = vi.fn();
    fireEvent.pointerDown(grip(), { pointerId: 1, clientX: 500, button: 0 });
    fireEvent.pointerMove(grip(), { pointerId: 1, clientX: 440 });
    fireEvent.pointerUp(grip(), { pointerId: 1, clientX: 440 });
    expect(value()).toBe(initial + 60);
    fireEvent.pointerDown(grip(), { pointerId: 2, clientX: 440, button: 0 });
    fireEvent.pointerMove(grip(), { pointerId: 2, clientX: 600 });
    fireEvent.pointerCancel(grip(), { pointerId: 2 });
    expect(value()).toBe(initial + 60);
    first.unmount();
    render(<TeammateResize />);
    expect(value()).toBe(initial + 60);
    fireEvent.keyDown(grip(), { key: "ArrowRight" });
    expect(value()).toBeLessThan(initial + 60);
    fireEvent.keyDown(grip(), { key: "End" });
    expect(value()).toBe(Number(grip().getAttribute("aria-valuemax")));
    fireEvent.doubleClick(grip());
    expect(value()).toBe(initial);
  });

  it("opens on a bot from a link without leaving the page, and stays open on it across pages", async () => {
    const router = app("/a");
    await userEvent.click(await screen.findByRole("link", { name: "Rev" }));
    expect(await screen.findByText("panel on @rev")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/a");

    await userEvent.click(screen.getByRole("link", { name: "Elsewhere" }));
    expect(await screen.findByRole("heading", { name: "A repo" })).toBeInTheDocument();
    expect(screen.getByText("panel on @rev")).toBeInTheDocument();
    expect(teammatePanel.get()).toMatchObject({ open: true, view: { kind: "bot", owner: "acme", handle: "rev" } });

    // Escape closes it; the page stays.
    await act(async () => screen.getByRole("complementary", { name: "Teammate" }).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    await waitFor(() => expect(screen.queryByText("panel on @rev")).not.toBeInTheDocument());
    expect(router.state.location.pathname).toBe("/b");
  });

  it("reads the addresses links from pull requests, Slack and mail use as the panel expanded", () => {
    expect(panelViewOf("/dashboard/bots/acme/rev")).toEqual({ kind: "bot", owner: "acme", handle: "rev" });
    // A work session is a page of its own; the chat is the bot.
    expect(panelViewOf("/dashboard/bots/acme/rev/sessions/bss_1")).toBeNull();
    expect(panelViewOf("/dashboard/bots/inbox")).toEqual({ kind: "inbox" });
    // A lead's goal, new bot and settings need the window; someone else's bot's profile stays a page.
    expect(panelViewOf("/dashboard/bots/new")).toBeNull();
    expect(panelViewOf("/dashboard/bots/settings")).toBeNull();
    expect(panelViewOf("/dashboard/bots/acme/lead/goals/12")).toBeNull();
    expect(panelViewOf("/acme/@rev", () => false)).toBeNull();
    expect(panelViewOf("/acme/@rev", () => true)).toEqual({ kind: "bot", owner: "acme", handle: "rev" });
  });

  it("opens a deep link to a bot as the panel expanded, and docks again on the way back", async () => {
    resetTeammatePanel({ open: true, view: { kind: "bot", owner: "acme", handle: "rev" } });
    const router = app("/dashboard/bots/acme/rev");
    expect(await screen.findByRole("heading", { name: "Rev, expanded" })).toBeInTheDocument();
    expect(screen.queryByRole("complementary", { name: "Teammate" })).not.toBeInTheDocument();

    await act(() => router.navigate({ href: "/b" }));
    expect(await screen.findByText("panel on @rev")).toBeInTheDocument();
  });
});
