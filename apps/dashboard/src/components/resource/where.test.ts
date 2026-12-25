import { expect, it } from "vitest";
import type { PlacedResource, ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import { openHref } from "./address";
import { whereIs } from "./where";

const on = (ref: string, home?: PlacedResource["home"], kind: ResourceKind = "redis"): PlacedResource => ({ kind, ref, x: 0, y: 0, added_at: 0, home });
const project = (id: string, ...resources: PlacedResource[]) => ({ id, resources }) as unknown as WorkspaceProject;
const seen = (...views: Partial<ResourceView>[]) => new Map(views.map((v) => [`${v.kind ?? "redis"}:${v.ref}`, { kind: "redis", name: v.ref, ...v } as ResourceView]));

it("goes to the canvas of the project it's at home in, else to one this person sees", () => {
  const projects = [project("prj_blog", on("rdb_1", "elsewhere")), project("prj_shop", on("rdb_1", "here"))];
  expect(whereIs("redis:rdb_1", projects, seen())).toEqual({ project: "prj_shop", card: "redis:rdb_1", branch: undefined });
  expect(whereIs("redis:rdb_1", projects.slice(0, 1), seen())?.project).toBe("prj_blog");
  // An app off every canvas is still its project's.
  expect(whereIs("service:svc_1", projects, seen({ kind: "service", ref: "svc_1", project: "prj_shop" }))).toMatchObject({ project: "prj_shop", card: "service:svc_1" });
});

it("opens a branch inside what it was made from", () => {
  const all = seen({ ref: "rdb_1" }, { ref: "rdb_2", parent: "rdb_1" }, { ref: "rdb_3", parent: "rdb_2" });
  expect(whereIs("redis:rdb_3", [project("prj_shop", on("rdb_1", "here"))], all)).toEqual({ project: "prj_shop", card: "redis:rdb_1", branch: "rdb_3" });
  expect(whereIs("redis:rdb_3", [], all)).toMatchObject({ card: "redis:rdb_1", view: { ref: "rdb_1" }, branch: "rdb_3" });
});

it("tells nobody whether it was never there or isn't theirs", () => {
  expect(whereIs("redis:rdb_9", [project("prj_shop", on("rdb_1"))], seen({ ref: "rdb_1" }))).toBeUndefined();
});

it("keeps a repository's address readable and everything else in one piece", () => {
  expect(openHref("repo:acme/shop", { place: "settings" })).toBe("/dashboard/open/repo/acme/shop?place=settings");
  expect(openHref("queue:/", {})).toBe("/dashboard/open/queue/%2F");
});
