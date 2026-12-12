import { act, screen, waitFor, within } from "@testing-library/react";
import { StrictMode } from "react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { EMPTY_INBOX, type Command, type Machine } from "@/lib/agents-api";
import { openProjectDialog, resetProjectDialogs } from "@/lib/agents-project-dialogs";
import { resetAgentsSurface } from "@/lib/agents-surface";
import { NO_CANVAS } from "./machine-projects";
import { projectActions, ProjectDialogs } from "./project-actions";
import { showInboxToast } from "./threads-sidebar";
import { machine, mirrored, project, thread } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, SIZE, type AgentsHarness } from "@/test/agents-render";

// The workspace: one project holds acme/roll, so a sandbox for it is made for that project.
vi.mock("@/lib/workspace-store", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/lib/workspace-store")>();
  const at = { x: 0, y: 0, added_at: 0 };
  const projects = [
    { id: "prj_other", name: "other", description: "", icon: null, created_at: 0, resources: [{ kind: "repo" as const, ref: "acme/web", ...at }] },
    { id: "prj_roll", name: "roll", description: "", icon: null, created_at: 0, resources: [{ kind: "postgres" as const, ref: "pg_1", ...at }, { kind: "repo" as const, ref: "acme/roll", ...at }] },
  ];
  return { ...real, workspaceState: () => ({ ...real.workspaceState(), projects }) };
});

const ROLL = project({ repo: { owner: "acme", repo: "roll" }, git: { branch: "main", head: "f35f34cf", remote: "origin", dirty: false } });
const labels = (h: AgentsHarness, opts: Parameters<typeof projectActions>[2] = {}) => projectActions({ ...h.ctx, canvas: NO_CANVAS }, ROLL, opts).map((a) => a.label);
const sent = (h: AgentsHarness) => h.command.mock.calls.map(([, , c]) => c);

afterEach(() => {
  resetProjectDialogs();
  resetAgentsSurface();
  showInboxToast(null);
  localStorage.clear();
});

describe("a project's actions", () => {
  it("are one list, in one order, with what applies to the project", () => {
    const h = agentsHarness({
      entities: [mirrored("project", ROLL, 1), mirrored("thread", thread({ id: "thr_s", inbox: { ...EMPTY_INBOX, settle: { state: "settled", at: 1, by: "user" } } }), 2)],
      ctx: { startNew: vi.fn(), focusProject: vi.fn(), services: fakeServices() },
    });
    expect(labels(h, { remove: () => {} })).toEqual([
      "New agent here",
      "Run on another machine or a sandbox…",
      "Focus on this project only",
      "Pull",
      "Open in roll code",
      "Settings",
      "Settled and archived (1)",
      "Remove from roll",
    ]);
    // A folder that isn't a roll repo can't be cloned onto a sandbox; a share's replay only looks.
    const folder = projectActions({ ...h.ctx, canvas: NO_CANVAS }, project({ git: null }), {}).map((a) => a.label);
    expect(folder).not.toContain("Run on another machine or a sandbox…");
    expect(folder).not.toContain("Pull");
    expect(projectActions({ ...h.ctx, readOnly: true, canvas: NO_CANVAS }, ROLL, { remove: () => {} }).map((a) => a.label)).toEqual(["Focus on this project only", "Open in roll code", "Settings", "Settled and archived (1)"]);
    // On the canvas, pinning it onto the view.
    const pinned = projectActions({ ...h.ctx, canvas: { unused: new Map(), kept: () => true, keep: vi.fn() } }, ROLL).map((a) => a.label);
    expect(pinned).toContain("Unpin from the canvas");
  });

});

describe("putting a project's repo on a machine or a new sandbox", () => {
  const BOX: Machine = { ...machine(), id: "mch_box", name: "roll-sandbox", online: false, info: null, sandbox: { local: true, size: "standard", tier: "shared", status: "creating" } };

  function setup(machines?: Machine[]) {
    const create = vi.fn(async () => ({ sandbox: { id: "sbx_1" } as never, machine: BOX }));
    const reload = vi.fn();
    const startNew = vi.fn();
    const h = agentsHarness({
      machines,
      entities: [mirrored("project", ROLL, 1)],
      reply: (c: Command) => (c.type === "project.add" ? { type: "created", id: "prj_on_box" } : { type: "ok" }),
      ctx: {
        startNew,
        services: fakeServices({ sandboxes: { create } }),
        sandboxes: { list: { sandboxes: [], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true }, error: null, byMachine: new Map(), usage: new Map(), reload },
      },
    });
    // Strict, as in development: effects run twice.
    renderAgents(
      <StrictMode>
        <ProjectDialogs />
      </StrictMode>,
      h,
    );
    return { h, create, startNew };
  }

  it("rents one for the workspace project that holds the repo, waits for it to say hello, clones the repo onto it, then starts an agent there", async () => {
    const { h, create, startNew } = setup();
    act(() => openProjectDialog({ kind: "place", repo: ROLL.repo!, name: ROLL.name }));
    const dialog = await screen.findByRole("dialog", { name: "Run roll on…" });
    await userEvent.click(within(dialog).getByRole("button", { name: /Rent a new sandbox/ }));
    expect(within(dialog).getByRole("radio", { name: /^Standard/ })).toBeChecked();
    expect(within(dialog).getByRole("textbox", { name: "Sandbox name" })).toHaveValue("roll-sandbox");
    await userEvent.click(within(dialog).getByRole("button", { name: "Rent and clone" }));
    expect(create).toHaveBeenCalledWith("acme", { name: "roll-sandbox", size: "standard", project: "prj_roll" });
    const steps = within(dialog).getByRole("list", { name: "Progress" });
    await waitFor(() => expect(within(steps).getAllByRole("listitem")[1]).toHaveAttribute("aria-current", "step"));
    expect(sent(h).some((c) => c.type === "project.add")).toBe(false);

    // Its daemon says hello: the clone goes to it, by the project's repo.
    act(() => h.client.enqueue({ type: "machine", cursor: 9, machine: { ...BOX, online: true, info: machine().info } }));
    await waitFor(() => expect(sent(h).some((c) => c.type === "project.add")).toBe(true));
    const checkout = { ...ROLL, id: "prj_on_box" };
    act(() => h.client.enqueue({ type: "entity", ...mirrored("project", { ...checkout, clone_status: { status: "cloning", progress: 42 } }, 10, BOX.id) }));
    await within(dialog).findByText(/42%/);
    expect(within(dialog).queryByRole("button", { name: "Start an agent" })).toBeNull();
    act(() => h.client.enqueue({ type: "entity", ...mirrored("project", checkout, 11, BOX.id) }));
    await within(dialog).findByText("roll is ready on roll-sandbox.", { exact: false });
    expect(h.command.mock.calls.find(([, , c]) => c.type === "project.add")?.slice(0, 1)).toEqual(["mch_box"]);
    expect(sent(h).find((c) => c.type === "project.add")).toEqual({ type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "roll" } });
    await userEvent.click(within(dialog).getByRole("button", { name: "Start an agent" }));
    expect(startNew).toHaveBeenCalledWith("prj_on_box");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });


  it("clones it onto a sandbox the owner has that's asleep (the command wakes it), then starts an agent there; one that has it already goes straight to it", async () => {
    const asleep: Machine = { ...BOX, id: "mch_nap", name: "nap", sandbox: { local: true, size: "standard", tier: "shared", status: "stopped" } };
    const { h, create, startNew } = setup([machine(), asleep]);
    act(() => openProjectDialog({ kind: "place", repo: ROLL.repo!, name: ROLL.name }));
    const dialog = await screen.findByRole("dialog", { name: "Run roll on…" });
    const mine = within(dialog).getByRole("list", { name: "Your machines" });
    // The machine the project is on already says so; the asleep one says picking it wakes it.
    expect(within(mine).getByRole("button", { name: /ada-mbp/ })).toHaveTextContent("Has it already");
    await userEvent.click(within(mine).getByRole("button", { name: /nap.*wakes it/ }));
    act(() => h.client.enqueue({ type: "entity", ...mirrored("project", { ...ROLL, id: "prj_on_box" }, 10, asleep.id) }));
    await within(dialog).findByText("roll is ready on nap.", { exact: false });
    expect(h.command.mock.calls.find(([, , c]) => c.type === "project.add")?.slice(0, 1)).toEqual(["mch_nap"]);
    expect(create).not.toHaveBeenCalled();
    await userEvent.click(within(dialog).getByRole("button", { name: "Start an agent" }));
    expect(startNew).toHaveBeenCalledWith("prj_on_box");
  });
});
