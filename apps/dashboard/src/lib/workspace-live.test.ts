import { describe, expect, it } from "vitest";
import type { LiveEvent, WorkspaceProject } from "./workspace-api";
import { applyLive } from "./workspace-live";
import { withProvisioning, type ResourceView } from "./workspace-resources";

const project = (resources: WorkspaceProject["resources"] = []): WorkspaceProject => ({ id: "prj_a", name: "shop", description: "", icon: null, created_at: 1, resources });
const ev = (seq: number, kind: LiveEvent["kind"], data: Record<string, unknown>): LiveEvent => ({ cursor: `c${seq}`, project: "prj_a", at: seq * 10, kind, data: { actor: "roll", ...data } });

describe("provisioning on the live feed", () => {
  it("shows a card being made, then what its product says once it flips to ready (or why it failed)", () => {
    const placed = ev(1, "resource.placed", { kind: "repo", ref: "acme/site", x: 0, y: 0, added_at: 1, provisioning: { state: "creating", at: 1 } });
    let a = applyLive([project()], [placed], () => true);
    // What its product says meanwhile: importing.
    let view: ResourceView = { kind: "repo", ref: "acme/site", name: "site", sub: "", state: "starting", stateLabel: "Importing", meta: "", stats: [], facts: [] };
    const card = () => withProvisioning(view, a.projects[0].resources[0]);
    expect([card()?.state, card()?.stateLabel]).toEqual(["starting", "Creating"]);

    a = applyLive(a.projects, [ev(2, "resource.state", { kind: "repo", ref: "acme/site", state: "ready", error: null })], () => true);
    view = { ...view, state: "online", stateLabel: "main" };
    expect([card()?.state, card()?.stateLabel]).toEqual(["online", "main"]);
    // Its product's list is read again: the card says what it is now.
    expect([...a.kinds]).toEqual(["repo"]);

    view = { ...view, state: "starting", stateLabel: "Importing" };
    a = applyLive(a.projects, [ev(3, "resource.state", { kind: "repo", ref: "acme/site", state: "failed", error: "the remote refused" })], () => true);
    expect([card()?.state, card()?.attached]).toEqual(["failed", "the remote refused"]);
  });

  it("lets its product's own word win over a creating that may be stale", () => {
    const a = applyLive([project()], [ev(1, "resource.placed", { kind: "service", ref: "svc_a", x: 0, y: 0, added_at: 1, provisioning: { state: "creating", at: 1 } })], () => true);
    const running: ResourceView = { kind: "service", ref: "svc_a", name: "web", sub: "", state: "online", stateLabel: "Running", meta: "", stats: [], facts: [] };
    expect(withProvisioning(running, a.projects[0].resources[0])?.stateLabel).toBe("Running");
  });

  it("reads a resource's product again when a part of it changes (a search connector's state)", () => {
    const a = applyLive([project([{ kind: "search", ref: "src_logs", x: 0, y: 0, added_at: 1 }])], [ev(1, "resource.changed", { kind: "search", ref: "src_logs", part: "connector", id: "orders", state: "lagging" })], () => true);
    expect([...a.kinds]).toEqual(["search"]);
  });

  it("never moves a card back while this tab's own move of it is being written", () => {
    const at = project([{ kind: "redis", ref: "rdb_1", x: 300, y: 0, added_at: 1 }]);
    const a = applyLive([at], [ev(1, "resource.placed", { kind: "redis", ref: "rdb_1", x: 10, y: 0, added_at: 1 })], () => true, () => true);
    expect(a.projects[0].resources[0].x).toBe(300);
  });
});
