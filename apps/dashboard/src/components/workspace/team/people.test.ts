import { expect, it } from "vitest";
import type { GroupRole, Member } from "@/lib/workspace-api";
import type { OrgMember } from "@/lib/orgs-api";
import { goesWith, peopleOf } from "./people";

const member = (user: string, role: Member["role"], environments: string[] | null = null): Member => ({ project: "prj_1", user, handle: user, role, environments, added_by: "a", added_at: 0 });
const group = (name: string, role: GroupRole["role"]): GroupRole => ({ project: "prj_1", group: "grp_" + name, name, source: "roll", role, environments: null, members: 1, added_by: "a", added_at: 0 });
const inOrg = (user: string, role: OrgMember["role"]): OrgMember => ({ org: "org_1", user, handle: user, role, added_by: "a", added_at: 0 });

it("lists everybody who is in, once, with every way they got in and the strongest first", () => {
  const people = peopleOf({
    members: [member("lena", "developer"), member("jonas", "viewer")],
    groups: [{ group: group("ops", "admin"), people: [{ user: "jonas", handle: "jonas" }, { user: "sam", handle: "sam" }] }],
    org: { name: "Acme", base: "viewer", people: [inOrg("maya", "owner"), inOrg("lena", "member")] },
  });
  expect(people.map((p) => [p.user, p.ways.map((w) => `${w.role} ${w.name ?? w.from}`)])).toEqual([
    ["maya", ["owner Acme"]],
    ["jonas", ["admin ops", "viewer direct"]],
    ["sam", ["admin ops"]],
    ["lena", ["developer direct", "viewer Acme"]],
  ]);
});

it("leaves out the organisation's members where it gives them nothing here", () => {
  expect(peopleOf({ members: [], groups: [], org: { name: "Acme", base: "none", people: [inOrg("maya", "admin"), inOrg("lena", "member")] } }).map((p) => p.user)).toEqual(["maya"]);
});

it("says who is out when a group goes: only those with no other way in", () => {
  const who = (...users: string[]) => users.map((user) => ({ user, handle: user }));
  const people = peopleOf({ members: [member("jonas", "viewer")], groups: [{ group: group("ops", "admin"), people: who("jonas", "sam", "kim") }, { group: group("support", "viewer"), people: who("kim") }] });
  const { out, stay } = goesWith("grp_ops", people);
  expect([out.map((p) => p.user), stay.map((p) => p.user)]).toEqual([["sam"], ["jonas", "kim"]]);
});
