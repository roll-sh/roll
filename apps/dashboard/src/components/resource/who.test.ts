import { expect, it } from "vitest";
import type { Person } from "@/components/workspace/team/people";
import type { Reach, ReachLine } from "@/lib/access-api";
import type { Role } from "@/lib/workspace-api";
import { whoOf } from "./who";

const person = (user: string, role: Role): Person => ({ user, handle: user, ways: [{ from: "direct", role, environments: null }] });
const people = [person("maya", "owner"), person("lee", "developer"), { ...person("tom", "admin"), inactive: true }];
const line = (user: string, role: string): ReachLine => ({ kind: "person", id: user, name: "", user, handle: user, outcome: "allow", role: { project: "prj_shop", role } });
const reach = (seen: Reach["seen"], lines: ReachLine[], more: Partial<Reach> = {}): Reach => ({ product: "apps", resource: "a", action: "write", lines, total: lines.length, next: null, seen, ...more });
const who = (r: Reach) => {
  const { may, not, hidden } = whoOf({ people, reach: r, project: "prj_shop", sure: (role) => role === "owner" || role === "admin" });
  return [may.map((p) => p.handle).join(), not.join(), hidden];
};

it("says a developer may where rolld says so, and never that somebody can't on a guess", () => {
  expect(who(reach("project", [line("maya", "owner"), line("lee", "developer")]))).toEqual(["maya,lee", "", false]);
  expect(who(reach("project", [line("maya", "owner")]))).toEqual(["maya", "lee", false]);
  // Only one's own line: lee may be able to.
  expect(who(reach("own", [line("maya", "owner")]))).toEqual(["maya", "", true]);
  // More of them on the next page.
  expect(who(reach("project", [line("maya", "owner")], { next: "x" }))).toEqual(["maya", "", true]);
  // One of roll's own people isn't listed to a project's admin, and still can.
  expect(who(reach("project", []))).toEqual(["maya", "lee", false]);
  expect(who(reach("project", [], { never: { index: 0, text: "", entry: {} as never } }))).toEqual(["", "maya,lee", false]);
});
