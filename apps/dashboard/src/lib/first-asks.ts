import type { CardKind } from "@/components/resource/page";

/**
 * What a card's page asks for first, by its address. It's what the page's own `before` asks
 * (components/resource/<kind>/page.tsx), written down apart from the page's code, so it can be asked for
 * while that is still on its way. The same holds for it: nothing that wakes the resource, opens what's
 * stored in it, or is written in an audit log. first-asks.test.tsx holds the two together.
 */
const enc = encodeURIComponent;
/** A day of what was counted, and what this month cost. */
const counted = (of: string) => [`${of}/numbers?range=24h`, `${of}/spend`];

/** roll sqlite's and roll mysql's: the database, its branches, and a month of use. */
const serverless = (kind: string) => (id: string) => {
  const at = `/v1/${kind}/databases/${enc(id)}`;
  return [at, `${at}/branches`, `${at}/usage?days=30`];
};

const first: Partial<Record<CardKind, (ref: string) => string[]>> = {
  bucket: (name) => {
    const at = `/v1/storage/buckets/${enc(name)}`;
    return [at, `${at}/usage?days=30`, `${at}/spend`];
  },
  ci: () => ["/v1/code/ci/repos"],
  mcp_upstream: () => ["/v1/mcp/upstreams"],
  mysql: serverless("mysql"),
  nosql: (id) => {
    const at = `/v1/nosql/databases/${enc(id)}`;
    return [at, "/v1/nosql/databases", ...counted(at)];
  },
  // The list: it wakes no host.
  queue: (host) => ["/v1/queues/vhosts", ...(/^vh_[0-9a-f]{20}$/.test(host) ? [] : [`/v1/queues/usage?vhost=${enc(host)}&days=400`])],
  redis: (id) => ["/v1/redis/databases", ...counted(`/v1/redis/databases/${enc(id)}`)],
  repo: (name) => {
    const at = `/v1/code/repos/${name.split("/").map(enc).join("/")}`;
    return [at, `${at}/changes?state=open,queued,conflict&sort=updated&limit=50`, `${at}/changes?state=landed&limit=60`, `${at}/log?limit=100`];
  },
  search: (id) => {
    const at = `/v1/search/clusters/${enc(id)}`;
    return [at, "/v1/search/clusters", ...counted(at), `${at}/analytics?range=24h&text=false`];
  },
  // What's there and how it is, by name: it opens no value.
  secrets: (project) => {
    const at = `/v1/secrets/projects/${enc(project)}`;
    return [at, `${at}/health`, `${at}/syncs`, `${at}/grid?all=true`];
  },
  service: (id) => {
    const at = `/v1/apps/services/${enc(id)}`;
    const production = `${at}/environments/production`;
    return [at, production, `${production}/deploys`, `${production}/numbers?range=24h`, `${at}/spend`];
  },
  sqlite: serverless("sqlite"),
  stream: (id) => {
    const at = `/v1/streams/${enc(id)}`;
    return [at, `${at}/usage?hours=24`];
  },
  tasks: (ref) => [`${ref === "default" ? "" : `/t/${enc(ref)}`}/v1/tasks/functions`],
};

/** Nothing for a kind that isn't one, or whose page reads nothing it could ask for ahead. */
export function cardAsks(kind: string, ref: string): string[] {
  const asks = Object.hasOwn(first, kind) && first[kind as keyof typeof first];
  return asks && ref ? asks(ref) : [];
}
/** The card a project's address asks for (`?card=search:sc_x`). Its secrets are always its own (`?card=secrets`). */
export function cardIn(search: string, project: string): [kind: CardKind, ref: string] {
  const [kind, ...ref] = (new URLSearchParams(search).get("card") ?? "").split(":");
  return [kind as CardKind, kind === "secrets" ? project : ref.join(":")];
}
/** Where the live feed is now. Asked for beside the rest, so what changes while the code comes is still told after it. */
const feed = "/v1/workspace/feed?latest=1";
/** What a project's canvas asks for first: the project, and what this person may do there. */
export const projectAsks = (id: string) => [feed, `/v1/workspace/projects/${enc(id)}`, `/v1/workspace/projects/${enc(id)}/can`];
/** The same for an address that doesn't say which project. */
export const openAsks = [feed, "/v1/workspace/projects"];
