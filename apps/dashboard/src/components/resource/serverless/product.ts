import type { ReactNode } from "react";
import type { QueryOutput } from "@/lib/roll-api";
import type { LoginAccess, Restored, ServerlessChange, ServerlessDb, ServerlessDetail, ServerlessInfo, ServerlessUsage } from "@/lib/serverless-api";
import type { ServerlessKind } from "@/lib/serverless-databases";
import type { useKept } from "../settings";
import type { Dialect } from "../sql/dialect";
import type { Parts, Tables } from "../sql/host";

/** What signs in to a database: one of roll sqlite's tokens, or one of roll mysql's users. */
export type Login = {
  /** What its product calls it by. */
  id: string;
  name: string;
  /** Null: what it may do was said in SQL. */
  access: LoginAccess | null;
  /** Said after its name: "ends in x7Qa, used 3h ago". */
  about: string;
  /** What a client gives as the user, where there is one. */
  user?: string;
};
export type NewLogin = Login & { /** Said once. */ secret: string };

/** One way to connect, as a tool wants it. `secret` and `user` are there for the one that has them written out. */
export type Tool = { id: string; name: string; code: string };

/** What the two databases do differently. Everything else of their pages is the same. */
export type Product<Db extends ServerlessDb = ServerlessDb> = {
  kind: ServerlessKind;
  /** "SQLite". */
  name: string;
  dialect: Dialect;
  api: {
    info: () => Promise<ServerlessInfo>;
    get: (id: string) => Promise<Db & ServerlessDetail>;
    update: (id: string, to: ServerlessChange) => Promise<Db>;
    remove: (id: string) => Promise<Db>;
    undelete: (id: string) => Promise<Db>;
    branches: (id: string) => Promise<Db[]>;
    branch: (id: string, name: string, at_ms?: number) => Promise<Db>;
    restore: (id: string, at_ms: number) => Promise<Restored<Db>>;
    usage: (id: string, days?: number) => Promise<ServerlessUsage>;
  };
  /** "SQLite 3.50.4". */
  version: (info: ServerlessInfo) => string;
  /** Where it answers, without what signs in. */
  address: (db: Db) => string;
  /** The variables an app or an agent reads, with what signs in, or something in its place. */
  env: (db: Db, login: { user?: string; secret: string }) => string;
  /** The user a new database comes with, where it has users. */
  user?: (db: Db) => string;
  /** The clients people use, most used first. They read the variables. */
  tools: (db: Db) => readonly Tool[];
  /** How code signs in. */
  logins: {
    /** "token" or "user". */
    one: string;
    /** What it's made with: "token" or "password". */
    secret: string;
    list: (id: string) => Promise<Login[]>;
    make: (id: string, name: string, access: LoginAccess) => Promise<NewLogin>;
    remove: (id: string, login: Login) => Promise<unknown>;
    /** What somebody who removes one is told. */
    removes: (login: Login) => string;
    /** Another secret for the same one, where that can be. */
    renew?: (id: string, login: Login) => Promise<NewLogin>;
    wrong: (name: string) => string | undefined;
  };
  tables: (id: string) => Promise<Tables>;
  /** `words`: with defaults and comments. */
  parts: (id: string, table: string, words: boolean) => Promise<Parts>;
  /** Statements, run as one transaction. What's refused is a `Refused`. */
  run: (id: string, sql: string, reads: boolean) => Promise<QueryOutput & { cut?: boolean }>;
  /** Settings only this one has. */
  own?: (db: Db, kept: ReturnType<typeof useKept>) => { id: string; title: string; children: ReactNode } | undefined;
};
