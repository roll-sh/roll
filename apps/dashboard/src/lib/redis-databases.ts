/**
 * The part of the Redis client every page carries: the databases the projects sidebar, Home and the
 * canvas list, the database a staged card makes on Deploy, and a database's usage (`workspace-resources.ts`). A bundle keeps a module whole, so this is its
 * own file: `redis-api.ts`, the rest of the client, loads with the Redis pages. It re-exports this, and
 * `redisApi` holds these calls too.
 */

import type { RedisDb, RedisSettings, RedisUsage } from "./redis-api";
import type { Look } from "./look";
import { call } from "./roll-api";

export const redisDb = (id: string) => `/v1/redis/databases/${encodeURIComponent(id)}`;

type Db = Pick<RedisDb, "status" | "max_memory_mb" | "eviction_policy">;
/** How much of its memory is in use, 1 for full. */
export const partOf = (d: Db) => (d.status.state === "active" ? (d.status.used_memory ?? 0) / (d.max_memory_mb * 1024 ** 2) : 0);
/** Writes are refused now, or are about to be. With an eviction policy a full memory is how it's meant to be. */
export const isFull = (d: Db) => d.eviction_policy === "noeviction" && partOf(d) >= 0.95;
export function redisLook(d: Db): Look {
  if (d.status.state !== "active") return { says: "Asleep", tone: "quiet" };
  if (isFull(d)) return partOf(d) >= 1 ? { says: "Memory is full", tone: "bad" } : { says: "Almost full", tone: "quiet" };
  return { says: "Running", tone: "good" };
}

export const redisDatabasesApi = {
  list: () => call<RedisDb[]>("GET", "/v1/redis/databases"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  create: (name: string, settings: Partial<RedisSettings>, projectId?: string) =>
    call<RedisDb>("POST", "/v1/redis/databases", { name, ...settings }, projectId ? { "x-roll-project": projectId } : undefined),
  usage: (id: string, days = 30) => call<RedisUsage>("GET", `${redisDb(id)}/usage?days=${days}`),
};
