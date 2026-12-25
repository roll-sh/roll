import { expect, it } from "vitest";
import { inContext, repoInScope } from "./org-scope";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

const project = (id: string, owner: string, refs: string[]): WorkspaceProject =>
  ({ id, owner, name: id, description: "", icon: null, created_at: 0, resources: refs.map((ref) => ({ kind: "redis", ref, x: 0, y: 0, added_at: 0 })) }) as WorkspaceProject;
const view = (ref: string) => [`redis:${ref}`, { kind: "redis", ref, name: ref } as ResourceView] as const;

/** An org's Home lists only the org's projects, resources and secrets; a person's own lists theirs,
 * what's on no project, and secrets of projects the workspace no longer knows (deleted ones). */
it("Home in a context reads that context's projects only", () => {
  const all = [project("prj_shop", "usr_grace", ["rdb_1"]), project("prj_team", "org_polish", ["rdb_2"])];
  const inventory = new Map([view("rdb_1"), view("rdb_2"), view("rdb_loose")]);

  const org = inContext(all, inventory, "org_polish");
  expect(org.projects.map((p) => p.id)).toEqual(["prj_team"]);
  expect([...org.inventory.keys()]).toEqual(["redis:rdb_2"]);
  expect(org.loose).toEqual([]);
  expect([org.shows("prj_team"), org.shows("prj_shop"), org.shows("prj_deleted")]).toEqual([true, false, false]);

  const mine = inContext(all, inventory, "personal");
  expect(mine.projects.map((p) => p.id)).toEqual(["prj_shop"]);
  expect([...mine.inventory.keys()]).toEqual(["redis:rdb_1", "redis:rdb_loose"]);
  expect(mine.loose.map((v) => v.ref)).toEqual(["rdb_loose"]);
  expect([mine.shows("prj_shop"), mine.shows("prj_team"), mine.shows("prj_deleted")]).toEqual([true, false, true]);
});

/** A branch of a project's resource (a preview's copy, and a copy of that copy) is counted, not
 *  listed as "Not in a project"; a branch of a stray is a stray too. */
it("keeps a project's branches out of the strays", () => {
  const all = [project("prj_shop", "usr_grace", ["rdb_1"])];
  const branch = (ref: string, parent: string) => [`redis:${ref}`, { kind: "redis", ref, name: ref, parent } as ResourceView] as const;
  const inventory = new Map([view("rdb_1"), branch("rdb_pv", "rdb_1"), branch("rdb_pv_old", "rdb_pv"), view("rdb_loose"), branch("rdb_loose_dev", "rdb_loose")]);
  const mine = inContext(all, inventory, "personal");
  expect(mine.loose.map((v) => v.ref)).toEqual(["rdb_loose", "rdb_loose_dev"]);
  expect(mine.branches).toBe(2);
});

it("counts what a project's app is built from as that project's, card or no card", () => {
  const all = [{ ...project("prj_shop", "usr_grace", []), resources: [{ kind: "service", ref: "svc_web", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject];
  const repo = (ref: string) => [`repo:${ref}`, { kind: "repo", ref, name: ref } as ResourceView] as const;
  const inventory = new Map([["service:svc_web", { kind: "service", ref: "svc_web", name: "web", builds: "grace/shop" } as ResourceView] as const, repo("grace/shop"), repo("grace/notes")]);
  expect(inContext(all, inventory, "personal").loose.map((v) => v.ref)).toEqual(["grace/notes"]);
});

it("lists every repository in the person's own view, and an org's alone in the org's", () => {
  const orgs = [{ id: "org_1", name: "acme" }];
  const list = (scope: "personal" | "org_1") => ["ana", "acme"].filter((owner) => repoInScope({ owner }, scope, orgs));
  expect([list("personal"), list("org_1")]).toEqual([["ana", "acme"], ["acme"]]);
});
