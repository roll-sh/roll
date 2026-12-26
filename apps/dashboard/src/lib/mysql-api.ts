/** roll mysql's control API (`/v1/mysql`, crates/mysql-control). The contract is docs/mysql/http-api.md: change both together. */

import { call } from "./roll-api";
import { serverlessPath } from "./serverless-databases";
import { controlApi, type LoginAccess, type ServerlessDb, type ServerlessDetail, type ServerlessInfo, type SqlResult } from "./serverless-api";

export interface MysqlConnection {
  host: string;
  port: number;
  tls: boolean;
  /** The database a client starts in, as MySQL says it: "app". */
  schema: string;
}
export interface MysqlDb extends ServerlessDb {
  connection: MysqlConnection;
}
export interface MysqlUser {
  /** `name@host` for one made in SQL. */
  name: string;
  /** What a client gives as the user, which isn't the name where the host doesn't say which database it is. */
  login: string;
  /** Null for one made in SQL: it may do what it was granted. */
  access: LoginAccess | null;
  /** Where it may connect from: "%" is anywhere. */
  host: string;
  /** Not one made in SQL without a password, or locked. */
  can_log_in: boolean;
  created_ms: number;
  password_ms: number;
}
/** The only answer with its password. */
export type NewMysqlUser = MysqlUser & { password: string; url: string };
export type MysqlDetail = MysqlDb & ServerlessDetail & { users: MysqlUser[] };
export type MysqlMade = MysqlDb & { user: NewMysqlUser };
export interface MysqlInfo extends ServerlessInfo {
  mysql_version: string;
}
export interface MysqlResult extends SqlResult {
  affected_rows: number;
  last_insert_id: string | null;
  warnings: { level: "Note" | "Warning" | "Error"; errno: number; message: string }[];
}
export interface MysqlSchema {
  /** Every one it holds, without MySQL's own. */
  schemas: string[];
  tables: {
    schema: string;
    name: string;
    kind: "table" | "view";
    sql: string;
    comment: string;
    columns: { name: string; type: string; nullable: boolean; default: string | null; extra: string; key: "PRI" | "UNI" | "MUL" | ""; comment: string }[];
    indexes: { name: string; unique: boolean; type: string; columns: (string | null)[] }[];
    foreign_keys: { name: string; columns: string[]; schema: string; table: string; references: string[]; on_update: string; on_delete: string }[];
  }[];
  /** More than 1,000 tables. */
  truncated: boolean;
}

const at = (id: string) => `${serverlessPath("mysql", id)}/users`;
export const mysqlApi = {
  ...controlApi<MysqlDb, MysqlDetail, MysqlMade, MysqlResult, MysqlSchema>("mysql"),
  users: (id: string) => call<MysqlUser[]>("GET", at(id)),
  createUser: (id: string, user: { name: string; access?: LoginAccess }) => call<NewMysqlUser>("POST", at(id), user),
  /** The one before is refused, and what is connected with it is cut off. */
  newPassword: (id: string, user: string) => call<NewMysqlUser>("POST", `${at(id)}/${encodeURIComponent(user)}/password`),
  /** Its connections close. */
  removeUser: (id: string, user: string) => call<{ deleted: string }>("DELETE", `${at(id)}/${encodeURIComponent(user)}`),
};
