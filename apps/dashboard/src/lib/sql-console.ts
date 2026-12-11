/**
 * The Postgres console's pieces with no React: what its history keeps (never a password typed into
 * a statement), which statements ask before they run (Supabase's SQL editor's destructive check),
 * and a result as CSV.
 */

/** A statement as the history keeps it: a password literal (`PASSWORD '…'`, `ENCRYPTED PASSWORD
 *  '…'`, a connection string's `password=…`, a URI's `user:secret@`) is left out. */
export function redactSql(sql: string): string {
  return sql
    .replace(/(\bpassword\s+)('(?:[^']|'')*'|\$(\w*)\$[\s\S]*?\$\3\$)/gi, "$1'…'")
    .replace(/(\bpassword\s*=\s*)('(?:[^']|'')*'|[^\s;'"]+)/gi, "$1…")
    .replace(/(\w+:\/\/[^:/\s@'"]+:)[^@\s'"]+@/g, "$1…@");
}

/** The statements in `sql`, roughly (split on `;` outside quotes, dollar quotes and comments). */
function statements(sql: string): string[] {
  const out: string[] = [];
  let cur = "";
  for (let i = 0; i < sql.length; i++) {
    const c = sql[i];
    if (c === "'" || c === '"') {
      const end = sql.indexOf(c, i + 1);
      const to = end === -1 ? sql.length : end + 1;
      cur += sql.slice(i, to);
      i = to - 1;
    } else if (c === "-" && sql[i + 1] === "-") {
      const end = sql.indexOf("\n", i);
      i = end === -1 ? sql.length : end;
    } else if (c === "/" && sql[i + 1] === "*") {
      const end = sql.indexOf("*/", i + 2);
      i = end === -1 ? sql.length : end + 1;
    } else if (c === "$") {
      const tag = sql.slice(i).match(/^\$(\w*)\$/);
      if (!tag) {
        cur += c;
        continue;
      }
      const end = sql.indexOf(tag[0], i + tag[0].length);
      const to = end === -1 ? sql.length : end + tag[0].length;
      cur += sql.slice(i, to);
      i = to - 1;
    } else if (c === ";") {
      out.push(cur);
      cur = "";
    } else cur += c;
  }
  out.push(cur);
  return out.map((s) => s.trim()).filter(Boolean);
}

/**
 * What in `sql` can't be taken back, said as the question asks it: a `DROP` or `TRUNCATE`, and a
 * `DELETE` or `UPDATE` with no `WHERE` (every row). Empty when nothing is.
 */
export function destructive(sql: string): string[] {
  const found: string[] = [];
  for (const s of statements(sql)) {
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
