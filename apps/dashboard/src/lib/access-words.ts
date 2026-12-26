/**
 * What a token did and may do, as a sentence: "Claude Code ran a query on main", "Deploys and
 * changes apps in shop". Things go by the names on their cards, else by their kind; a route, an id
 * and a status are never in one (a row's opened part has them).
 */
import type { Action, Approval, ApprovalRule, AskRule, AuditEvent, Checkup, Hours, Never, Rule } from "./access-api";
import { asksToBe, productName } from "./access-approvals";

/** A piece of a sentence: words, or the name of somebody or something. */
export type Part = string | { name: string };

export interface Said {
  parts: Part[];
  /** How it ended, when that's worth a word: refused, waiting for somebody, who said yes. */
  end?: { text: string; tone?: "danger" | "accent" };
}

/** What a page knows the names of. Each is undefined for an id it doesn't know. */
export interface Names {
  /** A resource by its product and id (a project's secrets by the project's). */
  thing: (product: string, id: string) => string | undefined;
  project: (id: string) => string | undefined;
  person: (id: string) => string | undefined;
  /** The approval a row waited for, when it's among the newest. */
  approval: (id: string) => Pick<Approval, "state" | "decided_by" | "approved_by"> | undefined;
}

/** What a resource is when its name isn't known (it was deleted, or it isn't on a canvas). */
export const KIND: Record<string, string> = {
  workspace: "a project",
  postgres: "a Postgres database",
  redis: "a Redis database",
  sqlite: "a SQLite database",
  mysql: "a MySQL database",
  storage: "a bucket",
  streams: "a stream",
  nosql: "a NoSQL database",
  queues: "a queue",
  tasks: "Tasks",
  code: "a repository",
  agents: "Agents",
  secrets: "a project",
  apps: "an app",
  previews: "a preview",
  search: "a search cluster",
  packages: "a package",
  observability: "logs and metrics",
  access: "tokens and access",
  mcp: "an MCP server",
  accounts: "accounts",
};

/** The collections that hold a product's resources themselves: `…/databases/{id}` is a database. */
const WHOLE = new Set(["projects", "endpoints", "databases", "buckets", "streams", "vhosts", "clusters", "services", "servers", "upstreams", "previews", "packages", "repos", "orgs"]);

/**
 * What a route's segment holds, one and many; one word for what there's only one of, or no count of.
 * Only words checked against their routes: a segment that isn't here is said by its action.
 */
const HOLDS: Record<string, [string, string] | string> = {
  alerts: ["an alert", "alerts"],
  "api-keys": ["an API key", "API keys"],
  automations: ["an automation", "automations"],
  "aws-roles": ["an AWS role", "AWS roles"],
  "aws-users": ["an AWS user", "AWS users"],
  backups: ["a backup", "backups"],
  board: "the board",
  bots: ["a bot", "bots"],
  branches: ["a branch", "branches"],
  "browser-keys": ["a browser key", "browser keys"],
  cas: ["a certificate authority", "certificate authorities"],
  changes: ["a change", "changes"],
  collaborators: ["a collaborator", "collaborators"],
  columns: "the columns",
  comments: ["a comment", "comments"],
  connections: ["a connection", "connections"],
  consumers: ["a consumer", "consumers"],
  deploys: ["a deploy", "deploys"],
  devices: ["a device", "devices"],
  docs: ["a document", "documents"],
  domain: "the domain",
  domains: ["a domain", "domains"],
  drains: ["a log drain", "log drains"],
  env: "the variables",
  environments: ["an environment", "environments"],
  errors: ["an error", "errors"],
  events: ["an event", "events"],
  extensions: ["an extension", "extensions"],
  files: ["a file", "files"],
  functions: ["a function", "functions"],
  groups: ["a group", "groups"],
  history: "the history",
  hook: "the deploy hook",
  identities: ["an identity", "identities"],
  imports: ["an import", "imports"],
  incidents: ["an incident", "incidents"],
  indices: ["an index", "indices"],
  info: "the details",
  invites: ["an invite", "invites"],
  keys: ["a key", "keys"],
  leases: ["a lease", "leases"],
  limits: "the limits",
  links: ["a link", "links"],
  log: "the log",
  logs: "the logs",
  members: ["a member", "members"],
  messages: ["a message", "messages"],
  metrics: "the metrics",
  notifications: ["a notification", "notifications"],
  numbers: "the numbers",
  object: ["a file", "files"],
  objects: ["a file", "files"],
  output: "the output",
  permissions: ["a permission", "permissions"],
  policies: ["a policy", "policies"],
  "preview-domain": "the preview domain",
  "private-network": "the private network",
  prompts: ["a prompt", "prompts"],
  queries: ["a query", "queries"],
  queues: ["a queue", "queues"],
  records: ["a record", "records"],
  replicas: ["a replica", "replicas"],
  roles: ["a role", "roles"],
  rotators: ["a rotation", "rotations"],
  rules: "the rules",
  runners: ["a runner", "runners"],
  runs: ["a run", "runs"],
  sandboxes: ["a sandbox", "sandboxes"],
  "saved-searches": ["a saved search", "saved searches"],
  schedules: ["a schedule", "schedules"],
  schema: "the schema",
  screenshot: "a screenshot",
  secrets: ["a secret", "secrets"],
  sessions: ["a session", "sessions"],
  settings: "the settings",
  shares: ["a share link", "share links"],
  silences: ["a silence", "silences"],
  sinks: ["a log tool", "log tools"],
  slowlog: "the slow queries",
  "slow-queries": "the slow queries",
  stats: "the numbers",
  "status-page": "the status page",
  syncs: ["a sync", "syncs"],
  tables: ["a table", "tables"],
  tags: ["a tag", "tags"],
  threads: ["a thread", "threads"],
  tokens: ["a token", "tokens"],
  tools: ["a tool", "tools"],
  topics: ["a topic", "topics"],
  usage: "the usage",
  users: ["a user", "users"],
  variables: ["a variable", "variables"],
  versions: ["a version", "versions"],
  visitors: ["a visitor", "visitors"],
  webhooks: ["a webhook", "webhooks"],
};

/** What's taken away from a thing rather than deleted: it lives on, or it only opened a door. */
const LEAVES = new Set(["api-keys", "browser-keys", "collaborators", "connections", "consumers", "domains", "drains", "invites", "keys", "links", "members", "roles", "sessions", "tags", "users", "visitors", "webhooks"]);

/** What a route's last word does to the thing before it. */
const DOES: Record<string, string> = {
  approve: "approve",
  backup: "back up",
  cancel: "cancel",
  compact: "compact",
  flush: "flush",
  keep: "keep",
  move: "move",
  pause: "pause",
  promote: "promote",
  purge: "empty",
  rebuild: "rebuild",
  redeploy: "deploy",
  refresh: "refresh",
  rerun: "restart",
  reset: "reset",
  restore: "restore",
  resume: "resume",
  retry: "retry",
  revoke: "revoke",
  rotate: "rotate",
  start: "start",
  stop: "stop",
  suspend: "suspend",
  test: "test",
  transfer: "hand over",
  verify: "check",
  wake: "wake",
};

/** Routes with a sentence of their own. `{x}`: the resource; `{x's}`: something of its; `{in}`: the project it's made in. */
const SAYS: Record<string, string> = {
  "POST /v1/endpoints/{id}/query": "run a query on {x}",
  "POST /v1/projects": "make a Postgres database{in}",
  "PATCH /v1/endpoints/{id}": "change {x's} compute",
  "DELETE /v1/endpoints/{id}": "delete {x's} compute",
  "POST /v1/projects/{id}/branches/{branch}/app-role": "see {x's} password",
  "POST /v1/redis/databases": "make a Redis database{in}",
  "POST /v1/redis/databases/{id}/command": "run a command on {x}",
  "POST /v1/redis/databases/{id}/password": "make a new password for {x}",
  "POST /v1/sqlite/databases": "make a SQLite database{in}",
  "POST /v1/sqlite/databases/{id}/query": "run a query on {x}",
  "POST /v1/sqlite/databases/{id}/tokens": "make a token for {x}",
  "POST /v1/sqlite/databases/{id}/undelete": "bring back {x}",
  "GET /v1/sqlite/databases/{id}/dump": "download {x}",
  "POST /v1/sqlite/databases/{id}/import": "bring a file into {x}",
  "POST /v1/mysql/databases": "make a MySQL database{in}",
  "POST /v1/mysql/databases/{id}/query": "run a query on {x}",
  "POST /v1/mysql/databases/{id}/users": "make a user of {x}",
  "POST /v1/mysql/databases/{id}/users/{user}/password": "make a new password for a user of {x}",
  "POST /v1/mysql/databases/{id}/undelete": "bring back {x}",
  "POST /v1/storage/buckets": "make a bucket{in}",
  "GET /v1/storage/buckets/{name}/download": "download a file from {x}",
  "GET /v1/storage/buckets/{name}/object": "open a file in {x}",
  "GET /v1/storage/buckets/{name}/thumbnail": "open a picture in {x}",
  "DELETE /v1/storage/buckets/{name}/object": "delete a file in {x}",
  "PUT /v1/storage/buckets/{name}/upload": "upload a file to {x}",
  "POST /v1/storage/buckets/{name}/delete": "delete files in {x}",
  "POST /v1/storage/buckets/{name}/presign": "make a link to a file in {x}",
  "POST /v1/storage/buckets/{name}/url": "make a link to a file in {x}",
  "POST /v1/storage/buckets/{name}/trash/restore": "bring back files in {x}",
  "POST /v1/streams": "make a stream{in}",
  "POST /v1/streams/{s}/topics/{t}/records": "write to {x}",
  "GET /v1/streams/{s}/topics/{t}/records": "read messages in {x}",
  "GET /v1/streams/{s}/topics/{t}/tail": "read messages in {x}",
  "POST /v1/nosql/databases": "make a NoSQL database{in}",
  "POST /v1/nosql/databases/{id}/cql": "run a query on {x}",
  "POST /v1/nosql/databases/{id}/password": "make a new password for {x}",
  "POST /v1/queues/vhosts": "make a queue{in}",
  "GET /v1/queues/vhosts/{vhost}/queues/{queue}/messages": "read messages in {x}",
  "POST /v1/queues/vhosts/{vhost}/queues/{queue}/purge": "empty {x}",
  "POST /v1/queues/vhosts/{vhost}/credentials": "make a new login for {x}",
  "POST /v1/queues/vhosts/{vhost}/queues/{queue}/replay": "send failed messages of {x} again",
  "POST /v1/search/clusters": "make a search cluster{in}",
  "POST /v1/search/clusters/{id}/request": "send a request to {x}",
  "POST /v1/search/clusters/{id}/password": "make a new password for {x}",
  "POST /v1/search/clusters/{id}/esql": "search {x}",
  "POST /v1/search/clusters/{id}/indices/{index}/search": "search {x}",
  "POST /v1/search/clusters/{id}/indices/{index}/esql": "search {x}",
  "GET /v1/search/clusters/{id}/indices/{index}/docs/{doc}": "open a document in {x}",
  "POST /v1/tasks/publish": "send a task",
  "POST /v1/tasks/publish/{*destination}": "send a task",
  "POST /v1/tasks/batch": "send tasks",
  "GET /v1/tasks/messages/{id}/contents": "open a task",
  "POST /v1/apps/services": "make an app{in}",
  "POST /v1/apps/projects/{project}/services": "make an app{in}",
  "POST /v1/apps/services/{id}/environments/{env}/deploys": "deploy {x}",
  "POST /v1/apps/services/{id}/environments/{env}/deploys/{dep}/rollback": "roll {x} back",
  "GET /v1/apps/services/{id}/environments/{env}/deploys/{dep}/output": "read {x's} build log",
  "PATCH /v1/apps/services/{id}/environments/{env}": "change {x's} settings",
  "GET /v1/apps/services/{id}/environments/{env}/variables/values": "see {x's} variables",
  "PATCH /v1/apps/services/{id}/environments/{env}/variables": "change {x's} variables",
  "POST /v1/apps/services/{id}/environments/{env}/shell/sessions": "open a shell in {x}",
  "PUT /v1/apps/services/{id}/links/{kind}/{ref}": "connect something to {x}",
  "DELETE /v1/apps/services/{id}/links/{kind}/{ref}": "disconnect something from {x}",
  "POST /v1/workspace/projects": "make a project",
  "PUT /v1/workspace/projects/{id}/resources/{kind}/{ref}": "put something on {x's} canvas",
  "DELETE /v1/workspace/projects/{id}/resources/{kind}/{ref}": "take something off {x's} canvas",
  "PATCH /v1/workspace/projects/{id}/canvas": "move things on {x's} canvas",
  "PUT /v1/workspace/projects/{id}/homes/{kind}/{ref}": "move something into {x}",
  "POST /v1/workspace/projects/{id}/transfer": "hand {x} over",
  "DELETE /v1/workspace/projects/{id}/members/me": "leave {x}",
  "POST /v1/orgs": "make an organization",
  "POST /v1/code/repos": "make a repository",
  "POST /v1/code/repos/{owner}/{repo}/land": "land a change in {x}",
  "POST /v1/code/changes/{id}/land": "land a change",
  "POST /v1/code/changes/{id}/enqueue": "queue a change to land",
  "PUT /v1/code/changes/{id}/auto-land": "have a change land by itself",
  "POST /v1/previews": "make a preview",
  "POST /v1/previews/{id}/sleep": "put {x} to sleep",
  "GET /v1/previews/{id}/fetch": "open a page of {x}",
  "POST /v1/previews/{id}/try": "try {x}",
  "POST /v1/mcp/upstreams": "add an MCP server",
  "POST /v1/mcp/upstreams/{id}/tools/{tool}/call": "use {x}",
  "PUT /v1/mcp/upstreams/{id}/hook": "change what checks {x's} calls",
  "DELETE /v1/mcp/upstreams/{id}/hook": "remove what checks {x's} calls",
  "POST /v1/code/changes/{id}/comments": "comment on a change",
  "POST /v1/secrets/projects/{project}/environments/{env}/resolve": "read {x's} secrets",
  "GET /v1/secrets/projects/{project}/environments/{env}/values": "read {x's} secrets",
  "GET /v1/secrets/projects/{project}/environments/{env}/secrets/{key}/value": "read a secret of {x}",
  "POST /v1/secrets/projects/{project}/environments/{env}/secrets/{key}/purge": "delete a secret of {x} for good",
};

/** Changes to tokens and access: by the change's name, else its route. `{t}`: the token, `{r}`: the person it's about. */
const CHANGED: Record<string, string> = {
  "POST /v1/access/approvals/{id}/approve": "say yes to {t}",
  "POST /v1/access/approvals/{id}/deny": "say no to {t}",
  "POST /v1/access/people/{id}/revoke": "end everything {r} had open",
  "POST /v1/access/audit/sinks/{id}/retry": "send the log to a tool again",
  "PUT /v1/access/enterprise/idps": "change companies' sign-in",
  create: "make the token {t}",
  change: "change what {t} may do",
  revoke: "revoke {t}",
  revoke_many: "revoke several tokens",
  forget: "take back an earlier yes to {t}",
  connect: "connect {t}",
  refuse: "refuse to connect an app",
  policy: "change the rules for the team",
  notify: "change where requests are posted",
  add_sink: "send the log to a tool",
  remove_sink: "stop sending the log to a tool",
  skip_sink_batch: "skip rows a tool was still owed",
  create_client: "let a machine sign in",
  revoke_client: "stop a machine signing in",
  rotate_client: "make a new secret for a machine",
  rotate: "make a new secret for {t}",
  approve: "approve the token {t}",
  deny: "turn down the token {t}",
  tighten: "take away what {t} didn't use",
  suspend: "suspend {t}",
  resume: "let {t} work again",
  sponsor: "name who answers for {t}",
  confirm: "confirm that {t} is still needed",
};

/** People's accounts, by the event's name or its request. */
const ACCOUNT: Record<string, string> = {
  sign_in: "sign in",
  "POST /v1/accounts/signout": "sign out",
  "POST /v1/accounts/invites": "invite somebody",
  "DELETE /v1/accounts/invites/{id}": "take back an invite",
  "POST /v1/accounts/beta/{id}/approve": "let somebody in",
  "POST /v1/accounts/beta/{id}/decline": "turn somebody down",
  "PATCH /v1/accounts/users/{id}": "change {r's} account",
  "DELETE /v1/accounts/users/{id}/sessions": "sign {r} out everywhere",
  "DELETE /v1/accounts/users/{id}/sessions/{session}": "sign {r} out of one device",
  "DELETE /v1/accounts/me/sessions": "sign out of every other device",
  "DELETE /v1/accounts/me/sessions/{id}": "sign out of another device",
  "POST /v1/accounts/me/totp/confirm": "turn on an authenticator app",
  "DELETE /v1/accounts/me/totp": "turn off their authenticator app",
  "POST /v1/accounts/me/passkeys": "add a passkey",
  "DELETE /v1/accounts/me/passkeys/{id}": "remove a passkey",
  "POST /v1/accounts/me/recovery-codes": "make new recovery codes",
  "POST /v1/accounts/me/export": "download their data",
  "POST /v1/accounts/me/email/confirm": "change their address",
  "PUT /v1/accounts/policy": "change how people must sign in",
  "PUT /v1/accounts/passkey-policy": "change how people must sign in",
  "PUT /v1/accounts/domain-policy": "change who can sign in",
  "PUT /v1/accounts/network-policy": "change where people can sign in from",
  "scim.create": "add {r}",
  "scim.update": "change {r's} account",
};

/** Sign-ins to MCP servers, and what an admin or roll did to one. */
const GATEWAY: Record<string, string> = {
  "mcp.connection.connect": "sign in to {x}",
  "mcp.connection.reconnect": "sign in to {x} again",
  "mcp.connection.step_up": "give {x} more access",
  "mcp.connection.drop": "sign out of {x}",
  "mcp.tool.constraints": "change what {x} may be sent",
  "mcp.upstream.held": "hold {x} until somebody looks at it",
  "mcp.credential.unavailable": "sign in to {x}",
};

const PAST: Record<string, string> = { run: "ran", make: "made", see: "saw", read: "read", put: "put", take: "took", let: "let", give: "gave", bring: "brought", send: "sent", write: "wrote", say: "said", end: "ended", leave: "left", wake: "woke", hold: "held", have: "had", reset: "reset", stop: "stopped", cancel: "canceled", ship: "shipped", skip: "skipped", find: "found", keep: "kept" };

/** "run a query on main" as something that happened: "ran a query on main". */
export function past(phrase: string): string {
  const [verb, ...rest] = phrase.split(" ");
  const did = PAST[verb] ?? (verb.endsWith("e") ? `${verb}d` : /[^aeiou]y$/.test(verb) ? `${verb.slice(0, -1)}ied` : `${verb}ed`);
  return [did, ...rest].join(" ");
}

const segments = (route: string) => route.split("/").filter((s) => s && s !== "v1");
const isParam = (s: string) => s.startsWith("{");

/** What a route does, in words with `{x}` for its resource: its own sentence, one made of its parts, else what its action says. */
export function phraseOf(method: string, route: string, action: Action | string | null, product?: string | null): string {
  const own = SAYS[`${method} ${route}`];
  if (own) return own;
  const parts = segments(route);
  const top = parts.findIndex((s, i) => WHOLE.has(s) && parts[i + 1] !== undefined && isParam(parts[i + 1]));
  if (top >= 0) {
    let rest = parts.slice(top + 1);
    while (rest.length && isParam(rest[0])) rest = rest.slice(1);
    if (rest[0] === "environments" && rest.length > 2) rest = rest.slice(2);
    const made = rest.length || product !== "secrets" ? ofParts(method, rest, action) : null;
    if (made) return made;
  }
  const x = !product ? "roll" : product === "secrets" ? "{x's} secrets" : "{x}";
  switch (action) {
    case "read":
      return `look at ${x}`;
    case "write":
      return `change something in ${x}`;
    case "delete":
      return `delete something in ${x}`;
    case "reveal":
      return `open something in ${x}`;
    case "deploy":
      return `ship something in ${x}`;
    case "admin":
      return `change a setting of ${x}`;
    default:
      return method === "GET" ? `look at ${x}` : `change something in ${x}`;
  }
}

/** The sentence a route's parts after its resource make; null when one of them has no word yet. */
function ofParts(method: string, rest: string[], action: string | null): string | null {
  if (rest.length === 0) return method === "DELETE" ? "delete {x}" : method === "GET" ? "look at {x}" : "change {x's} settings";
  const last = rest[rest.length - 1];
  const opens = action === "reveal" ? "open" : "look at";
  if (isParam(last)) {
    const one = oneOf(rest[rest.length - 2]);
    if (!one) return null;
    return method === "DELETE" ? (LEAVES.has(rest[rest.length - 2]) ? `remove ${one} from {x}` : `delete ${one} in {x}`) : method === "GET" ? `${opens} ${one} in {x}` : `change ${one} in {x}`;
  }
  const verb = method === "GET" ? undefined : DOES[last];
  if (verb) {
    const inner = rest.slice(0, -1).findLast((s) => !isParam(s));
    if (inner === undefined) return `${verb} {x}`;
    const one = oneOf(inner);
    return one ? `${verb} ${one} in {x}` : null;
  }
  const held = HOLDS[last];
  if (!held) return null;
  const all = typeof held === "string" ? held.replace(/^(the|a) /, "") : held[1];
  if (method === "GET") return `${opens} {x's} ${all}`;
  if (method === "DELETE") return `remove {x's} ${all}`;
  if (method === "POST" && typeof held !== "string") return `add ${held[0]} to {x}`;
  return `change {x's} ${all}`;
}
const oneOf = (segment: string | undefined) => (segment && HOLDS[segment] ? (typeof HOLDS[segment] === "string" ? (HOLDS[segment] as string) : HOLDS[segment][0]) : null);

/** An id roll made (`rdb_…`), which says nothing to a person; a bucket or a repository goes by its own name. */
export const isId = (s: string) => /^[a-z]{2,6}_[\w-]+$/i.test(s);

/** What a row's resource is called: its card's name, the name it is itself, or its kind. */
export function called(product: string | null, resource: string | null, names: Pick<Names, "thing">): { name?: string; kind: string } {
  const kind = product ? (KIND[product] ?? productName(product)) : "roll";
  if (!product || !resource || resource.startsWith("new in ")) return { kind };
  const known = names.thing(product, resource);
  if (known) return { name: known, kind };
  // `sc_catalog/products`: an index, a key or a tool of it; `acme/shop` is a repository's own name.
  const cut = resource.indexOf("/");
  if (cut > 0 && isId(resource.slice(0, cut))) {
    const whole = names.thing(product, resource.slice(0, cut));
    const part = resource.slice(cut + 1);
    if (!isId(part) && !part.includes("*")) return { name: whole ? `${part} in ${whole}` : part, kind };
    return { name: whole, kind };
  }
  return isId(resource) ? { kind } : { name: resource, kind };
}

/** A phrase's blanks filled in, names apart from words. */
function fill(phrase: string, blanks: Record<string, { name?: string; kind: string }>): Part[] {
  return phrase
    .split(/(\{[a-z]+(?:'s)?\})/)
    .filter(Boolean)
    .map((piece): Part => {
      const m = /^\{([a-z]+)('s)?\}$/.exec(piece);
      const b = m && blanks[m[1]];
      if (!m || !b) return piece;
      const text = `${b.name ?? b.kind}${m[2] ? (/s$/.test(b.name ?? b.kind) ? "'" : "'s") : ""}`;
      return b.name ? { name: text } : text;
    });
}

/** Who a row is by, as a name: a person's handle, a token's name, the operator, or roll itself. */
function whoDid(e: AuditEvent, names: Names): Part {
  const args = e.args && typeof e.args === "object" ? (e.args as { by?: unknown; actor?: unknown }) : {};
  if (e.actor_handle) return { name: e.actor_handle };
  if (e.source === "leak") return { name: "roll" };
  const by = e.source === "accounts" ? args.actor : e.source === "access" || e.source === "gateway" ? args.by : undefined;
  if (typeof by === "string") {
    if (by === "operator") return "The operator";
    if (by === "roll") return { name: "roll" };
    if (by.startsWith("scim:")) return "The company's directory";
    const known = names.person(by);
    if (known) return { name: known };
    return by === "anonymous" || isId(by) ? "Somebody" : { name: by };
  }
  if (e.grant_name && e.source !== "access") return { name: e.grant_name };
  const person = e.user && names.person(e.user);
  return person ? { name: person } : e.user ? "Somebody" : "The operator";
}

/** What a row says it did, before it's put in the past or in "tried to". */
function doing(e: AuditEvent, names: Names): Part[] {
  const made = e.resource?.startsWith("new in ") ? names.project(e.resource.slice(7)) : undefined;
  const x = called(e.product, e.resource, names);
  const token = { name: e.grant_name ?? undefined, kind: "a token" };
  const person = { name: e.resource_handle ?? (e.resource ? names.person(e.resource) : undefined), kind: "somebody" };
  const blanks = { x, t: token, r: person };
  const key = e.method === "-" ? e.route : `${e.method} ${e.route.replace(/^[A-Z]+ /, "")}`;
  if (e.source === "access") return fill(CHANGED[key] ?? CHANGED[e.decision] ?? "change something about tokens", blanks);
  if (e.source === "leak") return fill(e.decision === "revoke" ? "revoke {t}: its secret was out in the open" : "find {t's} secret out in the open", blanks);
  if (e.source === "accounts") return fill(ACCOUNT[key] ?? (person.name ? "change {r's} account" : "change something about accounts"), blanks);
  if (e.source === "gateway") return fill(GATEWAY[key] ?? "change a setting of {x}", blanks);
  // A product's own event: `cluster.delete` is the resource itself, `older_keys.close` something of it.
  if (e.source === "product" && e.action) {
    const [what, does] = String(e.action).split(".");
    if (does && what === "cluster") return fill(`${does} {x}`, blanks);
    if (does) return fill(`${does} ${what.replaceAll("_", " ")} in {x}`, blanks);
  }
  // A call of roll's MCP server that reached no route of its own.
  if (e.tool && segments(e.route)[0] === "mcp" && !e.route.includes("/upstreams/")) return [`use ${e.tool.replaceAll("_", " ")}`];
  const phrase = phraseOf(e.method, e.route, e.action, e.product);
  return phrase.includes("{in}") ? [phrase.replace("{in}", made ? " in " : ""), ...(made ? [{ name: made }] : [])] : fill(phrase, blanks);
}

const list = new Intl.ListFormat("en-US");

/** How an ask ended, when that's known: who said yes or no, that nobody did, or that it waits. */
function answered(a: Pick<Approval, "state" | "decided_by" | "approved_by">, names: Names): Said["end"] {
  if (a.state === "pending") return { text: "Waiting for a yes", tone: "accent" };
  if (a.state === "denied") {
    const no = a.decided_by ? names.person(a.decided_by) : undefined;
    return { text: no ? `${no} said no` : "Refused", tone: "danger" };
  }
  if (a.state !== "approved" && a.state !== "used") return { text: "Nobody answered in time" };
  const by = a.approved_by?.length ? a.approved_by : a.decided_by ? [a.decided_by] : [];
  const yes = [...new Set(by)].map((id) => names.person(id)).filter((n) => n !== undefined);
  return { text: yes.length ? `${list.format(yes)} approved` : "Approved" };
}

/** What a token asks somebody to let it do, after its name: "delete cache". */
export const wantsTo = (a: Approval, names: Names): Part[] => doing({ source: "api", product: a.product, action: a.action, resource: a.resource, method: a.method, route: a.route, tool: a.tool } as AuditEvent, names);

/** What a waiting request says after its name, whatever asks: a call, a role, one more rule for a while, a client that changed. */
export function asking(a: Approval, names: Names): Part[] {
  const role = asksToBe(a, a.resource ? names.project(a.resource) : undefined);
  if (role) return [role];
  if (a.method === "CLIENT") return ["is held: its client changed since you consented"];
  if (a.method !== "GRANT") return ["wants to ", ...wantsTo(a, names)];
  const x = called(a.product, a.resource, names);
  return [`asks to ${DO_TO[a.action] ?? a.action} `, x.name ? { name: x.name } : a.resource ? x.kind : productName(a.product), " for a while"];
}

/** An ask and how it ended: "Claude Code asked to delete cache. maya approved". */
export const askSaid = (a: Approval, names: Names): Said => ({ parts: [{ name: a.grant_name }, " asked to ", ...wantsTo(a, names)], end: answered(a, names) });

/** One row of the audit log, in words. */
export function rowSaid(e: AuditEvent, names: Names): Said {
  const who = whoDid(e, names);
  const what = doing(e, names);
  const asked = e.decision.startsWith("ask");
  const [first, ...rest] = what;
  const happened: Part[] = typeof first === "string" ? [past(first), ...rest] : what;
  const signs = e.source === "accounts" || e.source === "gateway";
  if (e.decision === "deny" || (signs && e.decision === "refused") || (signs && e.status >= 400)) {
    // Whoever tried to sign in isn't known: whose account it was is.
    const as: Part[] = e.route === "sign_in" && !e.actor_handle && e.resource_handle ? [" as ", { name: e.resource_handle }] : [];
    const no = e.approval ? names.approval(e.approval)?.decided_by : undefined;
    const by = no ? names.person(no) : undefined;
    return { parts: [who, " tried to ", ...what, ...as], end: { text: by ? `${by} said no` : "Refused", tone: "danger" } };
  }
  const answer = e.approval ? names.approval(e.approval) : undefined;
  // It asked and was told to wait (a 403 that names the approval); one that ran after a yes has the route's own answer.
  if (asked && e.status >= 400) return { parts: [who, " asked to ", ...what], ...(answer && { end: answered(answer, names) }) };
  if (e.status >= 400) return { parts: [who, " tried to ", ...what], end: { text: "It failed" } };
  return { parts: [who, " ", ...happened], ...(answer && (answer.state === "approved" || answer.state === "used") && { end: answered(answer, names) }) };
}

/** A sentence as plain text, for a title or a screen reader. */
export const plain = (s: Said) => `${s.parts.map((p) => (typeof p === "string" ? p : p.name)).join("")}${s.end ? `. ${s.end.text}` : ""}`;

/** What each action is called when a token may do it, in the order it's said. */
const MAY: [Action, string][] = [
  ["deploy", "deploys"],
  ["write", "changes"],
  ["delete", "deletes"],
  ["admin", "manages"],
  ["scan", "checks"],
  ["reveal", "opens what's stored"],
];

/** What a product's things are together: "changes apps", "reads Postgres". */
const MANY: Record<string, string> = { "*": "everything", postgres: "Postgres databases", redis: "Redis databases", sqlite: "SQLite databases", mysql: "MySQL databases", nosql: "NoSQL databases", workspace: "projects", storage: "buckets", apps: "apps", code: "code", secrets: "secrets", previews: "previews", agents: "agents", packages: "packages", queues: "queues", streams: "streams", tasks: "tasks", mcp: "MCP servers", access: "tokens", accounts: "accounts", observability: "logs and metrics", search: "search clusters" };
const either = new Intl.ListFormat("en-US", { type: "disjunction" });

/** What a rule with no limit at all is, whole: nothing else is left to refuse. */
export const EVERYTHING = "May do everything without asking.";

/** One rule in words: "deploys and changes apps in shop". Reading goes without saying beside anything else it does. `whole`: every thing and environment it names, not the first few. */
export function ruleSaid(r: Rule, names: Pick<Names, "thing" | "project">, whole = false): string {
  if (r.product === "*" && r.resources === "*" && !r.environments && !r.unprotected && MAY.every(([a]) => a === "scan" || r.actions[a] === "allow")) return "may do everything without asking";
  const place = placeOf(r, names, whole);
  const at = `${place.instead ?? MANY[r.product] ?? productName(r.product)}${place.after}`;
  const has = (e: "allow" | "ask") => MAY.filter(([a]) => r.actions[a] === e);
  const does = has("allow").filter(([a]) => a !== "reveal");
  const asks = [...has("ask"), ...(r.actions.read === "ask" ? [["read", "reads"] as [Action, string]] : [])];
  const to = (what: [Action, string][], join: Intl.ListFormat) => {
    const verbs = what.filter(([a]) => a !== "reveal").map(([, w]) => w);
    const opens = what.length > verbs.length;
    if (!verbs.length) return !opens ? "" : r.product === "secrets" && !place.instead ? `opens ${at}` : `opens what's stored in ${at}`;
    return `${join.format(verbs)} ${at}${opens ? ` ${join === either ? "or" : "and"} opens what's stored there` : ""}`;
  };
  const did = to([...(!does.length && r.actions.read === "allow" ? [["read", "reads"] as [Action, string]] : []), ...has("allow")], list);
  const asking = asks.length ? `asks before it ${did ? either.format(asks.map(([, w]) => w)) : to(asks, either)}` : "";
  return [did, asking, place.only].filter(Boolean).join(", ") || "nothing";
}

/** Where a rule holds: a project or two by name, one thing by its own, more of them by how many (`whole`: all of them, and an id where no name is known). */
function placeOf(r: Pick<Rule, "product" | "resources" | "environments" | "unprotected">, names: Pick<Names, "thing" | "project">, whole = false): { instead?: string; after: string; only?: string } {
  const only = r.environments?.length ? `only in ${list.format(r.environments)}` : r.unprotected ? "except where it's protected" : undefined;
  if (r.resources === "*") return { after: " everywhere", only };
  const unnamed = (kind: string, id: string) => (whole ? `${kind} (${id})` : kind);
  const projects = r.resources.flatMap((s) => ("project" in s ? [names.project(s.project) ?? unnamed("a project", s.project)] : []));
  const things = r.resources.flatMap((s) => ("project" in s ? [] : [`${s.index ? `${s.index} in ` : ""}${names.thing(r.product, s.id) ?? (isId(s.id) ? unnamed(KIND[r.product] ?? s.id, s.id) : s.id)}`]));
  const all = [...things, ...projects];
  const some = list.format(all.length > 3 && !whole ? [...all.slice(0, 2), `${all.length - 2} more`] : all);
  if (!all.length) return { after: "", only };
  return things.length === all.length ? { instead: some, after: "", only } : { after: ` in ${some}`, only };
}

/** A rule on its own page: the sentence its token's row has, and every limit it holds besides. */
export function wholeRule(r: Rule, names: Pick<Names, "thing" | "project">): string {
  const does = (a: string) => (a === "read" ? "reads" : (MAY.find(([m]) => m === a)?.[1] ?? a));
  const acts = (Object.keys(r.actions) as Action[]).filter((a) => r.actions[a]);
  return [
    ruleSaid(r, names, true),
    acts.length && !r.actions.read ? "reading isn't part of it" : "",
    r.paths?.length ? `only under ${list.format(r.paths)}` : "",
    r.keys?.length ? `only the ${r.keys.length === 1 ? "key" : "keys"} ${list.format(r.keys)}` : "",
    r.hours ? `only ${describeHours(r.hours)}` : "",
    ...Object.entries(r.quota ?? {}).map(([a, n]) => `after ${n} a day it asks before it ${does(a)}`),
    r.within ? `only calls that meet the constraint set ${r.within}` : "",
  ]
    .filter(Boolean)
    .map((t) => `${capital(t)}.`)
    .join(" ");
}

const capital = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);

/** "Mon, Tue 09:00–18:00 Europe/Berlin". */
export function describeHours(h: Hours): string {
  const days = h.days?.length ? `${h.days.join(", ")} ` : "";
  return `${days}${h.from}–${h.to} ${h.tz}`;
}

/** An action on its own, as something to do: a box in the policy, a choice in a menu. */
export const DO: Record<Action, string> = { read: "read", write: "change", delete: "delete", deploy: "deploy", admin: "manage", scan: "check", reveal: "open what's stored" };

/** An action before what it's done to: "open what's stored in", then "Secrets". */
export const DO_TO: Record<Action, string> = { ...DO, reveal: "open what's stored in" };

/** What a line of the policy is about: "delete apps in production", "do anything with secrets". */
function doingTo(r: { product: string; actions?: Action[]; environments?: string[]; resources?: Rule["resources"] }, names: Pick<Names, "thing" | "project">): string {
  const place = placeOf({ product: r.product, resources: r.resources ?? "*" }, names, true);
  const what = `${place.instead ?? (r.product === "*" ? "anything" : (MANY[r.product] ?? productName(r.product)))}${place.after.replace(" everywhere", "")}`;
  const verbs = r.actions?.filter((a) => a !== "reveal").map((a) => DO[a]) ?? [];
  const opens = r.actions?.includes("reveal");
  const does = !r.actions?.length
    ? `do anything${r.product === "*" && !place.instead ? place.after.replace(" everywhere", "") : ` with ${what}`}`
    : [verbs.length ? `${either.format(verbs)} ${what}` : "", opens ? (verbs.length ? "open what's stored there" : r.product === "secrets" && !place.instead ? `open ${what}` : `open what's stored in ${what}`) : ""].filter(Boolean).join(", or ");
  return `${does}${r.environments?.length ? ` in ${list.format(r.environments)}` : ""}`;
}

type Nameless = Pick<Names, "thing" | "project" | "person">;
/** Nothing known by name: ids stay as they are. */
export const NO_NAMES: Nameless = { thing: () => undefined, project: () => undefined, person: () => undefined };

/** What a guardrail stops, after "nobody may": "delete Postgres databases in production". */
export function neverSaid(n: Never, names: Nameless = NO_NAMES): string {
  return [
    doingTo(n, names),
    n.paths?.length && ` under ${list.format(n.paths)}`,
    n.keys?.length && `, the ${n.keys.length === 1 ? "key" : "keys"} ${list.format(n.keys)}`,
    n.outside && `, unless the call meets the constraint set ${n.outside}`,
    n.agents_only && " (agents only)",
  ]
    .filter(Boolean)
    .join("");
}

/** What agents always ask before doing. */
export const agentsAskSaid = (r: AskRule, names: Nameless = NO_NAMES) => `${doingTo(r, names)}${r.hours ? `, ${describeHours(r.hours)}` : ""}`;

/** What needs whose yes: "open secrets in production: a yes from 2 people (out of maya, iris and noor)". */
export function approvalSaid(r: ApprovalRule, names: Nameless = NO_NAMES): string {
  const who = r.approvers?.map((p) => names.person(p) ?? p) ?? [];
  const count = r.approvals === 1 ? "1 person" : `${r.approvals} people`;
  const from = !who.length ? count : who.length <= r.approvals ? list.format(who) : `${count} (out of ${list.format(who)})`;
  return `${doingTo(r, names)}: a yes from ${from}${r.wait_minutes ? `, within ${r.wait_minutes} minutes` : ""}`;
}

type Finding = Checkup["findings"][number];
/** What the checkup found, as the token's row says it. */
const FOUND: Partial<Record<Finding["kind"], string>> = {
  pending: "Waits for an admin's yes, and doesn't work until then",
  review_due: "Due for its review: does it still need what it has?",
  everything: "May do everything without asking",
  matches_nothing: "One of its rules never matches anything",
  never_expires: "Never expires",
  no_sponsor: "Nobody answers for it",
};
export function findingSaid(f: Finding): string {
  const days = /(\d+) days/.exec(f.why)?.[1];
  if (f.kind === "unused" && days) return f.why.includes("never") ? `Never used in the ${days} days it's been here` : `Not used for ${days} days`;
  if (f.kind === "suspended") return `Suspended: ${f.why.includes("review was missed") ? "nobody confirmed it when it was reviewed" : f.why.includes("offboarded") ? "whoever answered for it has left" : "it doesn't work until somebody resumes it"}`;
  if (f.kind === "roams") return capital(f.why.replace(/^it's been /, ""));
  if (f.kind === "narrower" && days) return `Used for less than its rules allow in the last ${days} days`;
  return FOUND[f.kind] ?? capital(f.why.replace(/^it('s)? /, (_, is) => (is ? "" : "It ")));
}

/** What a token may do in one line; its rules that say the same are said once. */
export function mayDo(rules: Rule[], names: Pick<Names, "thing" | "project">): string {
  const said = [...new Set(rules.map((r) => ruleSaid(r, names)))];
  const text = said.length > 3 ? [...said.slice(0, 3), `${said.length - 3} more`].join("; ") : said.join("; ");
  return text ? capital(text) : "Nothing yet";
}
