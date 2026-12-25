import { expect, it } from "vitest";
import type { ElevationPolicy, GroupRole } from "@/lib/workspace-api";
import type { Person } from "./people";
import { answerers, endOf, needs, without, yesesOf, type Ask } from "./role";

const policy = { approvals: 1, protected_approvals: 2 } as ElevationPolicy;
const envs = [{ slug: "staging", protected: false }, { slug: "production", protected: true }];
const one = (user: string, role: string, more: object = {}) => ({ user, handle: user, ways: [{ from: "direct", role, environments: null }], ...more }) as unknown as Person;

it("takes the stricter number wherever it isn't known to be unprotected", () => {
  expect([needs(policy, "staging", envs), needs(policy, "production", envs), needs(policy, undefined, envs), needs(policy, "old", envs), needs(policy, "staging", undefined)]).toEqual([1, 2, 2, 2, 2]);
});

it("names who can say yes, never the one who asks, and not somebody who can't sign in", () => {
  const people = [one("maya", "owner"), one("iris", "admin"), one("tom", "admin", { inactive: true }), one("lee", "developer"), one("jonas", "viewer", { ways: [{ from: "group", name: "On call", role: "viewer", environments: null }] })];
  const groups = [{ group: "grp_1", name: "On call" }] as GroupRole[];
  expect(answerers(["role:admin", "role:owner"], people, groups, "iris").people.map((p) => p.user)).toEqual(["maya"]);
  expect(answerers(["role:owner"], people, groups, "lee").people.map((p) => p.user)).toEqual(["maya"]);
  expect(answerers(["group:grp_1", "usr_9"], people, groups, "lee")).toMatchObject({ people: [{ user: "jonas" }], others: ["somebody outside the project"] });
});

it("says what a role in one environment doesn't reach", () => {
  const cards = [{ kind: "postgres", name: "main" }, { kind: "service", name: "api" }] as const;
  expect(without("admin", "production", cards)).toContain("main");
  expect(without("admin", undefined, cards)).not.toContain("main");
  expect(without("developer", undefined, cards)).toContain("main");
});

it("finds what somebody said yes to only while it runs, and never their own", () => {
  const ask = (id: string, a: object) => ({ id, user: "lee", handle: "lee", role: "admin", environment: "production", state: "active", until: Date.now() + 6e5, approved_by: ["tom"], ...a }) as Ask;
  const asks = [ask("a", {}), ask("b", { approved_by: ["tom", "iris"] }), ask("c", { until: Date.now() - 1 }), ask("d", { state: "pending" }), ask("e", { approved_by: ["iris"] }), ask("f", { user: "tom", approved_by: ["tom", "iris"] })];
  const yeses = yesesOf(asks, "tom", (u) => u, (e) => e);
  expect(yeses.map((y) => y.end)).toEqual(["/v1/access/elevations/a", "/v1/access/elevations/b"]);
  expect(yeses[1].says).toContain("iris said yes too");
  const one = yesesOf([ask("g", { role: null, thing: { product: "apps", resource: "svc_1", environment: "production", action: "deploy" } })], "tom", (u) => u, (e) => e);
  expect(one[0].says).toContain("Deploys one app in production until");
});

it("tells taking it back from a no, and an end by itself from one somebody made", () => {
  const ask = (a: object) => endOf({ user: "lee", ...a } as Ask, (u) => u);
  expect([ask({ state: "denied", decided_by: "lee" }), ask({ state: "denied", decided_by: "iris" }), ask({ state: "denied", decided_by: "roll" }), ask({ state: "expired", until: null }), ask({ state: "ended", ended_by: "roll" })]).toEqual(["lee took it back", "iris said no", "lee left the project", "Nobody answered in time", "It ended as lee left the project"]);
});
