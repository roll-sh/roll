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

  it("asks whose a shared thing is, keeps saying it while the card moves, and drops it once it's over", () => {
    const db = { kind: "redis" as const, ref: "rdb_1", x: 0, y: 0, added_at: 1 };
    const came = applyLive([project()], [ev(1, "resource.placed", { ...db, shared: true })], () => true);
    expect([...came.read]).toEqual([project().id]);
    const shared_from = { access: "use" as const, by: "ann" };
    const moved = applyLive([project([{ ...db, shared_from }])], [ev(2, "resource.placed", { ...db, x: 300 })], () => true);
    expect(moved.projects[0].resources[0]).toMatchObject({ x: 300, shared_from });
    const over = applyLive(moved.projects, [ev(3, "resource.removed", { kind: "redis", ref: "rdb_1", reason: "unshared" })], () => true);
    expect([over.projects[0].resources, [...over.kinds], [...over.forget]]).toEqual([[], ["redis"], []]);
  });

  it("shows a repository that went to another owner as gone, whatever has its old name now, until it's back", () => {
    const main: ResourceView = { kind: "repo", ref: "acme/site", name: "site", sub: "", state: "online", stateLabel: "main", meta: "", stats: [], facts: [] };
    const moved = applyLive([project([{ kind: "repo", ref: "acme/site", x: 0, y: 0, added_at: 1 }])], [ev(1, "resource.owner_changed", { kind: "repo", ref: "acme/site", state: "moved", moved_at: 10 })], () => true);
    expect(withProvisioning(main, moved.projects[0].resources[0])).toMatchObject({ state: "missing", stateLabel: "Moved to another owner", moved: true });
    const back = applyLive(moved.projects, [ev(2, "resource.owner_changed", { kind: "repo", ref: "acme/site", state: "back", moved_at: null })], () => true);
    expect(withProvisioning(main, back.projects[0].resources[0])).toBe(main);
  });

  it("shows a deleted bucket's card as deleted until one is placed again", () => {
    const photos: ResourceView = { kind: "bucket", ref: "photos", name: "photos", sub: "", state: "online", stateLabel: "Private", meta: "", stats: [], facts: [] };
    const at = { kind: "bucket" as const, ref: "photos", x: 0, y: 0, added_at: 1 };
    const gone = applyLive([project([at])], [ev(1, "resource.placed", { ...at, deleted: true })], () => true);
    expect(withProvisioning(photos, gone.projects[0].resources[0])).toMatchObject({ state: "missing", stateLabel: "Deleted" });
    const again = applyLive(gone.projects, [ev(2, "resource.placed", at)], () => true);
    expect(withProvisioning(photos, again.projects[0].resources[0])).toBe(photos);
  });

  it("gives a renamed repository's card its new name in its place, and one card where both were", () => {
    const at = (ref: string, x: number, moved_at?: number) => ({ kind: "repo" as const, ref, x, y: 0, added_at: 1, moved_at });
    const renamed = ev(1, "resource.renamed", { kind: "repo", ref: "acme/site", to: "acme/web" });
    const cards = (was: ReturnType<typeof at>[]) => applyLive([project(was)], [renamed], () => true).projects[0].resources.map((r) => [r.ref, r.x, r.moved_at]);
    expect(cards([at("acme/site", 5, 10), at("acme/api", 9)])).toEqual([["acme/web", 5, undefined], ["acme/api", 9, undefined]]);
    expect(cards([at("acme/site", 5), at("acme/web", 7)])).toEqual([["acme/web", 5, undefined]]);
  });

  it("never moves a card back while this tab's own move of it is being written", () => {
    const at = project([{ kind: "redis", ref: "rdb_1", x: 300, y: 0, added_at: 1 }]);
    const a = applyLive([at], [ev(1, "resource.placed", { kind: "redis", ref: "rdb_1", x: 10, y: 0, added_at: 1 })], () => true, () => true);
    expect(a.projects[0].resources[0].x).toBe(300);
  });
});
