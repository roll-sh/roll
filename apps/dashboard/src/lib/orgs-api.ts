/**
 * Client for rolld's orgs (`crates/roll-workspace/src/orgs.rs`, docs/orgs.md): an org owns repos
 * and projects, has members with roles, and gives every member a base permission on what it
 * holds. Its name is a roll code owner's, in one namespace with people's handles. Change both
 * together.
 */

import { call } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";

/** An org role, weakest first: owners and admins are admins of everything the org holds. */
export const ORG_ROLES = ["member", "admin", "owner"] as const;
export type OrgRole = (typeof ORG_ROLES)[number];

/** What every member may do to the org's repos. */
export const BASE_REPO_PERMISSIONS = ["none", "read", "write", "admin"] as const;
export type BaseRepoPermission = (typeof BASE_REPO_PERMISSIONS)[number];

/** Every member's role on the org's projects. */
export const BASE_PROJECT_ROLES = ["none", "viewer", "developer", "admin"] as const;
export type BaseProjectRole = (typeof BASE_PROJECT_ROLES)[number];

export interface Org {
  /** `org_…`. */
  id: string;
  name: string;
  display_name: string;
  kind: "org";
  /** Its roll code owner (`own_…`); none when roll code doesn't run on this roll. */
  code_owner?: string | null;
  base_repo_permission: BaseRepoPermission;
  base_project_role: BaseProjectRole;
  /** Members' own machines (their agents' laptops and sandboxes) work on its repos, as far as each reaches them; off: only the org's own machines. Default (and absent) on. */
  member_machines?: boolean;
  created_by: string;
  created_at: number;
  /** Nothing is in it: when its name comes free (docs/orgs.md, "Names"). */
  name_free_at?: number;
  /** The caller's role (none: the operator, or one of roll's admins). */
  role?: OrgRole | null;
  members: number;
}

export interface OrgMember {
  org: string;
  user: string;
  handle: string;
  /** Only for the org's admins. */
  email?: string;
  role: OrgRole;
  added_by: string;
  added_at: number;
  /** Their account can't sign in now. */
  inactive?: boolean;
  /** Whether they show their membership on the org's page to everyone (their own choice; off at first). */
  public?: boolean;
  /** They're a member themselves (invited, or the org's maker), not only through `via`. */
  direct?: boolean;
  /** What makes them a member besides an invite, highest role first: a linked group (their identity provider keeps them in), or the org this one is affiliated with. */
  via?: OrgVia[];
}

/** What makes a person a member: a linked group, or the org this one is affiliated with. */
export interface OrgVia {
  group?: string;
  org?: string;
  name: string;
  role: OrgRole;
}

/** The roles a linked group gives: never owner (owners are people). */
export const ORG_GROUP_ROLES = ["member", "admin"] as const;
export type OrgGroupRole = (typeof ORG_GROUP_ROLES)[number];

/** A SCIM group linked to an org: everyone in it is a member with `role` (docs/orgs.md, "Groups from an identity provider"). */
export interface OrgGroup {
  org: string;
  group: string;
  name: string;
  /** `scim:<SSO connection>`. */
  source: string;
  role: OrgGroupRole;
  /** How many people are in the group. */
  members: number;
  added_by: string;
  added_at: number;
}

export interface OrgInvite {
  /** `oin_…`. */
  id: string;
  org: string;
  org_name: string;
  /** Invited by handle, or by email (one of the two). */
  handle?: string | null;
  email?: string | null;
  role: OrgRole;
  state: string;
  created_by: string;
  created_at: number;
  expires_at: number;
}

/** Who of the parent's people are in an org affiliated with it: nobody, its owners and admins, or everyone; each with the role they have there. */
export type AffiliateAccess = "none" | "admins" | "everyone";

/** What a link between two orgs does (docs/orgs.md, "Affiliated organisations"). */
export interface AffiliateTerms {
  /** Both pages say so, to everyone. */
  public: boolean;
  /** The parent pays for what the other uses, on its own plan. */
  pays: boolean;
  access: AffiliateAccess;
}

/** An org at the other end of a link. */
export interface Affiliation extends AffiliateTerms {
  org: string;
  name: string;
  display_name: string;
  members: number;
  /** The caller's role there, if they're in it. */
  role?: OrgRole | null;
  since: number;
}

/** What one org asks of the other: what it would turn on. An owner of the other says yes. */
export interface AffiliationAsk extends AffiliateTerms {
  /** `oaf_…`. */
  id: string;
  /** The other org. */
  org: string;
  name: string;
  display_name: string;
  /** What the other org is to this one. */
  as: AffiliateSide;
  /** This org asked. */
  sent: boolean;
  /** They're affiliated already: it asks for more. */
  linked: boolean;
  /** Who asked, by handle. */
  by?: string | null;
  created_at: number;
  expires_at: number;
}

export type AffiliateSide = "parent" | "child";

/** `GET /v1/orgs/{org}/affiliated`. One level: an org with a parent has none of its own. */
export interface Affiliated {
  parent: Affiliation | null;
  orgs: Affiliation[];
  /** Its owners and admins: what's asked, either way. */
  asks: AffiliationAsk[];
}

/** What `PATCH /v1/orgs/{org}` changes: the fields given. Renaming is an owner's; the old name redirects, and is kept for the org for 90 days. */
export type OrgPatch = Partial<Pick<Org, "name" | "display_name" | "base_repo_permission" | "base_project_role" | "member_machines">>;

/** The record that shows a well-known name's domain is the caller's, and whether it was there (docs/orgs.md, "Names"). */
export interface NameProof {
  name: string;
  domain: string;
  /** A TXT record. */
  dns: { name: string; value: string };
  proved: boolean;
}

/** An org's name: a roll code owner's (crates/code-control/src/names.rs), 1–39 of a-z, 0-9 and single hyphens. */
export const ORG_NAME = /^(?!.*--)[a-z0-9](?:[a-z0-9-]{0,37}[a-z0-9])?$/;

const org = (o: string) => `/v1/orgs/${encodeURIComponent(o)}`;

export const orgsApi = {
  /** The orgs the caller is in (every one for the operator). */
  list: () => call<Org[]>("GET", "/v1/orgs"),
  /** Anyone signed in makes one, and is its owner. 409 `taken` (an org's until lately too) or `kept_for` (`proveName`), 400 `invalid` (or reserved), 429 `too_fast`: five at once, then one a day. */
  create: (name: string, display_name?: string) => call<Org>("POST", "/v1/orgs", { name, display_name }),
  /** What proves a well-known name is theirs to take; asked again, it's looked for. A person's session's. */
  proveName: (name: string) => call<NameProof>("POST", `/v1/org-names/${encodeURIComponent(name)}/proof`),
  /** By name or id; an old name answers 301 to `/v1/orgs/{name}`, a stranger a 404. */
  get: (o: string) => call<Org>("GET", org(o)),
  update: (o: string, patch: OrgPatch) => call<Org>("PATCH", org(o), patch),
  /** An owner's, and only once it holds no repos and no projects (409 `not_empty`). */
  remove: (o: string) => call<null>("DELETE", org(o)),
  members: (o: string) => call<OrgMember[]>("GET", `${org(o)}/members`),
  /** Never more than the caller's own role; an org always keeps an owner (409 `last_owner`). */
  setRole: (o: string, user: string, role: OrgRole) => call<OrgMember>("PATCH", `${org(o)}/members/${encodeURIComponent(user)}`, { role }),
  removeMember: (o: string, user: string) => call<null>("DELETE", `${org(o)}/members/${encodeURIComponent(user)}`),
  leave: (o: string) => call<null>("DELETE", `${org(o)}/members/me`),
  /** Whether the caller's own membership shows on the org's page to everyone. */
  setPublic: (o: string, shown: boolean) => call<OrgMember>("PATCH", `${org(o)}/members/me`, { public: shown }),
  /** By handle or email; the link (with its token) is in the answer once. `mailed`: whether roll mailed it, only for an email (never said for a handle, nor by an older server). */
  invite: (o: string, who: { handle: string } | { email: string }, role: OrgRole) =>
    call<OrgInvite & { url: string; mailed?: boolean }>("POST", `${org(o)}/invites`, { ...who, role }),
  invites: (o: string) => call<OrgInvite[]>("GET", `${org(o)}/invites`),
  revokeInvite: (o: string, invite: string) => call<null>("DELETE", `${org(o)}/invites/${encodeURIComponent(invite)}`),
  /** A fresh link for a pending invite, mailed again: the old link stops working. In the answer once. */
  resendInvite: (o: string, invite: string) => call<OrgInvite & { url: string; mailed?: boolean }>("POST", `${org(o)}/invites/${encodeURIComponent(invite)}/resend`),
  /** The SCIM groups linked to the org (its owners and admins). */
  groups: (o: string) => call<OrgGroup[]>("GET", `${org(o)}/groups`),
  /** Link a SCIM group, or change its role: an owner's, and only a group they're in (roll's operator: any). Its people are members at once. */
  linkGroup: (o: string, group: string, role: OrgGroupRole) => call<OrgGroup>("PUT", `${org(o)}/groups/${encodeURIComponent(group)}`, { role }),
  /** Its people who aren't members another way leave the org; invited members stay as they were. */
  unlinkGroup: (o: string, group: string) => call<null>("DELETE", `${org(o)}/groups/${encodeURIComponent(group)}`),
  /** Takes a project that's shared with the org out of it (its owners and admins). */
  endShare: (o: string, project: string) => call<null>("DELETE", `${org(o)}/shared/${encodeURIComponent(project)}`),
  /** The org it's affiliated with, or the orgs affiliated with it: those the caller may know of. */
  affiliated: (o: string) => call<Affiliated>("GET", `${org(o)}/affiliated`),
  /** A new org affiliated with this one (its owners and admins). Refused as `create` is. */
  createAffiliated: (o: string, name: string, display_name: string, terms: AffiliateTerms) => call<Org>("POST", `${org(o)}/affiliated`, { name, display_name, ...terms }),
  /** Link two orgs, or change what their link does (its owners). What takes the other's yes comes back as `ask`. */
  affiliate: (o: string, other: string, change: Partial<AffiliateTerms> & { as?: AffiliateSide }) =>
    call<{ affiliation: Affiliation | null; ask: AffiliationAsk | null }>("PUT", `${org(o)}/affiliated/${encodeURIComponent(other)}`, change),
  /** Either side's owners. Nobody has to agree. */
  unaffiliate: (o: string, other: string) => call<null>("DELETE", `${org(o)}/affiliated/${encodeURIComponent(other)}`),
  acceptAffiliation: (o: string, ask: string) => call<Affiliated>("POST", `${org(o)}/affiliated/asks/${encodeURIComponent(ask)}/accept`),
  /** Decline one they were asked, or take back one they asked. */
  dropAffiliationAsk: (o: string, ask: string) => call<null>("DELETE", `${org(o)}/affiliated/asks/${encodeURIComponent(ask)}`),
  /** The signed-in person's own pending org invites (a session's, never a token's). */
  myInvites: () => call<OrgInvite[]>("GET", "/v1/org-invites"),
  /** `invite`: its id (`oin_…`) or the link's token (`?org_invite=`). */
  accept: (invite: string) => call<OrgMember>("POST", `/v1/org-invites/${encodeURIComponent(invite)}/accept`),
  decline: (invite: string) => call<null>("POST", `/v1/org-invites/${encodeURIComponent(invite)}/decline`),
  /** Moves a workspace project into the org (an admin of both). */
  transferProject: (project: string, o: string) => call<WorkspaceProject>("POST", `/v1/workspace/projects/${encodeURIComponent(project)}/transfer`, { org: o }),
  /** Moves an org's project out of it, to the person asking (an owner or admin of both), who owns it from then on. */
  takeProject: (project: string) => call<WorkspaceProject>("POST", `/v1/workspace/projects/${encodeURIComponent(project)}/transfer`, { to: "me" }),
};

/** Whether a caller with `me` (none: the operator) manages the org's members and settings. */
export function managesOrg(me: OrgRole | null | undefined): boolean {
  return me == null || me === "admin" || me === "owner";
}

/**
 * Whether a caller with `me` may change or remove a member who has `role`: the API takes both the
 * old and the new role to be covered by the caller's, so an admin never touches an owner.
 */
export function coversOrgRole(me: OrgRole | null | undefined, role: OrgRole): boolean {
  return managesOrg(me) && (me == null || ORG_ROLES.indexOf(role) <= ORG_ROLES.indexOf(me));
}

/** The org roles a caller with `me` may give: up to their own (all for the operator). */
export function grantableOrgRoles(me: OrgRole | null | undefined): OrgRole[] {
  if (!managesOrg(me)) return [];
  return ORG_ROLES.filter((r) => me == null || ORG_ROLES.indexOf(r) <= ORG_ROLES.indexOf(me));
}
