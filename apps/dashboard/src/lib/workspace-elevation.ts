/**
 * Time-boxed elevation in the Members tab (docs/members-v1-1.md, "Dashboard and CLI"): what a
 * member may ask for under the project's policy, how an elevation reads, and the request sheet's
 * values from a `roll access request` link. rolld decides anyway; this only hides what would be
 * refused.
 */

import type { Elevation, ElevationAsk, ElevationRole } from "./access-api";
import { ELEVATION_LENGTHS, type ElevationPolicy, type Role } from "./workspace-api";

/** Who an elevation reaches (D19): said on the request sheet and the approval card. */
export const ELEVATION_REACH = "Your sessions and roll login use it; your other tokens don't.";

/** The same, as an approver reads it. */
export const ELEVATION_REACH_APPROVER = "Only their sessions and roll login use it; their other tokens don't.";

type Length = ElevationAsk["for"];

const ROLE_RANK: Record<Role, number> = { viewer: 0, developer: 1, admin: 2, owner: 3 };

/**
 * What `me` (their standing role; none: the operator or an admin account) may ask for under
 * `policy`: the roles above their own that it allows, and the lengths up to its longest. Nothing
 * when it's off, or when they already hold what it gives.
 */
export function elevationChoices(policy: ElevationPolicy | null, me: Role | undefined): { roles: ElevationRole[]; lengths: Length[] } {
  if (!policy?.enabled || me === undefined) return { roles: [], lengths: [] };
  const roles = policy.roles.filter((r) => ROLE_RANK[r] > ROLE_RANK[me] || (r === "developer" && me === "developer"));
  const max = ELEVATION_LENGTHS.indexOf(policy.max_for);
  return { roles, lengths: roles.length ? ELEVATION_LENGTHS.slice(0, max + 1) : [] };
}

/** What approving would let them do, said on the sheet. */
export function elevationReach(role: ElevationRole, environment: string | undefined, length: Length): string {
  const where = environment ? `${environment}'s` : "every environment's";
  const what = role === "admin" ? `reveal, change and manage ${where} secrets` : `reveal and change ${where} secrets`;
  return `${what} for ${LENGTH_WORDS[length]}`;
}

const LENGTH_WORDS: Record<Length, string> = { "15m": "15 minutes", "1h": "1 hour", "4h": "4 hours", "8h": "8 hours", "1d": "a day" };

/** "admin on acme (production) until 14:00", for the header and the Members tab. */
export function describeElevation(e: Pick<Elevation, "role" | "environment" | "until">, project: string, at: (ms: number) => string = clock): string {
  const env = e.environment ? ` (${e.environment})` : "";
  return `${e.role} on ${project}${env}${e.until ? ` until ${at(e.until)}` : ""}`;
}

const clock = (ms: number) => new Date(ms).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });

/**
 * The request sheet's values from a link (`roll access request`: `?elevate=admin&env=…&for=1h&
 * reason=…`), kept to what the policy allows. `null`: the link asks for nothing.
 */
export function askFromLink(search: string, choices: { roles: ElevationRole[]; lengths: Length[] }): { role: ElevationRole; environment: string; for: Length; reason: string } | null {
  const q = new URLSearchParams(search);
  const role = q.get("elevate");
  if (role === null) return null;
  const length = q.get("for") as Length | null;
  return {
    role: choices.roles.includes(role as ElevationRole) ? (role as ElevationRole) : (choices.roles[0] ?? "developer"),
    environment: (q.get("env") ?? "").slice(0, 100),
    for: length && choices.lengths.includes(length) ? length : (choices.lengths.at(-1) ?? "1h"),
    reason: (q.get("reason") ?? "").slice(0, 500),
  };
}

/**
 * What a confirm link (`access_request`'s and `roll access elevations`' `confirm_url`:
 * `?confirm=apr_…`) opens, once the person's elevations on the project have loaded: that
 * unconfirmed ask's Confirm, or one quiet line when it isn't theirs to confirm here any more
 * (confirmed, lapsed after 15 minutes, withdrawn, or someone else's). `null`: the link names none.
 */
export function confirmFromLink(search: string, list: Pick<Elevation, "id" | "state">[]): { confirm: string } | { note: string } | null {
  const id = new URLSearchParams(search).get("confirm");
  if (!id) return null;
  const e = list.find((x) => x.id === id);
  if (e?.state === "unconfirmed") return { confirm: e.id };
  if (e?.state === "pending" || e?.state === "active") return { note: `That request is confirmed already: it's ${e.state === "pending" ? "waiting for its approvers" : "active"}.` };
  return { note: "That request isn't waiting for you to confirm: it may have lapsed (after 15 minutes), been withdrawn, or not be yours." };
}

/** Approvals still needed, over every gate ("2 more approvals"). */
export function approvalsNeeded(e: Pick<Elevation, "gates">): number {
  return e.gates.reduce((n, g) => n + Math.max(0, g.approvals - g.approved), 0);
}
