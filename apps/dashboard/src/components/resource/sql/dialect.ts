import { statementPieces, type SqlSyntax } from "@/lib/sql-console";

/** What the console and the table browser need to know of one database's SQL. No React: `<kind>/dialect.ts` has each. */
export type Dialect = {
  /** As people call the database. */
  name: string;
  /** How it's taken apart (lib/sql-console.ts). */
  syntax: SqlSyntax;
  keys: ReadonlySet<string>;
  functions: readonly string[];
  /** The schema whose tables go by their name alone. */
  home: string;
  /** A name in its quotes. */
  ident: (name: string) => string;
  /** A name as somebody types it: in quotes only when it has to be. */
  word: (name: string) => string;
  /** What a name in a statement stands for, its quotes taken off. */
  bare: (written: string) => string;
  /** `Orders` and `orders` are the same table. */
  anyCase?: true;
  /** A value a column of this type is compared with. */
  literal: (value: string, type?: string) => string;
  /** The first `most` characters of a value, as text. */
  cell: (column: string, type: string, most: number) => string;
  contains: (column: string, value: string) => string;
  /** Not this value: one without any is different too. */
  differs: (column: string, value: string, type: string) => string;
  /** Any of its columns has this in it. `row` is the table's own name in the statement. */
  anywhere: (row: string, columns: readonly string[], value: string) => string;
  /** After a column that's sorted downwards, where what has no value would come first. */
  last?: string;
  /** What a column gets by itself, as its page says it. */
  gets: (written: string) => string;
  /** Types whose values have no order. */
  orderless?: RegExp;
  /** It isn't one of the database's own types, so it may be a list of words, which a filter offers. */
  ownType?: (type: string) => boolean;
  /** Every statement of it only reads. The server has the last word. */
  onlyReads: (sql: string) => boolean;
  /** The word its message says it got lost at, or that the statement just ended. */
  lost: (message: string) => string | "end" | undefined;
  /** A new table to begin with. */
  first: string;
};
/** Text as every one of them finds it with `like … escape '\'`. */
export const inside = (s: string) => `%${s.replace(/[\\%_]/g, "\\$&")}%`;

/** Its statements with an x for every text and every name in quotes: what's left are its own words. */
export const plainStatements = (sql: string, syntax: SqlSyntax) =>
  statementPieces(sql, syntax).map((s) =>
    s
      .map((p) => (p.kind === "text" || (p.kind === "name" && /^["`[]/.test(p.text)) ? " x " : p.text))
      .join("")
      .trim(),
  );

/** Why a database refused SQL, in its own words. */
export class Refused extends Error {
  constructor(
    message: string,
    /** Its own code for it, as `42P01`. */
    readonly code: string,
    /** What of it a page knows how to go on from: it would have changed something and ran as SQL that only reads, somebody stopped it, or it names a table or a column that isn't there. */
    readonly what?: "writes" | "stopped" | "table" | "column",
    /** Where the statement it's about begins in what was sent, where the database says which one it was. */
    readonly from?: number,
  ) {
    super(message);
  }
}
export const wouldWrite = (e: unknown) => e instanceof Refused && e.what === "writes";
export const wasStopped = (e: unknown) => e instanceof Refused && e.what === "stopped";
