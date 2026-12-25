import { expect, it } from "vitest";
import type { ProjectCan } from "@/lib/workspace-api";
import { canOf, type CardKind } from "./page";

const kinds: CardKind[] = ["bucket", "nosql", "postgres", "queue", "redis", "search", "secrets", "service", "stream"];
const looks = { protected: true, can: ["read" as const], ask: [] };
const works = { protected: false, can: ["read" as const, "write" as const, "reveal" as const], ask: [] };
/** A developer who doesn't have Production named. */
const said: ProjectCan = {
  project: { can: ["read"], ask: [], arrange: true, create: [] },
  resources: { secrets: { ...looks, ask: ["reveal"], environments: { production: looks, staging: works } }, "postgres:a": { ...looks, protected: null }, "repo:a/b": null },
  until: null,
  next: null,
};

it("offers a developer only what the server said, in the environment it said it for", () => {
  const can = canOf("secrets", "developer", said, "secrets");
  expect(can.in({ name: "production" })).toMatchObject({ change: false, contents: false });
  expect(can.in({ name: "staging" })).toMatchObject({ change: true, contents: true, manage: false });
  // One made since then, and none at all: what holds in every one of them.
  for (const e of [{ name: "made-since" }, undefined]) expect(can.in(e)).toMatchObject({ change: false, contents: false, ask: { change: false, contents: true } });
  expect(can.in({ name: "staging" }).in(undefined).change).toBe(false);
  expect(can.anywhere).toEqual({ change: true, contents: true, manage: false });
  expect(canOf("postgres", "developer", said, "postgres:a")).toMatchObject({ change: false, contents: false, anywhere: { change: false } });
  // Roll code decides about a repository, and its page asks it.
  expect(canOf("repo", "viewer", said, "repo:a/b").change).toBe(true);
});

it("offers nothing on a guess, until the server has said", () => {
  for (const kind of kinds) {
    const can = canOf(kind, "developer");
    for (const one of [can, can.anywhere, can.in(undefined), can.in({ name: "production" }), can.in({ name: "staging" })]) expect(one, kind).toMatchObject({ change: false, contents: false, manage: false });
    // Just added, so the answer doesn't know it yet.
    expect(canOf(kind, "developer", said, kind + ":new").in({ name: "staging" }).change, kind).toBe(false);
  }
  expect(canOf("service", "admin").in({ name: "production" })).toMatchObject({ change: true, contents: true, manage: true });
});
