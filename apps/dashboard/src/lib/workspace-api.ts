/**
 * Client for rolld's workspace API (`crates/roll-workspace`, docs/workspace.md): projects that
 * group the products' resources, and where each one sits on its project's canvas. Change both
 * together.
 */

import type { IdentityColor } from "./agents-api";
import type { Action } from "./access-api";
import { call, callQuiet } from "./roll-api";

export const RESOURCE_KINDS = ["postgres", "redis", "sqlite", "mysql", "stream", "bucket", "nosql", "search", "queue", "tasks", "repo", "service", "mcp_upstream", "ci"] as const;
export type ResourceKind = (typeof RESOURCE_KINDS)[number];

export interface PlacedResource {
  kind: ResourceKind;
  /** The product's own id: a Postgres project id, a Redis, SQLite, MySQL or NoSQL db id, a stream id, a bucket name, `owner/name`, a service id (`svc_…`), an upstream MCP server's id (`mcpu_…`), a repository's name on GitHub for its CI. */
  ref: string;
  x: number;
  y: number;
  added_at: number;
  /**
   * Which project it belongs to (docs/workspace.md, "Where a card's resource belongs"). `elsewhere` only where the
   * caller sees that project, `nowhere` only to roll's admins: for anybody else both are left out, and look the same.
   */
  home?: "here" | "elsewhere" | "nowhere";
  /** Another project's canvas has it too: `true` when the caller sees that one, `false` only to roll's admins, who see them all. */
  shared?: boolean;
  /** It belongs to another project, which shared it with this one (docs/workspace.md, "Sharing one thing"). */
  shared_from?: SharedFrom;
  /** The projects it's shared with, for whoever manages this one. */
  shared_to?: SharedTo[];
  /** While its product is still making it, or gave up (docs/workspace.md, "Provisioning"); absent once ready. */
  provisioning?: Provisioning;
  /** Since when its repository is another owner's. */
  moved_at?: number;
  /** Its bucket was deleted. */
  deleted?: boolean;
}

/** `view`: they see it. `use`: they read and write it too, by their role in their own project. */
export type ShareAccess = "view" | "use";
type NamedOrg = { id: string; name: string; display_name: string };
/** `by`: who shared it, by handle. */
export interface SharedFrom {
  org?: NamedOrg;
  access: ShareAccess;
  by?: string;
}
export interface SharedTo extends SharedFrom {
  project: string;
  name: string;
  at: number;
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

/** An org a project is shared with, and what its people may do there. */
export interface SharedWith {
  id: string;
  name: string;
  display_name: string;
  role: GroupRoleName;
  /** Who shared it, by handle. */
  by?: string;
}

export interface WorkspaceProject {
  id: string;
  /** Its namespace: the person who made it (`usr_…`), an org (`org_…`), or empty for the operator's. */
  owner?: string;
  /** The org it's in, by name: absent for a person's or the operator's. */
  org?: { id: string; name: string; display_name: string };
  /** The orgs it's shared with, of those the caller is in (docs/orgs.md, "Sharing a project"); absent when there are none. */
  shared_with?: SharedWith[];
  name: string;
  description: string;
  icon: WorkspaceIcon | null;
  created_at: number;
  /** The caller's role in it, when they're a member (none: the operator, or an admin). */
  role?: Role;
  /** Where its Secrets card was put, the same for everyone; null until somebody moves it. */
  secrets_at?: { x: number; y: number } | null;
  resources: PlacedResource[];
}

/** A project that was deleted and can still come back (docs/workspace.md, "Bringing one back"). */
/** What this person may still bring back, and for how many days a project can be from the moment it's deleted. */
export interface DeletedProjects {
  days: number;
  projects: DeletedWorkspaceProject[];
}
export interface DeletedWorkspaceProject {
  id: string;
  name: string;
  icon: WorkspaceIcon | null;
  owner?: string;
  org?: { id: string; name: string; display_name: string };
  /** In ms, like `until`: it's gone for good then. */
  deleted_at: number;
  /** `usr_…`, `operator` or `token:<name>`, as everywhere. */
  deleted_by: string;
  /** Their handle: whoever deleted it may not be in any project the caller sees. */
  deleted_by_name?: string;
  until: number;
  /** How many people come back with it. */
  members: number;
  /** How many cards are on its canvas then: what it held that wasn't deleted. */
  cards: number;
  /** What it keeps in Secrets, in words and without a name; null for nothing. */
  holds: string | null;
  /** The access tokens that name it and open it again, `named` those the caller may see. Absent: the server can't say. */
  tokens?: { count: number; named: { id: string; name: string }[] };
}

/** What was spent a day, by who pays, project and product (docs/workspace.md, "Spend"): dollars at list price, 31 days (UTC), today the last. */
export interface SpendDays {
  /** The first day (unix day). */
  start: number;
  /** `project` is null for what's in none, and `ref` for what's no card (an agent's computer). `product` as billing names it: `postgres`, `apps`, `machines`, … */
  rows: { account: string; project: string | null; product: string; ref: string | null; usd: number[] }[];
  /** The products whose usage couldn't be read: the rows are without them. */
  unread: string[];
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
  /** `waiting_admin`: they came with it, and wait to be let into roll (docs/members.md, "Invite and accept"). */
  state: "pending" | "waiting_admin" | "used" | "revoked";
  /** `waiting_admin` only: since when. */
  waiting_since?: number;
  created_by: string;
  /** Only in the list of the person it's for: the handle of who sent it, null when there's no person to name. A server that says it, null
   * too, takes the invite's id for an answer. An older one takes only its link. */
  inviter?: string | null;
  created_at: number;
  expires_at: number;
  /** The repositories it opens (docs/members.md, "The code with an invite"); left out for none. */
  repos?: InvitedRepo[];
  /** Only to the person it's for: it opens no code, though whoever invited could have opened some. */
  code_left_out?: boolean;
}

/**
 * What a landing on a repository does to Production, now: no service follows it, somebody else has to say yes first, it
 * goes live by itself, or it can't be said. `branches`: the ones it's about. Never which service or project.
 */
export interface Production {
  state: "nowhere" | "asks_first" | "straight" | "unknown";
  branches: string[];
}
/** A repository to open with an invite, as the canvas names it. */
export interface InviteRepo {
  ref: string;
  permission: "read" | "write";
}
/** One the signed-in admin manages, so they can open it in an invite. */
export interface InvitableRepo {
  ref: string;
  production: Production;
}
/** `name` is null for a reader who can't see it; `production` only to the person the invite is for. */
export interface InvitedRepo {
  name: string | null;
  permission: "read" | "write";
  production?: Production;
}
/** What came of one once the invite is accepted: `later` is tried again, `out` is final. */
export interface AcceptedRepo {
  name: string | null;
  permission: "read" | "write";
  state: "in" | "out" | "later";
  why?: string;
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

/** A group's role on one project, or that of an org it's shared with (`source` is `org:<its id>`, `name` the org's). */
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
  "resource.owner_changed",
  "resource.renamed",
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
 * `resource.placed` {kind, ref, x, y, added_at, moved, provisioning, shared: true where another project
 * shares it}, `resource.removed` {kind, ref, reason: removed | moved | deleted | renamed | unshared}, `resource.state` {kind, ref, state: creating | ready |
 * failed, error}, `resource.changed` {kind, ref, part, id, state, …: read its product again; `part: shared`: who it's shared with},
 * `resource.owner_changed` {kind, ref, state: moved | back, moved_at},
 * `resource.renamed` {kind, ref, to: its ref now},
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
  /** An invite can open code here. A rolld from before leaves it out, and refuses an invite that asks for it. */
  invite_repos?: boolean;
}

/** What a move into a project would do, asked before it (docs/workspace.md, "Homes"). */
export interface MoveAsks {
  from: { id: string; name: string } | null;
  /** It won't happen, and why. `environment_copy`: it's an environment's own copy, made for an app that stays. `at`: what stands in the way, where the person can open it, in the project with that id. */
  refused: { code: string; error: string; at?: { kind: ResourceKind; ref: string; project: string } | null } | null;
  uses: MoveUse[];
  /** Apps in projects the person isn't in use it too. Never which, or how many. */
  more: boolean;
  /** Sent along with the move, it says that the person has seen this list. None where nothing uses it. */
  yes: string | null;
}
/** `keeps`: it goes on using it. `copies`: environments with a copy of their own, which goes along (a branch inside a database) or stays where it is, with its data. */
export type MoveUse = { project: { id: string; name: string }; keeps: boolean } & ({ what: "app"; id?: string; name: string; deleted: boolean; copies: { environment: string; goes: boolean }[] } | { what: "logs" });

const project = (id: string) => `/v1/workspace/projects/${encodeURIComponent(id)}`;
const resource = (id: string, kind: ResourceKind, ref: string) =>
  `${project(id)}/resources/${kind}/${encodeURIComponent(ref)}`;

export const inviteReposPath = (id: string) => `${project(id)}/invite-repos`;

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
  spend: () => callQuiet<SpendDays>("/v1/workspace/spend"),
  /** Brings one back with its people, its Secrets and the cards of what still exists. 409 `name_taken` when another one has its name now: give it a new one. `rotation_failed`: secrets roll couldn't make a new value for. */
  restore: (id: string, name?: string) => call<{ project: WorkspaceProject; rotation_failed: string[] }>("POST", `${project(id)}/restore`, name ? { name } : {}),
  /** Moves cards that are already here, in one write (docs/workspace.md, "Moving cards"): by `<kind>:<ref>`, and `secrets` for the Secrets card. */
  arrange: (id: string, positions: Record<string, { x: number; y: number }>) =>
    call<{ moved: string[]; missing: string[] }>("PATCH", `${project(id)}/canvas`, { positions }),
  /** Adds the resource, or takes it from another project. */
  /** `target`: a bucket's id. */
  place: (id: string, kind: ResourceKind, ref: string, x: number, y: number, target?: string) =>
    call<PlacedResource>("PUT", resource(id, kind, ref), { x, y, ...(target && { target }) }),
  /** Makes the project its home: its people get in then, and the old one's don't (docs/workspace.md, "Homes"). Said again, it changes nothing. */
  setHome: (id: string, kind: ResourceKind, ref: string, yes?: string | null) =>
    call<{ kind: ResourceKind; ref: string; project: string }>("PUT", `${project(id)}/homes/${kind}/${encodeURIComponent(ref)}`, yes ? { yes } : undefined),
  /** What that would do. It changes nothing. */
  homeAsks: (id: string, kind: ResourceKind, ref: string) => callQuiet<MoveAsks>(`${project(id)}/homes/${kind}/${encodeURIComponent(ref)}`),
  /** Takes the resource out of the project; the resource itself stays. */
  unplace: (id: string, kind: ResourceKind, ref: string) => call<null>("DELETE", resource(id, kind, ref)),
  members: (id: string) => call<Member[]>("GET", `${project(id)}/members`),
  /** The link (with its token) is in the answer once. `mailed`: whether it was mailed too, which never says if the address has an account (an older server leaves it out, and mails only those who have one). `replaced_repos`: what the invite this one replaced would have opened, and this one doesn't. */
  invite: (id: string, email: string, role: Role, environments: string[] | null, repos: InviteRepo[] = []) =>
    call<Invite & { url: string; mailed?: boolean; replaced_repos?: InvitedRepo[] }>("POST", `${project(id)}/invites`, { email, role, environments, ...(repos.length ? { repos } : {}) }),
  invites: (id: string) => call<Invite[]>("GET", `${project(id)}/invites`),
  /** What became of an invite, for whoever has its link, signed in or not. */
  peekInvite: (token: string) => call<{ state: "open" | "used" | "revoked" | "expired" | "unknown" }>("POST", "/v1/workspace/invites/peek", { token }),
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
  /** What the signed-in person may do on the project's cards: all of them, or only `keys`. Read it with `canDo`. */
  can: async (id: string, keys: string[] = []): Promise<ProjectCan> => {
    const page = (after?: string) => {
      const q = new URLSearchParams([...keys.map((k) => ["resource", k]), ...(after ? [["after", after]] : [])]).toString();
      return call<ProjectCan>("GET", `${project(id)}/can${q ? `?${q}` : ""}`);
    };
    const all = await page();
    for (let { next } = all; next; ) {
      const more = await page(next);
      Object.assign(all.resources, more.resources);
      next = more.next;
    }
    return { ...all, next: null };
  },
  /** The groups with a role on the project. */
  projectGroups: (id: string) => call<GroupRole[]>("GET", `${project(id)}/groups`),
  /** Gives the group a role here, or changes the one it has. */
  setGroupRole: (id: string, group: string, role: GroupRoleName, environments: string[] | null) =>
    call<GroupRole>("PUT", `${project(id)}/groups/${encodeURIComponent(group)}`, { role, environments }),
  removeGroupRole: (id: string, group: string) => call<null>("DELETE", `${project(id)}/groups/${encodeURIComponent(group)}`),
  /** Lets everyone in an org the caller is in into the project, or changes what they may do. It stays its owner's. */
  shareWithOrg: (id: string, org: string, role: GroupRoleName, environments: string[] | null) =>
    call<GroupRole>("PUT", `${project(id)}/orgs/${encodeURIComponent(org)}`, { role, environments }),
  /** Puts one thing of project `id` on project `to`'s canvas too, for its people, or changes what it's shared for. It stays where it is. */
  shareThing: (id: string, { kind, ref }: Pick<PlacedResource, "kind" | "ref">, to: string, access: ShareAccess) =>
    call<SharedTo>("PUT", `${project(id)}/resources/${kind}/${encodeURIComponent(ref)}/shares/${encodeURIComponent(to)}`, { access }),
  unshareThing: (id: string, { kind, ref }: Pick<PlacedResource, "kind" | "ref">, to: string) => call<null>("DELETE", `${project(id)}/resources/${kind}/${encodeURIComponent(ref)}/shares/${encodeURIComponent(to)}`),
  /** Whether the project's members may ask for time-boxed elevation, who approves, and how long. */
  elevationPolicy: (id: string) => call<ElevationPolicy>("GET", `${project(id)}/elevation-policy`),
  setElevationPolicy: (id: string, policy: ElevationPolicy) => call<ElevationPolicy>("PUT", `${project(id)}/elevation-policy`, policy),
  /** Every group for the operator; a person's own, and those with a role on a project they manage. */
  groups: () => call<Group[]>("GET", "/v1/workspace/groups"),
  /** The signed-in person's own pending invites. */
  myInvites: () => call<Invite[]>("GET", "/v1/workspace/invites"),
  /** `invite`: its link's token, or its id where the list says `inviter`. */
  accept: (invite: string) => call<Member & { repos?: AcceptedRepo[] }>("POST", `/v1/workspace/invites/${encodeURIComponent(invite)}/accept`),
  /** The signed-in person's shortcuts to what's in their orgs, newest first. */
  shortcuts: () => call<Shortcut[]>("GET", "/v1/workspace/shortcuts"),
  pin: (kind: Shortcut["kind"], ref: string) => call<Shortcut>("PUT", `/v1/workspace/shortcuts/${kind}/${encodeURIComponent(ref)}`),
  unpin: (kind: Shortcut["kind"], ref: string) => call<null>("DELETE", `/v1/workspace/shortcuts/${kind}/${encodeURIComponent(ref)}`),
  decline: (invite: string) => call<null>("POST", `/v1/workspace/invites/${encodeURIComponent(invite)}/decline`),
};

/** What somebody may do now, and what they can't but could ask for. */
export interface Allowed {
  can: Action[];
  ask: Action[];
  /** When each action in `can` that's only borrowed ends (ms). Left out when none is. */
  until?: Partial<Record<Action, number>>;
}
/** One card, or one environment of it. `protected` is null where the product has no such mark. */
export interface AllowedHere extends Allowed {
  protected: boolean | null;
}
/** `members`: whether the project's people reach it by their role here, whoever asks. */
export type CardCan = AllowedHere & { members?: boolean; environments?: Record<string, AllowedHere>; more?: boolean };
/** `GET …/can` (docs/workspace.md, "What you may do here"). Read it with `canDo`. */
export interface ProjectCan {
  /**
   * The project itself: `write` adds cards and takes them off, `admin` is for its people. `arrange`: they may
   * move its cards (without it nothing drags). `create`: the kinds they may make here.
   */
  project: Allowed & { arrange: boolean; create: ResourceKind[] };
  /** By the canvas's key (`redis:db_x`, `secrets`). Null: its product decides itself (a repo), or it couldn't be read just now. */
  resources: Record<string, CardCan | null>;
  /** When the first of them all ends (ms), a token's own end included: ask again then. */
  until: number | null;
  /** The next page's `after`. */
  next: string | null;
}

/**
 * Whether `action` goes through on a card (`key`, or `project` for the project itself) in `environment`:
 * `yes`, `ask` (they could ask for it), `no`, `product` when only the card's product can say (a repo), or
 * `unread` when roll couldn't read it just now: not a no, but nothing to offer either.
 * An environment the answer doesn't know gets the card's own, which holds in all of them, and
 * everything is a no until the answer is there. rolld decides each request again when it's made.
 */
export function canDo(answer: ProjectCan | undefined, key: string, environment: string | undefined, action: Action): "yes" | "ask" | "no" | "product" | "unread" {
  const card = key === "project" ? answer?.project : answer?.resources[key];
  if (card === null) return key.startsWith("repo:") ? "product" : "unread";
  const here = (card && "environments" in card && environment !== undefined && Object.hasOwn(card.environments ?? {}, environment) && card.environments?.[environment]) || card;
  return here?.can.includes(action) ? "yes" : here?.ask.includes(action) ? "ask" : "no";
}

/** The workspace rule for project names (crates/roll-workspace). */
export const PROJECT_NAME = /^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/;

export const DESCRIPTION_MAX = 280;
export const ICON_IMAGE_MAX = 200 * 1024;
