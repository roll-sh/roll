import { previewsApi } from "@/lib/previews-api";
import { SqlConsole } from "../sql-console";

/** SQL on a preview's Postgres branch from its sheet (Neon's SQL editor per branch): the
 * Databases page's console, run as the branch's own role on the preview's masked copy, writes
 * and all. `resource` is `kind:parent`; `name` the parent's as the sheet shows it. */
export function BranchSql({ previewId, resource, name }: { previewId: string; resource: string; name: string }) {
  return (
    <SqlConsole
      scope={`${previewId}:${resource}`}
      target={name}
      first="select * from information_schema.tables where table_schema = 'public';"
      run={(sql) => previewsApi.query(previewId, resource, sql)}
      className="mt-1.5 flex min-w-0 flex-col overflow-hidden rounded-lg border border-line-2 bg-canvas"
    />
  );
}
