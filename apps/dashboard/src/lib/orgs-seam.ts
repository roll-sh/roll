/**
 * ─── SEAM: organisations (`feat/orgs`, docs/orgs.md) ───
 *
 * Everything the public owner pages and the account menu need to know about organisation
 * membership, in one module, answered from today's API until `feat/orgs` lands:
 *
 * - `yourOrgs`: the account menu's "Your organisations". Today: an admin sees every org
 *   (`GET /v1/code/owners`), anyone else none. Wire to the person's memberships.
 * - `orgPeople`: an org's People tab. Today: `null` (no members API), and the tab says so.
 *   Wire to the org's members with their roles.
 * - `canManageOwner`: who gets an owner's Settings tab. Today roll code's own rule (an admin,
 *   or the owner's own caller; `Code::manages` on the server). Wire to "org owner/admin".
 * - `isOwnerMember`: who gets an owner's Projects tab. Today the same as managing. Wire to
 *   "any member".
 * - `ORG_SETTINGS`: the org-only Settings sections (members and roles, base permissions,
 *   invitations) shown as "arrives with organisations" until `ORGS_WIRED`.
 *
 * Nothing else in the dashboard decides org membership; the server decides access either way.
 */

import type { CodeInfo, Owner } from "./code-api";
import { codeCall } from "./code-call";
import { getToken } from "./code-token";
import { isAdmin } from "./queue";
import { ROLL_API } from "./roll-api";

/** Flip once the functions below read `feat/orgs`' API. */
export const ORGS_WIRED = false;

export type OrgRole = "owner" | "admin" | "member";

export interface OrgPerson {
  name: string;
  display_name: string;
  role: OrgRole;
}

const { call } = codeCall(ROLL_API, getToken);

/** The organisations the viewer belongs to, for the account menu. */
export async function yourOrgs(info: CodeInfo | null): Promise<Owner[]> {
  if (!info || !isAdmin(info) || !info.auth.required) return [];
  const owners = await call<Owner[]>("GET", "/v1/code/owners").catch(() => [] as Owner[]);
  return owners.filter((o) => o.kind === "org");
}

/** An org's people with their roles; null while roll has no members API. */
export async function orgPeople(_org: string): Promise<OrgPerson[] | null> {
  return null;
}

/** Whether the viewer manages this owner: its profile, hosts, review apps, billing. */
export function canManageOwner(info: CodeInfo | null, owner: Pick<Owner, "name">): boolean {
  if (!info) return false;
  if (isAdmin(info)) return true;
  const c = info.auth.caller;
  return c.kind === "owner" && c.owner === owner.name;
}

/** Whether the viewer belongs to this owner (their projects are theirs to see). */
export function isOwnerMember(info: CodeInfo | null, owner: Pick<Owner, "name">): boolean {
  return canManageOwner(info, owner);
}

/** The org-only settings sections `feat/orgs` fills in. */
export const ORG_SETTINGS = [
  { id: "members", label: "Members and roles", about: "Who belongs to the organisation, and whether they're an owner, an admin or a member." },
  { id: "base", label: "Base permissions", about: "What every member can do in every repository, before a repository's own settings." },
  { id: "invites", label: "Invitations", about: "People invited to join, and the links that let them." },
] as const;
