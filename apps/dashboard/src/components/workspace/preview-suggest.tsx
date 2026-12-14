import { Check, FilePlus2 } from "lucide-react";
import { useEffect, useState } from "react";
import type { Change } from "@/lib/code-api";
import { addPreview } from "@/lib/preview-suggest";
import { previewsApi, type RepoSuggestion } from "@/lib/previews-api";
import { errorText } from "./previews-common";

const btn =
  "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium whitespace-nowrap inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";

/**
 * The `[preview]` roll suggests for the project's repos that have none (`GET …/suggest`), each
 * with "Add this to roll.toml", which opens a change on the repo as you. `only` narrows it to one
 * repo (a preview's sheet). Renders nothing while loading, or when there's nothing to say.
 */
export function SuggestPreview({ projectId, only, compact = false }: { projectId: string; only?: string; compact?: boolean }) {
  const [repos, setRepos] = useState<RepoSuggestion[] | null>(null);
  useEffect(() => {
    let live = true;
    previewsApi.suggest(projectId).then(
      (s) => live && setRepos(s.repos.filter((r) => !only || r.repo === only)),
      () => live && setRepos([]),
    );
    return () => {
      live = false;
    };
  }, [projectId, only]);
  const found = (repos ?? []).filter((r) => r.toml);
  if (!found.length) return null;
  return (
    <div className="space-y-2 text-left">
      {found.map((r) => (
        <Suggestion key={r.repo} s={r} compact={compact} />
      ))}
    </div>
  );
}

function Suggestion({ s, compact }: { s: RepoSuggestion; compact: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<Change | null>(null);
  return (
    <div className="rounded-lg border border-line-2 bg-panel p-2.5 text-[11.5px]">
      {!compact && (
        <p className="text-muted">
          <span className="font-mono text-soft">{s.repo}</span> has no <span className="font-mono">[preview]</span>: roll suggests this, from its files.
        </p>
      )}
      <pre className="mt-1.5 overflow-x-auto rounded-md border border-line bg-canvas px-2 py-1.5 font-mono text-[11px] leading-relaxed text-soft">{s.toml}</pre>
      <p className="mt-1.5 text-subtle">{s.why}</p>
      <div className="mt-2 flex flex-wrap items-center gap-2">
        {made ? (
          <a href={`/${s.repo}/changes/${made.number}`} className="flex items-center gap-1 text-accent hover:underline">
            <Check className="size-3.5" strokeWidth={1.5} />
            Change #{made.number} opened
          </a>
        ) : (
          <button
            type="button"
            className={btn}
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              setError(null);
              try {
                setMade(await addPreview(s));
              } catch (e) {
                setError(errorText(e));
              } finally {
                setBusy(false);
              }
            }}
          >
            <FilePlus2 className="size-3.5" strokeWidth={1.5} />
            Add this to roll.toml
          </button>
        )}
        {error && <span className="text-danger">{error}</span>}
      </div>
    </div>
  );
}
