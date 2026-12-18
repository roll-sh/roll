/**
 * The part of the Redis client every page carries: the databases the projects sidebar, Home and the
 * canvas list, the database a staged card makes on Deploy, and a database's usage (`workspace-resources.ts`). A bundle keeps a module whole, so this is its
 * own file: `redis-api.ts`, the rest of the client, loads with the Redis pages. It re-exports this, and
 * `redisApi` holds these calls too.
 */

import type { RedisDb, RedisSettings, RedisUsage } from "./redis-api";
import { call } from "./roll-api";

export const redisDb = (id: string) => `/v1/redis/databases/${encodeURIComponent(id)}`;

export const redisDatabasesApi = {
  list: () => call<RedisDb[]>("GET", "/v1/redis/databases"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  create: (name: string, settings: Partial<RedisSettings>, projectId?: string) =>
    call<RedisDb>("POST", "/v1/redis/databases", { name, ...settings }, projectId ? { "x-roll-project": projectId } : undefined),
  usage: (id: string, days = 30) => call<RedisUsage>("GET", `${redisDb(id)}/usage?days=${days}`),
};
