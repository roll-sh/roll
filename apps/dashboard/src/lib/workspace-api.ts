/**
 * Client for rolld's workspace API (`crates/roll-workspace`, docs/workspace.md): projects that
 * group the products' resources, and where each one sits on its project's canvas. Change both
 * together.
 */

import type { IdentityColor } from "./agents-api";
import { call } from "./roll-api";

export const RESOURCE_KINDS = ["postgres", "redis", "stream", "bucket", "nosql", "search", "queue", "tasks", "repo", "service", "mcp_upstream"] as const;
export type ResourceKind = (typeof RESOURCE_KINDS)[number];

export interface PlacedResource {
  kind: ResourceKind;
  /** The product's own id: a Postgres project id, a Redis or NoSQL db id, a stream id, a bucket name, `owner/name`, a service id (`svc_…`), an upstream MCP server's id (`mcpu_…`). */
  ref: string;
  x: number;
  y: number;
  added_at: number;
  /** While its product is still making it, or gave up (docs/workspace.md, "Provisioning"); absent once ready. */
  provisioning?: Provisioning;
}

/** A resource being made: a repo importing, a service's first deploy (docs/workspace.md, "Provisioning"). */
export interface Provisioning {
  state: "creating" | "failed";
  /** Why it failed, in its product's words. */
  error?: string;
  at: number;
}

/** How a project shows itself (docs/workspace.md, "Shapes"); colours are the identity colours. */
export type WorkspaceIcon = { color?: IdentityColor } & (
  | { kind: "monogram"; text?: string }
  | { kind: "emoji"; emoji: string }
  /** A PNG, JPEG or WebP `data:` URL (never SVG), at most 200 KiB. */
  | { kind: "image"; url: string }
);

export interface WorkspaceProject {
  id: string;
  /** Its namespace: the person who made it (`usr_…`), an org (`org_…`), or empty for the operator's. */
  owner?: string;
  /** The org it's in, by name: absent for a person's or the operator's. */
  org?: { id: string; name: string; display_name: string };
  name: string;
  description: string;
  icon: WorkspaceIcon | null;
  created_at: number;
  /** The caller's role in it, when they're a member (none: the operator, or an admin). */
  role?: Role;
  resources: PlacedResource[];
}

/** The built-in roles (docs/members.md), weakest first. */
export const ROLES = ["viewer", "developer", "admin", "owner"] as const;
export type Role = (typeof ROLES)[number];

export interface Member {
  project: string;
  user: string;
  handle: string;
  /** Only for the project's admins and owners. */
  email?: string;
  role: Role;
  /** A developer's environments, where the role applies in full (null: every unprotected one). */
  environments: string[] | null;
  added_by: string;
  added_at: number;
  /** Their account can't sign in now. */
  inactive?: boolean;
}

export interface Invite {
  id: string;
  project: string;
  project_name: string;
  email: string;
  role: Role;
  environments: string[] | null;
  state: "pending" | "waiting_admin" | "used" | "revoked";
  created_by: string;
  created_at: number;
  expires_at: number;
}

/** A set of people that holds roles on projects (docs/members-v1-1.md). */
export interface Group {
  id: string;
  name: string;
  description: string;
  /** `roll`, or `scim:<SSO connection>`: only its identity provider changes its name and members. */
  source: string;
  external_id?: string;
  /** How many people are in it. */
  members: number;
  created_by: string;
  created_at: number;
  /** The signed-in person is in it (only in a person's list): only then may they give it a role. */
  yours?: boolean;
}

/** The roles a group can hold: never owner (owners are people). */
export const GROUP_ROLES = ["viewer", "developer", "admin"] as const;
export type GroupRoleName = (typeof GROUP_ROLES)[number];

/** The lengths an elevation may be asked for (docs/members-v1-1.md). */
export const ELEVATION_LENGTHS = ["15m", "1h", "4h", "8h", "1d"] as const;

/** A project's time-boxed elevation policy (docs/workspace.md, "Groups"). */
export interface ElevationPolicy {
  enabled: boolean;
  approvals: number;
  protected_approvals: number;
  /** `role:admin`, `role:owner`, `group:grp_…` or `usr_…`. */
  approvers: string[];
  max_for: (typeof ELEVATION_LENGTHS)[number];
  roles: ("developer" | "admin")[];
}

/** A group's role on one project. */
export interface GroupRole {
  project: string;
  group: string;
  name: string;
  source: string;
  role: GroupRoleName;
  environments: string[] | null;
  /** How many people it reaches. */
  members: number;
  added_by: string;
  added_at: number;
}

/** What a project's events feed holds (docs/workspace.md, "Events"). */
export const WORKSPACE_EVENT_KINDS = [
  "member.added",
  "member.removed",
  "member.role_changed",
  "member.deactivated",
  "group.role_set",
  "group.role_removed",
  "invite.sent",
  "invite.accepted",
  "invite.revoked",
  "project.created",
  "project.updated",
  "project.deleted",
  "project.restored",
  "resource.placed",
  "resource.removed",
  "resource.state",
  "resource.changed",
] as const;
export type WorkspaceEventKind = (typeof WORKSPACE_EVENT_KINDS)[number];

/** Who holds a role on a project: the members page's history reads only these. */
export const MEMBER_EVENT_FAMILIES = ["member.*", "group.*", "invite.*"];

export interface WorkspaceEvent {
  seq: number;
  at: number;
  kind: WorkspaceEventKind;
  /** Ids, handles, group names, roles and reasons, with `actor`; an invite's `email` only for the project's admins. */
  data: Record<string, unknown> & { actor: string };
}

export interface WorkspaceEventPage {
  events: WorkspaceEvent[];
  /** The cursor for the next call (`after`). */
  next: number;
}

/**
 * One event of the live feed (docs/workspace.md, "The live feed"): a project's event with its
 * place in one sequence across every project the caller sees. `data` by kind:
 * `resource.placed` {kind, ref, x, y, added_at, moved, provisioning}, `resource.removed` {kind, ref,
 * reason: removed | moved | deleted}, `resource.state` {kind, ref, state: creating | ready |
 * failed, error}, `resource.changed` {kind, ref, part, id, state, …: read its product again},
 * `project.*` {name, …}; the members' kinds as in {@link WorkspaceEvent}.
 */
export interface LiveEvent {
  /** Where a follower resumes after it: opaque, the server's own. */
  cursor: string;
  project: string;
  at: number;
  kind: WorkspaceEventKind;
  data: Record<string, unknown> & { actor: string };
}

export interface LivePage {
  events: LiveEvent[];
  /** Opaque; a cursor the feed can't follow any more is a 410 `{code: "resync", next}`. */
  next: string;
}

/** The live feed's route: a page as JSON, or every event as it's stamped with `Accept: text/event-stream` (`id:` is the cursor; `?after=` or `Last-Event-ID` resumes; `event: reset` with the head when it can't). */
export const LIVE_FEED = "/v1/workspace/feed";

/**
 * A person's shortcut to something in one of their orgs (docs/workspace.md, "Shortcuts"): the org
 * itself (`kind` `org`: all its projects, new ones too), a project (`ref` its id) or a resource on
 * one of the org's projects. Read back
 * only while they reach it, with the org it lives in now.
 */
export interface Shortcut {
  kind: "org" | "project" | ResourceKind;
  ref: string;
  /** The project it is, or the one the resource is on; null for an org. */
  project: string | null;
  org: { id: string; name: string; display_name: string };
  added_at: number;
}

export interface RoleRules {
  roles: { role: Role; rules: unknown[] }[];
  products: string[];
  developer_default: "unprotected" | "all" | "none";
}

const project = (id: string) => `/v1/workspace/projects/${encodeURIComponent(id)}`;
const resource = (id: string, kind: ResourceKind, ref: string) =>
  `${project(id)}/resources/${kind}/${encodeURIComponent(ref)}`;

export const workspaceApi = {
  projects: () => call<WorkspaceProject[]>("GET", "/v1/workspace/projects"),
  project: (id: string) => call<WorkspaceProject>("GET", project(id)),
  /** The live feed after a cursor, as a page; `latest` answers no events and the head's cursor. */
  feed: (q: { after?: string; limit?: number; latest?: boolean } = {}) => {
    const p = new URLSearchParams();
    if (q.latest) p.set("latest", "1");
    if (q.after !== undefined) p.set("after", q.after);
    if (q.limit !== undefined) p.set("limit", String(q.limit));
    const qs = p.toString();
    return call<LivePage>("GET", `${LIVE_FEED}${qs ? `?${qs}` : ""}`);
  },
  /** `org` (a name or `org_…`) makes it the org's (docs/orgs.md): an admin of the org's. */
  create: (name: string, look: { description?: string; icon?: WorkspaceIcon | null; org?: string } = {}) =>
    call<WorkspaceProject>("POST", "/v1/workspace/projects", { name, ...look }),
  /** Changes the fields given; `icon: null` goes back to the default. */
  update: (id: string, patch: { name?: string; description?: string; icon?: WorkspaceIcon | null }) =>
    call<WorkspaceProject>("PATCH", project(id), patch),
  /** `confirm` repeats the project's name: roll secrets refuses (409 `project_holds_secrets`) without it while the project holds secrets. */
  remove: (id: string, confirm?: string) => call<null>("DELETE", confirm ? `${project(id)}?confirm=${encodeURIComponent(confirm)}` : project(id)),
  /** Adds the resource, moves it on the canvas, or takes it from another project. */
  place: (id: string, kind: ResourceKind, ref: string, x: number, y: number) =>
    call<PlacedResource>("PUT", resource(id, kind, ref), { x, y }),
  /** Takes the resource out of the project; the resource itself stays. */
  unplace: (id: string, kind: ResourceKind, ref: string) => call<null>("DELETE", resource(id, kind, ref)),
  members: (id: string) => call<Member[]>("GET", `${project(id)}/members`),
  /** The link (with its token) is in the answer once. */
  invite: (id: string, email: string, role: Role, environments: string[] | null) =>
    call<Invite & { url: string }>("POST", `${project(id)}/invites`, { email, role, environments }),
  invites: (id: string) => call<Invite[]>("GET", `${project(id)}/invites`),
  revokeInvite: (id: string, invite: string) => call<null>("DELETE", `${project(id)}/invites/${encodeURIComponent(invite)}`),
  setRole: (id: string, user: string, role: Role, environments: string[] | null) =>
    call<Member>("PATCH", `${project(id)}/members/${encodeURIComponent(user)}`, { role, environments }),
  removeMember: (id: string, user: string) => call<null>("DELETE", `${project(id)}/members/${encodeURIComponent(user)}`),
  leave: (id: string) => call<null>("DELETE", `${project(id)}/members/me`),
  roles: () => call<RoleRules>("GET", "/v1/workspace/roles"),
  /** The project's events after a cursor; `latest` answers no events and the head's cursor. */
  events: (id: string, q: { after?: number; limit?: number; kinds?: string[]; latest?: boolean } = {}) => {
    const p = new URLSearchParams();
    if (q.latest) p.set("latest", "1");
    if (q.after !== undefined) p.set("after", String(q.after));
    if (q.limit !== undefined) p.set("limit", String(q.limit));
    if (q.kinds?.length) p.set("kinds", q.kinds.join(","));
    const qs = p.toString();
    return call<WorkspaceEventPage>("GET", `${project(id)}/events${qs ? `?${qs}` : ""}`);
  },
  /** The groups with a role on the project. */
  projectGroups: (id: string) => call<GroupRole[]>("GET", `${project(id)}/groups`),
  /** Gives the group a role here, or changes the one it has. */
  setGroupRole: (id: string, group: string, role: GroupRoleName, environments: string[] | null) =>
    call<GroupRole>("PUT", `${project(id)}/groups/${encodeURIComponent(group)}`, { role, environments }),
  removeGroupRole: (id: string, group: string) => call<null>("DELETE", `${project(id)}/groups/${encodeURIComponent(group)}`),
  /** Whether the project's members may ask for time-boxed elevation, who approves, and how long. */
  elevationPolicy: (id: string) => call<ElevationPolicy>("GET", `${project(id)}/elevation-policy`),
  setElevationPolicy: (id: string, policy: ElevationPolicy) => call<ElevationPolicy>("PUT", `${project(id)}/elevation-policy`, policy),
  /** Every group for the operator; a person's own, and those with a role on a project they manage. */
  groups: () => call<Group[]>("GET", "/v1/workspace/groups"),
  /** The signed-in person's own pending invites. */
  myInvites: () => call<Invite[]>("GET", "/v1/workspace/invites"),
  accept: (token: string) => call<Member>("POST", `/v1/workspace/invites/${encodeURIComponent(token)}/accept`),
  /** The signed-in person's shortcuts to what's in their orgs, newest first. */
  shortcuts: () => call<Shortcut[]>("GET", "/v1/workspace/shortcuts"),
  pin: (kind: Shortcut["kind"], ref: string) => call<Shortcut>("PUT", `/v1/workspace/shortcuts/${kind}/${encodeURIComponent(ref)}`),
  unpin: (kind: Shortcut["kind"], ref: string) => call<null>("DELETE", `/v1/workspace/shortcuts/${kind}/${encodeURIComponent(ref)}`),
  decline: (token: string) => call<null>("POST", `/v1/workspace/invites/${encodeURIComponent(token)}/decline`),
};

/** The workspace rule for project names (crates/roll-workspace). */
export const PROJECT_NAME = /^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/;

export const DESCRIPTION_MAX = 280;
export const ICON_IMAGE_MAX = 200 * 1024;
