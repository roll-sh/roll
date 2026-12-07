import { act, render, screen, waitFor } from "@testing-library/react";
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
const { InShell, panelViewOf, resetTeammatePanel, teammatePanel, useHostsPanel } = await import("@/lib/bots-panel");
const { TeammateHost } = await import("./teammate-host");

/** A page in its frame, as `AppShell` hosts the panel (each page mounts a frame of its own). */
function Page({ name }: { name: string }) {
  useHostsPanel();
  return (
    <InShell.Provider value={true}>
      <h1>{name}</h1>
      <Link href="/app/bots/acme/rev">Rev</Link>
      <Link href="/b">Elsewhere</Link>
    </InShell.Provider>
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
  const router = createRouter({ routeTree: root.addChildren([page("/a", "Home"), page("/b", "A repo"), page("/app/bots/acme/rev/sessions/bss_1", "Rev's session, expanded")]), history: createMemoryHistory({ initialEntries: [at] }) });
  render(<RouterProvider router={router} />);
  return router;
}

beforeEach(() => resetTeammatePanel());

describe("the teammate panel", () => {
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
    expect(panelViewOf("/app/bots/acme/rev")).toEqual({ kind: "bot", owner: "acme", handle: "rev", tab: "now" });
    expect(panelViewOf("/app/bots/acme/rev?tab=memory")).toEqual({ kind: "bot", owner: "acme", handle: "rev", tab: "memory" });
    expect(panelViewOf("/app/bots/acme/rev/sessions/bss_1")).toEqual({ kind: "bot", owner: "acme", handle: "rev", tab: "now", session: "bss_1" });
    expect(panelViewOf("/app/bots/inbox")).toEqual({ kind: "inbox" });
    // A lead's goal, new bot and settings need the window; someone else's bot's profile stays a page.
    expect(panelViewOf("/app/bots/new")).toBeNull();
    expect(panelViewOf("/app/bots/settings")).toBeNull();
    expect(panelViewOf("/app/bots/acme/lead/goals/12")).toBeNull();
    expect(panelViewOf("/acme/@rev", () => false)).toBeNull();
    expect(panelViewOf("/acme/@rev", () => true)).toEqual({ kind: "bot", owner: "acme", handle: "rev", tab: "now" });
  });

  it("opens a deep link to a session as the panel expanded, and docks again on the way back", async () => {
    resetTeammatePanel({ open: true, view: { kind: "bot", owner: "acme", handle: "rev", tab: "now" } });
    const router = app("/app/bots/acme/rev/sessions/bss_1");
    expect(await screen.findByRole("heading", { name: "Rev's session, expanded" })).toBeInTheDocument();
    expect(screen.queryByRole("complementary", { name: "Teammate" })).not.toBeInTheDocument();

    await act(() => router.navigate({ href: "/b" }));
    expect(await screen.findByText("panel on @rev")).toBeInTheDocument();
  });
});
