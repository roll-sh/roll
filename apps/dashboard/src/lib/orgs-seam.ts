/**
 * Organisations on the public owner pages and the account menu (docs/orgs.md), in one module:
 *
 * - `yourOrgs`: the account menu's "Your organisations": the person's memberships.
 * - `useOwnerOrg`: the org behind an owner page, as the viewer sees it (their role in it, or none
 *   for a stranger, whom the API answers 404).
 * - `canManageOwner`: who gets an owner's Settings tab: roll code's own rule (an admin, or the
 *   owner's own caller) plus an org's owners and admins.
 * - `isOwnerMember`: who gets an owner's Projects and People tabs: any member.
 *
 * Nothing else in the dashboard decides org membership for these pages; the server decides access
 * either way, so this only chooses what to show.
 */

import { useEffect, useState } from "react";
import type { CodeInfo, Owner } from "./code-api";
import { orgsApi, type Org, type OrgMember, type OrgRole } from "./orgs-api";
import { isAdmin } from "./code-perms";

export type { OrgRole };

/** Whether the viewer is someone the orgs API answers: a person's session, or the operator. */
type Asker = { user: unknown; admin: boolean } | null;
const asks = (v: Asker) => !!v && (v.user != null || v.admin);

/** The organisations the viewer belongs to, for the account menu. */
export async function yourOrgs(viewer: Asker): Promise<Org[]> {
  if (!asks(viewer)) return [];
  const list = await orgsApi.list();
  return [...list].sort((a, b) => a.name.localeCompare(b.name));
}

/** An org's people with their roles, owners first. */
export async function orgPeople(org: string): Promise<OrgMember[]> {
  const rank = (r: OrgRole) => ["owner", "admin", "member"].indexOf(r);
  return (await orgsApi.members(org)).sort((a, b) => rank(a.role) - rank(b.role) || a.handle.localeCompare(b.handle));
}

/**
 * The org behind owner `owner` as this viewer sees it: `undefined` while asking, `null` for a
 * person's page, a stranger, or someone the API can't answer (a saved roll code token).
 */
export function useOwnerOrg(owner: Pick<Owner, "name" | "kind">, viewer: Asker): Org | null | undefined {
  const [org, setOrg] = useState<{ for: string; org: Org | null } | null>(null);
  const key = owner.kind === "org" && asks(viewer) ? owner.name : null;
  useEffect(() => {
    if (!key) return;
    let alive = true;
    orgsApi.get(key).then(
      (o) => alive && setOrg({ for: key, org: o }),
      () => alive && setOrg({ for: key, org: null }),
    );
    return () => {
      alive = false;
    };
  }, [key]);
  if (!key) return null;
  return org?.for === key ? org.org : undefined;
}

/** Whether the viewer manages this owner: its profile, members, hosts, review apps, billing. */
export function canManageOwner(info: CodeInfo | null, owner: Pick<Owner, "name">, org?: Org | null): boolean {
  if (org && (org.role == null || org.role === "owner" || org.role === "admin")) return true;
  if (!info) return false;
  if (isAdmin(info)) return true;
  const c = info.auth.caller;
  return c.kind === "owner" && (c.owner === owner.name || !!c.orgs?.[owner.name]?.manages);
}

/** Whether the viewer belongs to this owner (its projects and people are theirs to see). */
export function isOwnerMember(info: CodeInfo | null, owner: Pick<Owner, "name">, org?: Org | null): boolean {
  return !!org || !!info?.auth.caller.orgs?.[owner.name] || canManageOwner(info, owner, org);
}
