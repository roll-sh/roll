import { fireEvent, render, screen, waitFor } from "@testing-library/react";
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
vi.mock("../apps/project-drift", () => ({ ProjectDrift: () => null, useProjectDrift: () => [] }));
vi.mock("../apps/folder-deploy", () => ({ FolderDeploy: () => null }));
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/secrets-api")>()),
  secretsApi: () => ({ overview: async () => Promise.reject(new Error("off")), health: async () => [] }),
}));

// Not here yet, as on a slow line: the project's own letters work before it.
vi.mock("../resource/pages", () => new Promise<never>(() => {}));
// The popup's insides have their own tests: here, only what it's opened for and where.
vi.mock("./make-sheets", async (orig) => ({
  ...(await orig<typeof import("./make-sheets")>()),
  MakePopup: Object.assign(({ making }: { making: Making }) => <output>{JSON.stringify(making)}</output>, { warm: () => {} }),
}));

/** What the server answers for a project's secrets; nothing else here asks it. */
vi.mock("../resource/secrets/read", async (orig) => ({
  ...(await orig<typeof import("../resource/secrets/read")>()),
  read: async (path: string) => {
    if (!path.includes("prj_2")) throw new Error("off");
    return path.endsWith("/health") ? [] : path.endsWith("/syncs") ? { syncs: [], kinds: [] } : { environments: [{ slug: "development", name: "Development", kind: "standard", position: 0, secrets: 0 }] };
  },
}));

describe("an empty project's canvas", () => {
  it("asks what it should run, and makes what's picked in one press", async () => {
    render(<ProjectPage id="prj_1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Postgres" }));
    expect(vi.mocked(workspace.stage)).toHaveBeenCalledWith("prj_1", "postgres", "shop-db", { x: expect.any(Number), y: expect.any(Number) }, undefined, undefined);
    // What this rolld doesn't run isn't offered.
    expect(screen.queryByRole("button", { name: "Bucket" })).toBeNull();
  });
});

describe("a project's canvas with something on it", () => {
  it("makes what goes with a card from its +, linked and beside it", async () => {
    render(<ProjectPage id="prj_2" />);
    fireEvent.click(screen.getByRole("button", { name: "Connect api" }));
    fireEvent.click(await screen.findByRole("button", { name: "Postgres" }));
    const [id, kind, name, at, link] = vi.mocked(workspace.stage).mock.lastCall!;
    expect([id, kind, name, link]).toEqual(["prj_2", "postgres", "billing-db", { service: "svc_1", kind: "postgres" }]);
    // Beside the card it's for, on nothing.
    expect(at!.x > 48 || at!.y > 48).toBe(true);
  });

  it("keeps the Secrets card's first place with the project, so it's the same for everybody", async () => {
    const arrange = vi.spyOn(workspace, "arrange").mockResolvedValue([]);
    render(<ProjectPage id="prj_2" />);
    await waitFor(() => expect(arrange).toHaveBeenCalledTimes(1));
    // Beside the first card, on nothing.
    expect(arrange).toHaveBeenCalledWith("prj_2", { secrets: { x: 352, y: 48 } });
  });

  it("adds a repository of another git host from Add, which A opens before a page's code is here, its card at a free spot", async () => {
    render(<ProjectPage id="prj_2" />);
    fireEvent.keyDown(document.body, { key: "a" });
    fireEvent.click(await screen.findByRole("button", { name: /^Repository/ }));
    fireEvent.click(await screen.findByRole("button", { name: /^GitLab, Bitbucket and others/ }));
    expect(JSON.parse((await screen.findByText(/"what"/)).textContent!)).toEqual({ what: "repo", at: { x: expect.any(Number), y: expect.any(Number) } });
  });
});
