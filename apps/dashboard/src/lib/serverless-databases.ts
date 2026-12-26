/**
 * The part of roll sqlite's and roll mysql's clients that every page carries: the databases Home, the
 * canvas and ⌘K list, the one a card makes, and what one cost (`workspace-resources.ts`). The rest is
 * in `serverless-api.ts`, `sqlite-api.ts` and `mysql-api.ts`, which load with their pages. Both products
 * answer alike (docs/sqlite/http-api.md, docs/mysql/http-api.md): change those together with this.
 */

import { holdsPassword } from "./new-password";
import { call, callPage } from "./roll-api";
import type { MysqlDb, MysqlMade } from "./mysql-api";
import type { ServerlessUsage } from "./serverless-api";
import type { SqliteDb, SqliteMade } from "./sqlite-api";

export type ServerlessKind = "sqlite" | "mysql";
type DbOf = { sqlite: SqliteDb; mysql: MysqlDb };
type MadeOf = { sqlite: SqliteMade; mysql: MysqlMade };

export const serverlessPath = (kind: ServerlessKind, id?: string) => `/v1/${kind}/databases${id === undefined ? "" : `/${encodeURIComponent(id)}`}`;

/** What the server writes where this person may not see a password or a token. */
const REDACTED = "[redacted]";
/** The token or the password in the answer that made it, which is the only one that has it. */
const secretOf = (made: Partial<SqliteMade> & Partial<MysqlMade>) => {
  const secret = made.auth?.token ?? made.user?.password;
  return secret === REDACTED ? undefined : secret;
};
/** Makes one, and keeps what signs in to it for its page, which shows it once (lib/new-password.ts). */
export async function holding<T extends { id: string }>(make: () => Promise<T>): Promise<T> {
  const hold = holdsPassword();
  const made = await make();
  hold(made.id, secretOf(made as Partial<SqliteMade> & Partial<MysqlMade>));
  return made;
}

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
  /** With `projectId`, made in that workspace project (`X-Roll-Project`), as Redis' is. */
  create: <K extends ServerlessKind>(kind: K, name: string, projectId?: string) =>
    holding(() => call<MadeOf[K]>("POST", serverlessPath(kind), { name }, projectId ? { "x-roll-project": projectId } : undefined)),
  usage: (kind: ServerlessKind, id: string, days = 30) => call<ServerlessUsage>("GET", `${serverlessPath(kind, id)}/usage?days=${days}`),
};
