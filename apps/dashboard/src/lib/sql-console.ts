/**
 * The SQL consoles' pieces with no React: what a history keeps (never a password typed into
 * a statement), which statements ask before they run (Supabase's SQL editor's destructive check),
 * and a result as CSV.
 */

/** A statement as the history keeps it: a password literal (`PASSWORD '…'`, `ENCRYPTED PASSWORD
 *  '…'`, a connection string's `password=…`, a URI's `user:secret@`) is left out. */
export function redactSql(sql: string): string {
  return sql
    .replace(/(\bpassword\s+)('(?:[^']|'')*'|\$(\w*)\$[\s\S]*?\$\3\$)/gi, "$1'…'")
    // MySQL's `identified by '…'`, also with a plugin's name before it.
    .replace(/(\bidentified\s+(?:with\s+\S+\s+)?(?:by|as)\s+)('(?:[^'\\]|\\[\s\S]|'')*'|"(?:[^"\\]|\\[\s\S]|"")*")/gi, "$1'…'")
    .replace(/(\bpassword\s*=\s*)('(?:[^']|'')*'|[^\s;'"]+)/gi, "$1…")
    .replace(/(\w+:\/\/[^:/\s@'"]+:)[^@\s'"]+@/g, "$1…@");
}

export type Piece = { text: string; from: number; kind: "note" | "text" | "number" | "name" | "code" };
/** Whose SQL it is: what's a quote, a comment and a name differs between them. */
export type SqlSyntax = "postgres" | "sqlite" | "mysql";
type Pieces = readonly (readonly [Piece["kind"], RegExp])[];
const NAME = /[A-Za-z_\u0080-\uffff][\w$\u0080-\uffff]*/y;
const REST = /[ \t\n\r\f\v]+|[\s\S]/y;
const PIECES: Record<SqlSyntax, Pieces> = {
  postgres: [
    ["note", /--[^\n\r]*/y],
    // A backslash escapes in `E'…'` only, also in the part of it that goes on after a new line.
    ["text", /[eE]'(?:[^'\\]|\\[\s\S]|''|'(?:[ \t\f\v]|--[^\n\r]*)*[\n\r](?:[ \t\n\r\f\v]|--[^\n\r]*)*')*'?/y],
    ["text", /'(?:[^']|'')*'?/y],
    ["name", /"(?:[^"]|"")*"?/y],
    ["name", NAME],
    // `$1`, which begins no quote.
    ["number", /\d+(?:\.\d+)?|\$\d+/y],
    ["code", REST],
  ],
  sqlite: [
    // Comments don't nest, and one that's never closed goes on to the end.
    ["note", /--[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/y],
    ["text", /[xX]?'(?:[^']|'')*'?/y],
    ["name", /"(?:[^"]|"")*"?|`(?:[^`]|``)*`?|\[[^\]]*\]?/y],
    ["name", NAME],
    ["number", /0[xX][\da-fA-F]+|\d+(?:\.\d+)?|\?\d*|[:@$][\w$\u0080-\uffff]+/y],
    ["code", REST],
  ],
  mysql: [
    // `--` begins one only before a space. What's in `/*! … */` runs, so it's none.
    ["note", /#[^\n]*|--(?=\s|$)[^\n]*|\/\*(?!!)[\s\S]*?(?:\*\/|$)/y],
    ["text", /'(?:[^'\\]|\\[\s\S]|'')*'?|"(?:[^"\\]|\\[\s\S]|"")*"?/y],
    ["name", /`(?:[^`]|``)*`?/y],
    ["name", NAME],
    ["number", /0[xX][\da-fA-F]+|\d+(?:\.\d+)?|\?|@@?[\w$.\u0080-\uffff]+/y],
    ["code", REST],
  ],
};
/** SQL as its database takes it apart: what's a quote, a comment and a name decides where a statement ends. */
export function pieces(sql: string, syntax: SqlSyntax = "postgres"): Piece[] {
  const out: Piece[] = [];
  for (let at = 0; at < sql.length; ) {
    const from = at;
    const add = (kind: Piece["kind"], to: number) => out.push({ kind, from, text: sql.slice(from, (at = to)) });
    if (syntax === "postgres") {
      if (sql.startsWith("/*", at)) {
        // They nest.
        let depth = 0;
        const mark = /\/\*|\*\//g;
        mark.lastIndex = at;
        for (let m; (m = mark.exec(sql)); ) if (!(depth += m[0] === "/*" ? 1 : -1)) break;
        add("note", mark.lastIndex || sql.length);
        continue;
      }
      const tag = /\$(?:[A-Za-z_\u0080-\uffff][\w\u0080-\uffff]*)?\$/y;
      tag.lastIndex = at;
      const quote = tag.exec(sql)?.[0];
      if (quote) {
        const end = sql.indexOf(quote, at + quote.length);
        add("text", end < 0 ? sql.length : end + quote.length);
        continue;
      }
    }
    for (const [kind, is] of PIECES[syntax]) {
      is.lastIndex = at;
      if (is.test(sql) && is.lastIndex > at) {
        add(kind, is.lastIndex);
        break;
      }
    }
  }
  return out;
}

/** Its statements, without their comments. */
export function statementPieces(sql: string, syntax?: SqlSyntax): Piece[][] {
  const out: Piece[][] = [[]];
  for (const p of pieces(sql, syntax)) {
    if (p.kind === "code" && p.text === ";") out.push([]);
    else out.at(-1)!.push(p.kind === "note" ? { ...p, kind: "code", text: " " } : p);
  }
  return out.filter((s) => s.some((p) => p.text.trim()));
}
export const statements = (sql: string, syntax?: SqlSyntax): string[] =>
  statementPieces(sql, syntax).map((s) =>
    s
      .map((p) => p.text)
      .join("")
      .trim(),
  );

/**
 * What in `sql` can't be taken back, said as the question asks it: a `DROP` or `TRUNCATE`, and a
 * `DELETE` or `UPDATE` with no `WHERE` (every row). Empty when nothing is.
 */
export function destructive(sql: string, syntax?: SqlSyntax): string[] {
  const found: string[] = [];
  for (const s of statements(sql, syntax)) {
    const head = s.match(/^(?:with\b[\s\S]*?\)\s*)?(drop|truncate|delete|update)\b\s*(\w+)?/i);
    if (!head) continue;
    const verb = head[1].toLowerCase();
    if (verb === "drop") found.push(`drops ${(head[2] ?? "something").toLowerCase()}`);
    else if (verb === "truncate") found.push("truncates a table");
    else if (!/\bwhere\b/i.test(s)) found.push(verb === "delete" ? "deletes every row of a table" : "updates every row of a table");
  }
  return [...new Set(found)];
}

/** A result as CSV (RFC 4180: quoted when it must be; null as empty). */
export function toCsv(columns: string[], rows: (string | null)[][]): string {
  const cell = (v: string | null) => (v === null ? "" : /[",\r\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v);
  return [columns, ...rows].map((r) => r.map(cell).join(",")).join("\r\n") + "\r\n";
}
