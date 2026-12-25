import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { liveFeed, loadWorkspace, useWorkspace, type WorkspaceState } from "@/lib/workspace-store";
import { NoSuchProject, WhatBecame } from "./missing-project";


const project = (id: string): WorkspaceProject => ({ id, name: id, description: "", icon: null, created_at: 0, resources: [] });
const ready = (projects: WorkspaceProject[]): WorkspaceState => ({ status: "ready", projects, inventory: new Map(), kinds: new Set(), spend: new Map(), staged: {} });
const secrets = (id: string) => `/dashboard/projects/${id}?card=secrets`;

describe("a link to a project that isn't there", () => {
  it("offers the person's own projects, all of them, and a new one", () => {
    render(<NoSuchProject ws={ready(["shop", "blog", "a", "b", "c", "d"].map(project))} to={secrets} />);
    expect(screen.getByRole("link", { name: "shop" })).toHaveAttribute("href", "/dashboard/projects/shop?card=secrets");
    expect(screen.queryByRole("link", { name: "d" })).toBeNull();
    expect(screen.getByRole("link", { name: "All 6 projects" })).toHaveAttribute("href", "/dashboard");
    expect(screen.getByRole("button", { name: "New project" })).toBeInTheDocument();
  });

  it("with no projects, offers to make one", () => {
    render(<NoSuchProject ws={ready([])} to={secrets} />);
    expect(screen.queryByRole("listitem")).toBeNull();
    expect(screen.getByRole("link", { name: "All projects" })).toHaveAttribute("href", "/dashboard");
    expect(screen.getByRole("button", { name: "New project" })).toBeInTheDocument();
  });
});

describe("a project somebody deletes while it's open", () => {
  const Page = ({ id }: { id: string }) => <WhatBecame id={id} ws={useWorkspace()} to={secrets} />;
  /** `back`: what this person may bring back. */
  async function deletes(back: object[]) {
    vi.stubGlobal("fetch", async (input: string | URL) => {
      const path = new URL(String(input), "http://roll.test").pathname;
      const body = path === "/v1/workspace/projects" ? [project("shop")] : path === "/v1/workspace/deleted" ? { days: 7, projects: back } : undefined;
      return new Response(JSON.stringify(body ?? { error: "not found" }), { status: body ? 200 : 404, headers: { "content-type": "application/json" } });
    });
    await loadWorkspace();
    await act(() => liveFeed.push([{ cursor: "c1", project: "shop", at: Date.now() - 180_000, kind: "project.deleted", data: { actor: "operator", name: "shop" } }]));
  }
  afterEach(() => {
    cleanup();
    liveFeed.stop();
    forgetKnown();
    vi.unstubAllGlobals();
  });

  it("says who deleted it to whoever had it, and to a stranger that there's no such project", async () => {
    await deletes([]);
    render(<Page id="shop" />);
    expect(await screen.findByRole("heading", { name: "shop was deleted" })).toBeInTheDocument();
    expect(await screen.findByText("An admin of roll deleted it 3 minutes ago. Whoever it belongs to can bring it back for 7 days.")).toBeInTheDocument();
    cleanup();
    render(<Page id="prj_other" />);
    expect(await screen.findByRole("heading", { name: "There's no such project" })).toBeInTheDocument();
  });

  it("offers it back to whoever may", async () => {
    await deletes([{ id: "shop", name: "shop", icon: null, deleted_at: Date.now(), deleted_by: "operator", until: Date.now() + 7 * 86_400_000, members: 3, cards: 8, holds: null }]);
    render(<Page id="shop" />);
    expect(await screen.findByRole("button", { name: "Bring it back" })).toBeInTheDocument();
    expect(screen.getByText(/Comes back with its 3 people and 8 cards on its canvas\./)).toBeInTheDocument();
  });
});
