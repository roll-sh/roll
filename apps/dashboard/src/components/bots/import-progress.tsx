import { Check } from "lucide-react";
import type { RepoImport } from "@/lib/bots-api";

/** How an import is going, as the stream says it: importing (commits so far), imported, or why it failed. */
export function ImportProgress({ imp }: { imp: RepoImport }) {
  if (imp.state === "error")
    return (
      <span className="truncate text-danger">{imp.error ?? "The import failed"}</span>
    );
  if (imp.state === "done")
    return (
      <span className="inline-flex items-center gap-1 text-muted">
        <Check aria-hidden strokeWidth={1.5} className="size-3.5" />
        Imported
      </span>
    );
  return <span className="shimmer tabular-nums">{imp.total ? `Importing ${imp.commits.toLocaleString()} of ${imp.total.toLocaleString()} commits` : imp.commits ? `Importing · ${imp.commits.toLocaleString()} commits` : "Importing"}</span>;
}
