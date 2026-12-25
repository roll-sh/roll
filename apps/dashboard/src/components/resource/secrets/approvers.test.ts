import { expect, it } from "vitest";
import { peopleOf, type Sources } from "@/components/workspace/team/people";
import type { Member, Role } from "@/lib/workspace-api";
import { approversOf, mostYes } from "./approvers";

const member = (handle: string, role: Role, environments: string[] | null = null) => ({ user: `usr_${handle}`, handle, role, environments, inactive: false }) as unknown as Member;
const people = (members: Member[], more: Partial<Sources> = {}) => peopleOf({ members, groups: [], ...more });
const names = (of: ReturnType<typeof people>, env: string, named?: string[]) => approversOf(of, env, named).map((p) => p.handle);

it("counts who can approve as the server does: admins there, and of them whoever the rule names", () => {
  const all = people([member("maya", "owner"), member("iris", "admin", ["staging"]), member("ada", "admin"), member("lee", "developer")], {
    groups: [{ group: { group: "grp_1", name: "Security", role: "admin", environments: null } as Sources["groups"][number]["group"], people: [{ user: "usr_tom", handle: "tom" }] }],
  });
  expect(names(all, "production")).toEqual(["maya", "ada", "tom"]);
  expect(names(all, "staging")).toEqual(["maya", "ada", "iris", "tom"]);
  expect(names(all, "production", ["role:owner"])).toEqual(["maya"]);
  expect(names(all, "production", ["group:grp_1", "usr_lee"])).toEqual(["tom"]);
});

it("knows how many approvals a change can get, since nobody approves their own", () => {
  expect(mostYes(people([member("maya", "owner")]), "production")).toBe(0);
  // A developer sees nothing of it once it's protected, unless it's one of their own environments.
  expect(mostYes(people([member("maya", "owner"), member("lee", "developer")]), "production")).toBe(0);
  expect(mostYes(people([member("maya", "owner"), member("lee", "developer", ["production"])]), "production")).toBe(1);
  expect(mostYes(people([member("maya", "owner"), member("ada", "admin")]), "production")).toBe(1);
  expect(mostYes(people([member("maya", "owner"), member("ada", "admin")]), "production", ["usr_ada"])).toBe(1);
});
