import { RotateCw } from "lucide-react";
import { useState } from "react";
import { codeApi, type Repo } from "@/lib/code-api";

/**
 * "Retry import" for a repo whose import from its host failed: it starts again from what the last
 * attempt stored, and `onDone` gets the repo back with `import.state` "importing". A refusal (who
 * doesn't manage the repo, a disconnected one) is said beside the button.
 */
export function RetryImport({ repo, onDone, className }: { repo: Repo; onDone: (r: Repo) => void; className: string }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const retry = async () => {
    setBusy(true);
    setError(null);
    try {
      onDone(await codeApi.retryImport(repo.full_name));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <button type="button" onClick={retry} disabled={busy} className={className}>
        <RotateCw strokeWidth={1.5} className={`size-3.5 ${busy ? "animate-spin motion-reduce:animate-none" : ""}`} />
        Retry import
      </button>
      {error && (
        <span role="alert" className="min-w-0 truncate text-[11.5px] text-danger" title={error}>
          {error}
        </span>
      )}
    </>
  );
}
