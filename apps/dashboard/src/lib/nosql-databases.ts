/**
 * The part of the NoSQL client every page carries: the databases the projects sidebar, Home and the
 * canvas list, the database a staged card makes on Deploy, and a database's usage (`workspace-resources.ts`). A bundle keeps a module whole, so this is its
 * own file: `nosql-api.ts`, the rest of the client, loads with the NoSQL pages. It re-exports this, and
 * `nosqlApi` holds these calls too.
 */

import type { CreateNosqlReq, Dialect, NosqlDb, NosqlUsage } from "./nosql-api";
import { call } from "./roll-api";

export const nosqlDb = (id: string) => `/v1/nosql/databases/${encodeURIComponent(id)}`;

export const nosqlDatabasesApi = {
  list: () => call<NosqlDb[]>("GET", "/v1/nosql/databases"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`), as Redis' is. */
  create: (req: CreateNosqlReq, projectId?: string) => call<NosqlDb>("POST", "/v1/nosql/databases", req, projectId ? { "x-roll-project": projectId } : undefined),
  usage: (id: string, days = 30) => call<NosqlUsage>("GET", `${nosqlDb(id)}/usage?days=${days}`),
};

export const DIALECT_LABEL: Record<Dialect, string> = { scylla: "ScyllaDB", cassandra: "Cassandra" };
