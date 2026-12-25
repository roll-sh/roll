import { statementPieces } from "@/lib/sql-console";

/**
 * Before SQL that looks like it only reads: Postgres refuses it any change. The session itself is read
 * only first, and that's committed: what ends the transaction, a `commit` or a `rollback` nobody saw in
 * there, goes on in one that's read only too.
 *
 * `/query` has a `read_only` of its own, on a role that can't write, which would be better. It can't be
 * used here yet: a project's people are refused it (MEMBERS_READ_ONLY_SQL), it takes one statement at a
 * time, and row policies leave out rows for that role without a word. `look` uses it for the operator.
 */
export const READ_ONLY = "begin; set default_transaction_read_only = on; commit; begin transaction read only;\n";
/** Results of its own it answers before what was asked. */
export const READ_ONLY_RESULTS = 4;

/** What a read-only transaction doesn't stop: it's done elsewhere, or to somebody else's session. */
const ELSEWHERE = /^(dblink\w*|pg_(terminate|cancel)_backend|pg_notify|pg_reload_conf|pg_logical_emit_message|pg_stat\w*_reset\w*|set_config)$/;

/** Statements that only read, by how they start and what's in them. Postgres has the last word on the rest. */
export function onlyReads(sql: string): boolean {
  const all = statementPieces(sql);
  return (
    all.length > 0 &&
    all.every((s) => {
      const words = s.map((p) => (p.kind === "text" || p.text.startsWith('"') ? " x " : p.text)).join("");
      // Only planned, whatever it is.
      if (/^\s*explain\b/i.test(words) && !/\banaly[sz]e\b/i.test(words)) return true;
      return (
        /^[\s(]*(select|table|values|with|show|explain)\b/i.test(words) &&
        !/\b(insert|update|delete|merge|into|create)\b/i.test(words) &&
        !s.some((p) => p.kind === "name" && ELSEWHERE.test(p.text.replaceAll('"', "").toLowerCase()))
      );
    })
  );
}
