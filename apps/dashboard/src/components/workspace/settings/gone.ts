import { useMemo } from "react";
import type { AppEvent, DeletedService } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import type { DeletedSearchCluster } from "@/lib/search-api";
import { deletedProjects } from "@/lib/secrets-home";
import type { DeletedProject } from "@/lib/secrets-api";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";

/** Something of the project that was deleted and can still come back whole. */
export type Gone = {
  key: string;
  kind: "service" | "secrets" | "search";
  /** An environment's slug for `secrets`. */
  ref: string;
  name: string;
  /** Both in ms. */
  at: number;
  until: number;
  /** Who did it, as the server names them. */
  by?: string | null;
};

const EVERY = { every: 60_000 };
/**
 * What the project can bring back, the one that goes first on top. Nothing is asked while `on` is false. A database, a bucket or a
 * queue that was deleted is gone, so none of them is ever here.
 */
export function useGone(project: WorkspaceProject, on = true) {
  const { kinds, inventory } = useWorkspace();
  const id = encodeURIComponent(project.id);
  const runs = on && kinds.has("service");
  const appsPath = `/v1/apps/services?project=${id}&deleted=true`;
  const apps = useKnown<DeletedService[]>(runs ? appsPath : null, { ...EVERY, read: () => callQuiet(appsPath) });
  // The list doesn't say who did it, the log does.
  const logPath = `/v1/apps/projects/${id}/activity?action=deleted`;
  const log = useKnown<AppEvent[]>(runs && apps.value?.length ? logPath : null, { ...EVERY, read: () => callQuiet(logPath) });
  const environments = useKnown<DeletedProject[]>(on ? `/v1/secrets/projects/${id}/deleted` : null, { ...EVERY, read: async () => (await deletedProjects()).filter((d) => d.project === project.id && d.environment) });
  // Its card stays on the canvas, which is how it's known to be this project's.
  const lost = project.resources.filter((r) => r.kind === ("search" satisfies ResourceKind) && !inventory.has(resourceKey(r))).map((r) => r.ref);
  const searchPath = "/v1/search/clusters?deleted=true";
  const searches = useKnown<DeletedSearchCluster[]>(on && kinds.has("search") && lost.length ? searchPath : null, { ...EVERY, read: () => callQuiet(searchPath) });

  const mine = lost.join();
  const all = useMemo(() => {
    const by = new Map((log.value ?? []).map((e) => [e.service, e.data.actor as string | null | undefined] as const).reverse());
    const its = new Set(mine.split(","));
    return [
      ...(apps.value ?? []).map((s): Gone => ({ key: "service:" + s.id, kind: "service", ref: s.id, name: s.name, at: s.deleted_at, until: s.purge_at, by: by.get(s.id) })),
      ...(environments.value ?? []).map((e): Gone => ({ key: "secrets:" + e.environment, kind: "secrets", ref: e.environment!, name: e.environment!, at: e.deleted_at, until: e.purge_at, by: e.deleted_by })),
      ...(searches.value ?? []).filter((c) => its.has(c.id)).map((c): Gone => ({ key: "search:" + c.id, kind: "search", ref: c.id, name: c.name, at: c.deleted_at * 1000, until: c.purge_at * 1000 })),
    ].sort((a, b) => a.until - b.until);
  }, [apps.value, log.value, environments.value, searches.value, mine]);
  const asked = [runs && apps, on && environments, on && lost.length > 0 && kinds.has("search") && searches].filter((k) => !!k);
  return {
    all,
    /** Which of them couldn't be asked. */
    failed: asked.some((k) => !k.value && k.error),
    known: asked.every((k) => k.value || k.error),
    again: () => Promise.all(asked.map((k) => k.again())),
  };
}
