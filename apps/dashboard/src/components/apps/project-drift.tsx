import { FileText } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { appsApi, type Service } from "@/lib/apps-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";

/** At most this many of the project's repos are read for a project file. */
const MAX_REPOS = 3;

export interface Drift {
  repo: string;
  /** What the repo's root roll.toml declares that the project doesn't have, by name. */
  missing: string[];
}

/**
 * What the project's repos' root roll.toml files declare (`[apps.*]`, `[databases.*]`) that the
 * project doesn't have yet (Render's Blueprint sync): read with the import a "deploy to roll"
 * link uses, by name, at each repo's default branch. Nothing is made here: the pill opens that
 * import's plan and Apply. A repo with no project file says nothing. `services` are the project's,
 * as the page polls them (`useProjectServices`): this reads none of its own.
 */
export function useProjectDrift(project: WorkspaceProject, services: Service[] | null): Drift[] {
  const ws = useWorkspace();
  const [drift, setDrift] = useState<Drift[]>([]);
  // What the drift is read from, as keys: it's read again only when one of them changes, not on
  // every poll of the services or as the canvas's cards come in.
  const repos = services ? [...new Set(services.flatMap((s) => (s.source.kind === "repo" ? [s.source.repo] : [])))].slice(0, MAX_REPOS).join("\n") : null;
  const names = services ? services.map((s) => s.name).sort().join("\n") : "";
  // The project's databases by kind and name, as the import matches them.
  const dbs = project.resources
    .map((r) => ws.inventory.get(resourceKey(r)))
    .flatMap((v) => (v ? [`${v.kind}:${v.name}`] : []))
    .sort()
    .join("\n");
  useEffect(() => {
    if (!repos) return setDrift([]);
    let alive = true;
    (async () => {
      // A product that's off or a read that fails says nothing, never an error on the page.
      try {
        const have = new Set(names.split("\n"));
        const dbHave = new Set(dbs.split("\n"));
        const out: Drift[] = [];
        for (const repo of repos.split("\n")) {
          const imp = await appsApi.importProject({ repo }).catch(() => null);
          if (!imp) continue;
          const missing = [...Object.keys(imp.apps).filter((n) => !have.has(n)), ...Object.entries(imp.databases).filter(([n, d]) => !dbHave.has(`${d.kind}:${n}`)).map(([n]) => n)];
          if (missing.length) out.push({ repo, missing });
        }
        if (alive) setDrift(out);
      } catch {
        if (alive) setDrift([]);
      }
    })();
    return () => {
      alive = false;
    };
  }, [repos, names, dbs]);
  return drift;
}

export const driftHref = (d: Drift, project: string) => `/dashboard/deploy?repo=${encodeURIComponent(d.repo)}&project=${encodeURIComponent(project)}`;

/** The project's drift, in its header: each opens its repo's import, applied to this project. */
export function ProjectDrift({ project, drift }: { project: string; drift: readonly Drift[] }) {
  return (
    <>
      {drift.map((d) => (
        <Link
          key={d.repo}
          href={driftHref(d, project)}
          className="flex h-7 items-center gap-1.5 rounded-md px-2 text-[13px] whitespace-nowrap text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
          title={`${d.missing.join(", ")}: in ${d.repo}'s roll.toml and not here yet`}
        >
          <FileText className="size-3.5" strokeWidth={1.5} />
          {d.missing.length === 1 ? "1 change" : `${d.missing.length} changes`}
          <span className="-ml-0.5 max-md:hidden">in roll.toml</span>
        </Link>
      ))}
    </>
  );
}
