import { expect, it } from "vitest";
import type { WorkspaceEvent } from "./workspace-api";
import { before, eventLine, namesOf } from "./workspace-history";

const ev = (seq: number, kind: WorkspaceEvent["kind"], data: Record<string, unknown>): WorkspaceEvent => ({ seq, at: seq * 1000, kind, data: { actor: "usr_ada", ...data } });

/** Each change in who's on a project reads as one sentence naming who did it, a person gone too,
 *  and a page back is the events just before the oldest shown. */
it("says each membership change as a sentence, and pages back from the oldest", () => {
  const events = [
    ev(1, "member.added", { user: "usr_ada", handle: "ada", role: "owner", via: "created" }),
    ev(2, "invite.sent", { invite: "inv_1", email: "bob@example.com", role: "developer", environments: ["staging"] }),
    ev(3, "invite.accepted", { invite: "inv_1", user: "usr_bob", handle: "bob", role: "developer" }),
    ev(4, "member.added", { user: "usr_bob", handle: "bob", role: "developer", environments: ["staging"], via: "invite", actor: "usr_bob" }),
    ev(5, "member.role_changed", { user: "usr_bob", handle: "bob", from: { role: "developer", environments: ["staging"] }, to: { role: "admin", environments: null } }),
    ev(6, "member.removed", { user: "usr_bob", handle: "bob", role: "admin", reason: "left", actor: "usr_bob" }),
    ev(7, "group.role_set", { group: "grp_1", name: "eng", from: null, to: { role: "viewer", environments: null }, actor: "operator" }),
    ev(8, "group.role_removed", { group: "grp_1", name: null, role: "viewer", reason: "group_deleted" }),
    ev(9, "invite.revoked", { invite: "inv_2", role: "viewer", reason: "leaked", actor: "token:rlt_1" }),
    ev(11, "group.role_set", { group: "grp_2", name: "Acme", org: "org_1", from: null, to: { role: "viewer", environments: null } }),
    ev(12, "group.role_removed", { group: "grp_2", name: "Acme", org: "org_1", role: "viewer", reason: "removed" }),
    ev(13, "group.role_removed", { group: "grp_2", name: "Acme", org: "org_1", role: "viewer", reason: "org_removed", actor: "usr_gone" }),
    ev(10, "member.removed", { user: "usr_cy", handle: "cy", role: "viewer", reason: "removed", actor: "usr_gone" }),
  ];
  // Only ada is a member now; bob is named by his own events.
  const names = namesOf([{ user: "usr_ada", handle: "ada" }], events);
  expect(events.map((e) => eventLine(e, names))).toEqual([
    "ada made the project",
    "ada invited bob@example.com as developer in staging",
    null,
    "bob joined as developer in staging",
    "ada made bob admin (was developer in staging)",
    "bob left",
    "roll's operator gave the group eng viewer",
    "A group was deleted",
    "An invite was revoked: its link leaked",
    "ada shared it with everyone in Acme, as viewer",
    "ada stopped sharing it with Acme",
    "Acme took it out of its projects",
    "someone removed cy",
  ]);
  // Seqs are one per event: the 20 before seq 45 are 25–44, and the first page from 12 starts at 1.
  expect(before(45)).toBe(24);
  expect(before(12)).toBe(0);
});
