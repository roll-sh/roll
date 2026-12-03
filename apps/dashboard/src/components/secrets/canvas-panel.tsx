import { ExternalLink, KeyRound, Lock, X } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import type { Search } from "@/lib/search";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { SkeletonList } from "../loading";
import { EnvView } from "./env-view";
import { secretsHref, SecretsScope, useSecretsScope } from "./secrets-page";
import { button, ErrorNote } from "./ui";

/**
 * The project's secrets, edited where the canvas is: one environment at a time (its tabs across
 * the top), with the same editor the Secrets page has (add, edit in place, reveal, paste a .env,
 * link a resource, history). Where it is (environment, folder, tab) is the panel's own, never the
 * URL's. Health, compare, access and the rest stay on the page, a click away.
 */
export function SecretsCanvasPanel({ project, initial, onClose, onWrite }: { project: WorkspaceProject; initial: Search; onClose: () => void; onWrite: () => void }) {
  const [search, setSearch] = useState<Search>(initial);
  const { ctx, overview } = useSecretsScope(project, search, (next) => setSearch(next), onWrite);
  const { standard, envs } = ctx;
  // The one asked for; else development (where a first secret goes), else the first.
  const env = envs.find((e) => e.slug === search.env) ?? standard.find((e) => e.slug === "development") ?? standard[0];
  const total = standard.reduce((n, e) => n + e.secrets, 0);
  const tab = (on: boolean) =>
    `flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12.5px] tracking-[-0.01em] transition-colors duration-150 ${on ? "bg-fg/[0.08] font-[510] text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"}`;
  return (
    <SecretsScope ctx={ctx}>
      {/* One row: what this is, which environment, the way to the rest, close. */}
      <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-line pr-2.5 pl-3">
        <span className="grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
          <KeyRound className="size-3.5" />
        </span>
        <h2 className="shrink-0 text-[14px] font-semibold tracking-[-0.025em]" title={overview.data ? `${total} ${total === 1 ? "value" : "values"} in ${standard.length} environments, sealed and never shown until you reveal one` : undefined}>
          Secrets
        </h2>
        <nav className="ml-1 flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Environments">
          {standard.map((e) => (
            <button key={e.slug} type="button" onClick={() => setSearch({ env: e.slug, path: search.path })} aria-current={env?.slug === e.slug ? "page" : undefined} className={tab(env?.slug === e.slug)} title={`${e.name} (${e.slug})${e.protected ? ", protected" : ""}`}>
              {e.protected && <Lock className="size-3.5 text-muted" aria-label="protected" />}
              {e.name}
              <span className={`font-mono text-[10.5px] tabular-nums ${env?.slug === e.slug ? "text-muted" : "text-subtle"}`}>{e.secrets}</span>
            </button>
          ))}
        </nav>
        <Link href={secretsHref(project.id, env ? { env: env.slug, path: search.path } : {})} className="flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-[11.5px] whitespace-nowrap text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg" title="Health, compare, access, syncs and audit: the whole Secrets page">
          Everything <ExternalLink className="size-3.5" />
        </Link>
        <button onClick={onClose} aria-label="Close" className="grid size-7 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-3.5" />
        </button>
      </div>
      <div className="relative min-h-0 flex-1 overflow-y-auto">
        {overview.error && !overview.data ? (
          <div className="m-4 flex flex-wrap items-start gap-2">
            <ErrorNote error={`Secrets didn't load: ${overview.error}`} className="min-w-0 flex-1" />
            <button className={button} onClick={overview.reload}>
              Try again
            </button>
          </div>
        ) : !overview.data ? (
          <div aria-busy="true" className="skeleton-in p-4">
            <span className="sr-only" role="status">
              Loading
            </span>
            <SkeletonList rows={5} tile={false} />
          </div>
        ) : env ? (
          <EnvView key={env.slug} env={env} compact />
        ) : (
          <p className="p-4 text-[12.5px] text-muted">{project.name} has no environments yet.</p>
        )}
      </div>
    </SecretsScope>
  );
}
