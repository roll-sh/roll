import type { Action } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
import { DATA_ROLE, esJson, searchApi, type KeyAccess, type SearchCluster, type SearchKeyInfo, type SearchLogin, type SearchSignsIn } from "@/lib/search-api";

/** What each may do: its name, and in a sentence. */
export const MAY: Record<KeyAccess, readonly [string, string]> = {
  data: ["Read and write", "What an app needs: documents, indexes and templates. It can't make users or keys."],
  read: ["Only read", "It searches and reads, and changes nothing."],
  append: ["Only add", "It adds documents to the indexes you name, and can't read them."],
  otel: ["OpenTelemetry", "For a collector. It writes logs, traces and metrics, and nothing else."],
  admin: ["Everything", "As much as the cluster's own user: people, keys and settings too."],
};
export const mayOf = (k: SearchLogin) => (k.access === "limited" ? "Limited" : MAY[k.access][0]);
/** Those roll makes by itself. */
export const FOR: Record<NonNullable<SearchLogin["made_for"]>, string> = {
  app: "An app's, made by roll",
  logs: "For a project's logs, made by roll",
  secrets: "Made by roll secrets",
  search: "Another search's link, made by roll",
};

function forWhom(name: string): Pick<SearchLogin, "made_for" | "service"> {
  const link = /^link (.+)$/.exec(name)?.[1];
  if (link?.startsWith("drain:")) return { made_for: "logs", service: null };
  if (link) return { made_for: "app", service: link };
  return { made_for: /^roll secrets/.test(name) ? "secrets" : /^roll remote /.test(name) ? "search" : null, service: null };
}

type Role = { indices?: { names?: string[] }[]; index?: { names?: string[] }[] };
type Users = Record<string, { description?: string; opendistro_security_roles?: string[]; attributes?: Record<string, string> }>;
type Roles = Record<string, { description?: string; index_permissions?: { index_patterns?: string[] }[] }>;
/** Through the cluster's own API, for a server that has no list. */
async function asked(c: SearchCluster): Promise<SearchSignsIn> {
  if (c.flavor === "elasticsearch") {
    const { api_keys } = await esJson<{ api_keys: (SearchKeyInfo & { metadata?: Record<string, unknown> })[] }>(c.id, "GET", "/_security/api_key");
    const keys = api_keys
      .filter((k) => !k.invalidated && !k.metadata?.roll_browser && !(k.expiration && k.expiration <= Date.now()))
      .sort((a, b) => b.creation - a.creation)
      .map((k): SearchLogin => {
        const roles = Object.entries((k.role_descriptors ?? {}) as Record<string, Role>);
        const names = roles.map(([n]) => n);
        const access = !names.length ? "admin" : names.includes(DATA_ROLE) ? "data" : ((["read", "append", "otel"] as const).find((a) => names.includes(`roll_${a}`)) ?? "limited");
        const indices = roles.length ? [...new Set(roles.flatMap(([, r]) => [...(r.indices ?? []), ...(r.index ?? [])]).flatMap((i) => i.names ?? []))] : null;
        return { id: k.id, name: k.name || k.id, access, indices, created_at: k.creation / 1000, expires_at: k.expiration ? k.expiration / 1000 : null, ...forWhom(k.name ?? "") };
      });
    return { keys, users: null };
  }
  const at = "/_plugins/_security/api";
  const [users, roles] = await Promise.all([esJson<Users>(c.id, "GET", `${at}/internalusers`), esJson<Roles>(c.id, "GET", `${at}/roles`)]);
  const keys = Object.entries(users)
    .filter(([id]) => /^roll-(key|link|remote)-/.test(id))
    .map(([id, u]): SearchLogin => {
      const ends = Number(u.attributes?.roll_expires_at);
      const name = id.startsWith("roll-key-") ? (u.description ?? "").replace(/^roll key: /, "") || id : id;
      const own = u.opendistro_security_roles?.includes(id) ? (roles[id] ?? {}) : undefined;
      const whom = id.startsWith("roll-link-") ? ({ made_for: "app", service: null } as const) : id.startsWith("roll-remote-") ? ({ made_for: "search", service: null } as const) : { ...forWhom(name), service: null };
      return { id, name, access: !own ? "admin" : own.description === "roll: a read-only key" ? "read" : whom.made_for === "search" ? "limited" : "data", indices: own ? own.index_permissions?.flatMap((p) => p.index_patterns ?? []) : null, created_at: null, expires_at: ends ? ends / 1000 : null, ...whom };
    });
  return { keys, users: null };
}

/** What signs in to a search besides its own user. An older server has to wake it to say so: undefined, where it may not. */
export async function signsIn(c: SearchCluster): Promise<SearchSignsIn>;
export async function signsIn(c: SearchCluster, wake: boolean): Promise<SearchSignsIn | undefined>;
export async function signsIn(c: SearchCluster, wake = true): Promise<SearchSignsIn | undefined> {
  try {
    return await searchApi.signsIn(c.id);
  } catch (e) {
    if (!(e instanceof ApiError && (e.status === 404 || e.status === 405))) throw e;
    return wake ? asked(c) : undefined;
  }
}
/** What each can do to a document. One nobody could tell the limits of may be able to do anything. */
const CAN: Partial<Record<SearchLogin["access"], readonly Action[]>> = { read: ["read", "reveal"], append: ["write"], otel: ["write"], data: ["read", "reveal", "write", "delete"] };
export const can = (access: SearchLogin["access"], actions: readonly Action[]) => !CAN[access] || actions.some((a) => CAN[access]!.includes(a));

/** On OpenSearch an app's or a link's user is only given back where the link is. */
export const givenBackThere = (k: SearchLogin) => /^roll-(link|remote)-/.test(k.id);

/** Whether a name can be meant by both patterns: `*` stands for anything. */
export function meets(a: string, b: string): boolean {
  let at = new Set([0]);
  const past = (s: Set<number>) => {
    for (const j of s) if (b[j] === "*") s.add(j + 1);
    return s;
  };
  at = past(at);
  for (const ch of a) {
    const next = new Set<number>();
    if (ch === "*") {
      for (let j = Math.min(...at); j <= b.length; j++) next.add(j);
    } else
      for (const j of at) {
        if (b[j] === "*") next.add(j);
        else if (b[j] === ch) next.add(j + 1);
      }
    if (!next.size) return false;
    at = past(next);
  }
  return at.has(b.length);
}
/**
 * Whether what one names can be the index an entry is about. Where it isn't, it can still lead there
 * through an alias or a data stream, which only the search knows: so that's never said to be safe.
 */
export function names(indices: readonly string[] | null | undefined, index: string | undefined) {
  if (!indices || !index) return true;
  const of = index.split(",").map((n) => n.trim()).filter((n) => n && !n.startsWith("-")).map((n) => (n === "_all" ? "*" : n));
  return indices.some((i) => of.some((n) => meets(i, n)));
}
