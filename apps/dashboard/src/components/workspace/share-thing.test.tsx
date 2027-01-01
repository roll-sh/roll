// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PlacedResource, WorkspaceProject } from "@/lib/workspace-api";

vi.mock("@/lib/accounts-session", async (real) => ({ ...(await real<object>()), useSession: () => ({ status: "signed_in", user: { id: "usr_ann", handle: "ann" } }) }));
const { workspaceApi } = await import("@/lib/workspace-api");
const { workspace } = await import("@/lib/workspace-store");
const { ShareThing } = await import("./share-thing");
const { ConfirmHost } = await import("../confirm-dialog");

const project = (id: string, more: Partial<WorkspaceProject> = {}) => ({ id: `prj_${id}`, name: id, owner: "usr_ann", role: "owner", description: "", icon: null, created_at: 1, resources: [], ...more }) as WorkspaceProject;
const acme = { id: "org_acme", name: "acme", display_name: "Acme" };
const projects = [project("shop"), project("blog"), project("team", { owner: "org_acme", org: acme, role: "admin" }), project("seen", { owner: "org_acme", org: acme, role: "viewer" })];
const orders: PlacedResource = { kind: "postgres", ref: "pg_orders", x: 0, y: 0, added_at: 1, home: "here" };
const shown = (of: PlacedResource) => (
  <>
    <ShareThing project={projects[0]} of={of} name="orders" projects={projects} open onClose={() => {}} whole={() => {}} />
    <ConfirmHost />
  </>
);

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("sharing one thing of a project", () => {
  it("offers the projects they run, shares in one press, and says who still knows the password when it stops", async () => {
    const [share, stop] = [vi.spyOn(workspaceApi, "shareThing").mockResolvedValue({} as never), vi.spyOn(workspaceApi, "unshareThing").mockResolvedValue(null)];
    vi.spyOn(workspace, "reread").mockResolvedValue();
    const { rerender } = render(shown(orders));
    expect(screen.getByRole("button", { name: /^blog/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^(shop|seen)/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^team/ }));
    await waitFor(() => expect(share).toHaveBeenCalledWith("prj_shop", orders, "prj_team", "view"));

    const on = { ...orders, shared_to: [{ project: "prj_team", name: "team", org: acme, access: "use" as const, by: "ann", at: 1 }] };
    rerender(shown(on));
    expect(screen.queryByRole("button", { name: /^team/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(await screen.findByText(/Whoever copied its password can still connect/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stop sharing" }));
    await waitFor(() => expect(stop).toHaveBeenCalledWith("prj_shop", on, "prj_team"));
  });
});
