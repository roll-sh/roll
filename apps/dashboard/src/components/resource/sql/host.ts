import { createContext, useContext, type ComponentType, type ReactNode } from "react";
import type { PgLink, PgTableParts, QueryOutput } from "@/lib/roll-api";
import type { GridRow } from "../grid";
import type { Dialect } from "./dialect";
import type { Table } from "./tables";

/** A branch's tables: names, columns and sizes. The largest thousand, and how many there are. */
export type Tables = {
  tables: readonly Table[];
  total: number;
  /** It has more than these, and nobody says how many. */
  cut?: boolean;
  /** From before it fell asleep: when that was (unix seconds). */
  asOf?: number;
};
/** What a table is made of. */
export type Parts = Omit<PgTableParts, "definitions_hidden" | "indexes" | "as_of"> & {
  /** `bytes`, and how often it's `used`, are left out where the database doesn't say. */
  indexes: (Omit<PgTableParts["indexes"][number], "bytes" | "used"> & { bytes?: number | null })[];
};
export type Link = PgLink;

/** The database that's open, as the console and the table browser ask it. A kind's page gives it (`SqlHere`), and has no other part in them. */
export type SqlHost = {
  dialect: Dialect;
  /** The database, for what's kept in this browser: what was typed and what ran before. */
  id: string;
  /** What's heard of the branch is kept by this. */
  path: string;
  /** The branch that's open. */
  at: { id: string; name: string };
  /** It has to be woken by somebody before it answers. */
  asleep: boolean;
  /** Its tables and what they're made of are known while it sleeps: asking for them never wakes it. */
  kept?: boolean;
  /** The menu of branches, first in every bar. */
  menu: ReactNode;
  /** What stands where something can't be read before it's woken. */
  Asleep?: ComponentType<{ children: string }>;
  /** It said so itself: that's not an error of what was asked. */
  sleeping?: (e: unknown) => boolean;
  tables: (name?: string) => Promise<Tables>;
  /** `words`: with what its author wrote, as defaults and comments, which can hold a value. */
  parts: (table: Table, words: boolean) => Promise<Parts>;
  /** The rows of one statement of the page's own, which can only read. They're read again when this changes (`useCallback`). */
  look: (sql: string) => Promise<readonly GridRow[]>;
  /** What somebody wrote. `reads`: it's refused any change. */
  run: (sql: string, how: { reads: boolean; mark: string }) => Promise<QueryOutput & { cut?: boolean }>;
  /** Stops what runs with this mark. Without it nothing can. */
  stop?: (mark: string) => Promise<unknown>;
  /** What a `select count(*)` says, or null where it can't be known in a moment. */
  count: (sql: string) => Promise<number | null>;
  /** Opens the console with this in it, and doesn't run it. */
  write: (sql: string) => void;
  written: { sql: string } | null;
  /** Reads the database again, after something ran on it. */
  again: () => Promise<void>;
};
export const SqlHere = createContext<SqlHost | null>(null);
export function useSql() {
  const here = useContext(SqlHere);
  if (!here) throw new Error("useSql is for the page of a database with SQL");
  return here;
}
