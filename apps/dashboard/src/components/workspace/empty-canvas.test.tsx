import { fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { workspace, type WorkspaceState } from "@/lib/workspace-store";
import type { Making } from "./make-popup";
import { ProjectPage } from "./project-page";

const project = { id: "prj_1", name: "shop", description: "", icon: null, role: "admin", resources: [] } as unknown as WorkspaceProject;
// A project with one service on its canvas, and nothing for it to use yet.
const api = { kind: "service", ref: "svc_1", name: "api", sub: "api.roll.app", state: "running", stateLabel: "Running", meta: "", stats: [], href: "/dashboard/apps/svc_1", facts: [] };
const running = { id: "prj_2", name: "billing", description: "", icon: null, role: "admin", resources: [{ kind: "service", ref: "svc_1", x: 48, y: 48 }] } as unknown as WorkspaceProject;
const ws = {
  status: "ready",
  projects: [project, running],
  inventory: new Map([["service:svc_1", api]]),
  kinds: new Set(["service", "postgres", "redis", "repo"]),
  spend: new Map(),
  staged: {},
} as unknown as WorkspaceState;

vi.mock("@/lib/workspace-store", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-store")>();
  return { ...real, useWorkspace: () => ws, workspace: { ...real.workspace, stage: vi.fn(() => ({ id: "stg_1" })) } };
});
// The page's frame and what it loads beside the canvas: not what's under test.
vi.mock("../app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => <div>{children}</div> }));
vi.mock("../apps/live", async (orig) => ({
  ...(await orig<typeof import("../apps/live")>()),
  useProjectServices: () => ({ services: [], refresh: () => {} }),
  useProjectTraffic: () => null,
}));
vi.mock("../apps/project-drift", () => ({ ProjectDrift: () => null }));
vi.mock("../apps/folder-deploy", () => ({ FolderDeploy: () => null }));
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/secrets-api")>()),
  secretsApi: () => ({ overview: async () => Promise.reject(new Error("off")), health: async () => [] }),
}));

// The popup's insides have their own tests: here, only what it's opened for and where.
vi.mock("./make-sheets", async (orig) => ({
  ...(await orig<typeof import("./make-sheets")>()),
  MakePopup: Object.assign(({ making }: { making: Making }) => <output>{JSON.stringify(making)}</output>, { warm: () => {} }),
}));

describe("an empty project's canvas", () => {
  it("sketches a start, and makes what's picked where its sketch was", () => {
    render(<ProjectPage id="prj_1" />);
    expect(screen.getByText("What should shop run?")).toBeTruthy();
    // What this rolld runs, sketched; no secrets card where they can't be read.
    expect(screen.getByRole("button", { name: "Add a repository" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add a service" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add a secret" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Add Postgres" }));
    expect(vi.mocked(workspace.stage)).toHaveBeenCalledWith("prj_1", "postgres", "shop-db", { x: 656, y: 48 });
  });
});

describe("a project's canvas with something on it", () => {
  it("adds from the dock, and a card's + stages what goes with it, linked and beside it", () => {
    render(<ProjectPage id="prj_2" />);
    // Always there to add with: the whole list, and the common kinds in one click.
    const dock = screen.getByRole("toolbar", { name: "Add to the project" });
    expect(dock.querySelector('[aria-label="New Redis"]')).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Connect api" }));
    fireEvent.click(screen.getByRole("button", { name: /^New Postgres.+/ }));
    // Made next to the service it's for, and linked to it once it exists.
    expect(vi.mocked(workspace.stage)).toHaveBeenLastCalledWith("prj_2", "postgres", "billing-db", { x: 352, y: 48 }, { service: "svc_1", kind: "postgres" });
  });

  it("adds a repository from the Add menu, its card at a free spot", () => {
    render(<ProjectPage id="prj_2" />);
    fireEvent.keyDown(document.body, { key: "a" });
    fireEvent.click(screen.getByRole("button", { name: /^Repository.+/ }));
    expect(JSON.parse(screen.getByRole("status").textContent!)).toEqual({ what: "repo", at: { x: expect.any(Number), y: expect.any(Number) } });
  });
});
