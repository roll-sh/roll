import { useMemo } from "react";
import type { EnvironmentSummary, Service } from "@/lib/apps-api";
import { deployStatus, env as envPath, svc } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import type { Secret } from "./data";

export type User = Pick<Service, "id" | "name"> & { environments: Pick<EnvironmentSummary, "name" | "needs_deploy" | "active" | "latest" | "frozen">[] };

/**
 * The project's services, which start with the top folder's secrets of the environment they run in.
 * roll apps' own records: nothing is woken and no value is read.
 */
export function useServices(project: WorkspaceProject) {
  const ids = useMemo(() => project.resources.flatMap((r) => (r.kind === "service" ? [r.ref] : [])).sort(), [project.resources]);
  return useKnown<User[]>(ids.length ? `/v1/apps/services?of=${ids.join()}` : null, {
    every: 30_000,
    read: async () => {
      const all = await Promise.allSettled(ids.map((id) => callQuiet<Service>(svc(id))));
      return all.flatMap((a) => (a.status === "fulfilled" ? [{ id: a.value.id, name: a.value.name, environments: a.value.environments.filter((e) => !e.ephemeral).map(({ name, needs_deploy, active, latest, frozen }) => ({ name, needs_deploy, active, latest, frozen })) }] : []));
    },
  });
}
/** Whether an environment can be made with the project's apps: it has some, and this person isn't refused them. */
export function useHasApps(project: WorkspaceProject) {
  const runs = useWorkspace().kinds.has("service");
  return runs && project.resources.some((r) => r.kind === "service");
}

/** Whose: every service's from the top folder, one service's own from its folder. What reads another folder isn't known here. */
export const readers = (services: readonly User[], path: string, envs: readonly string[]) =>
  services.filter((s) => (path === "/" || path === `/services/${s.id}`) && s.environments.some((e) => envs.includes(e.name)));

/** Where a service still runs with what the secret was before: it changed there after the live deploy began, and no newer one is on its way. */
export const behind = (u: User, s: Pick<Secret, "cells">) =>
  u.environments.filter((e) => e.needs_deploy && e.active && (s.cells[e.name]?.updated_at ?? 0) > e.active.created_at && !(e.latest && deployStatus(e.latest.status).tone === "busy"));

/** Which of them deploy by themselves when a secret changes (off unless somebody turned it on); asked for by an open form. */
export function useFollowers(services: readonly User[], envs: readonly string[]) {
  const pairs = services.flatMap((s) => s.environments.filter((e) => envs.includes(e.name)).map((e) => [s.id, e.name] as const));
  return useKnown<string[]>(pairs.length ? `/v1/apps/services?following=${pairs.join(";")}` : null, {
    read: async () => {
      const all = await Promise.allSettled(pairs.map(([id, env]) => callQuiet<{ redeploy_on_secrets?: boolean }>(envPath(id, env))));
      return [...new Set(pairs.filter((_, i) => { const a = all[i]; return a.status === "fulfilled" && a.value.redeploy_on_secrets; }).map(([id]) => id))];
    },
  });
}
