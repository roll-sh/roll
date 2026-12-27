/**
 * What Home, the canvas and ⌘K need of roll sqlite's and roll mysql's clients: the databases there are,
 * and what one cost (`workspace-resources.ts`, which loads this where a roll runs them). Making one is in
 * `serverless-api.ts`, and the rest there, in `sqlite-api.ts` and in `mysql-api.ts`. Both products answer
 * alike (docs/sqlite/http-api.md, docs/mysql/http-api.md): change those together with this.
 */

import { openHref } from "@/components/resource/address";
import { call, callPage, formatBytes } from "./roll-api";
import type { MysqlDb } from "./mysql-api";
import type { ServerlessDb, ServerlessUsage } from "./serverless-api";
import type { SqliteDb } from "./sqlite-api";
import type { ResourceView } from "./workspace-resources";

export type ServerlessKind = "sqlite" | "mysql";
type DbOf = { sqlite: SqliteDb; mysql: MysqlDb };

export const serverlessPath = (kind: ServerlessKind, id?: string) => `/v1/${kind}/databases${id === undefined ? "" : `/${encodeURIComponent(id)}`}`;

export const serverlessApi = {
  /** A page of them, newest first. `deleted`: those that can still be brought back instead. */
  page: <K extends ServerlessKind>(kind: K, { q, project, deleted, after, limit = 200 }: { q?: string; project?: string; deleted?: boolean; after?: string; limit?: number } = {}) => {
    const asked = new URLSearchParams({ limit: String(limit), ...(q && { q }), ...(project && { project }), ...(deleted && { deleted: "true" }), ...(after && { after }) });
    return callPage<DbOf[K][]>(`${serverlessPath(kind)}?${asked}`);
  },
  /** Every one this person sees, or those of one project. */
  async list<K extends ServerlessKind>(kind: K, project?: string): Promise<DbOf[K][]> {
    const all: DbOf[K][] = [];
    for (let after: string | undefined; ; ) {
      const { page, next } = await serverlessApi.page(kind, { project, after });
      all.push(...page);
      // Those this person may not see are taken out after a page is cut: an empty one isn't the end.
      if (!next) return all;
      after = next;
    }
  },
  usage: (kind: ServerlessKind, id: string, days = 30) => call<ServerlessUsage>("GET", `${serverlessPath(kind, id)}/usage?days=${days}`),
};

/** One of roll sqlite's or roll mysql's. Neither is ever on or off: it's there when somebody asks. */
function view(kind: ServerlessKind, d: ServerlessDb, at: string): ResourceView {
  return {
    kind,
    ref: d.id,
    name: d.name,
    parent: d.parent_id ?? undefined,
    sub: at,
    state: "online",
    stateLabel: "Ready",
    meta: formatBytes(d.size_bytes),
    stats: [["size", formatBytes(d.size_bytes)]],
    used: d.last_used_ms,
    bytes: d.size_bytes,
    connect: at,
    href: openHref(`${kind}:${d.id}`),
    facts: [
      ["region", d.region],
      ["size", formatBytes(d.size_bytes)],
      ["goes back", d.history_days === 1 ? "1 day" : `${d.history_days} days`],
    ],
  };
}
/** Every one this person sees, as a card. */
export async function serverlessViews(kind: ServerlessKind): Promise<ResourceView[]> {
  if (kind === "sqlite") return (await serverlessApi.list(kind)).map((d) => view(kind, d, d.url));
  return (await serverlessApi.list(kind)).map((d) => view(kind, d, `${d.connection.host}:${d.connection.port}`));
}
