import type { DeletedService } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { loadWorkspace } from "@/lib/workspace-store";
import { showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { recoverProject } from "@/lib/secrets-home";
import { workspaceApi, type DeletedProjects } from "@/lib/workspace-api";
import { settingsHref } from "./settings/open";
import { few } from "./settings/words";

const DELETED = "/v1/workspace/deleted";
/** Null: this server has only roll secrets' own way, for a project that had Secrets (`recoverProject`). */
const deleted = () =>
  callQuiet<DeletedProjects>(DELETED).catch((e) => {
    if (e instanceof ApiError && (e.status === 404 || e.status === 403)) return null;
    throw e;
  });
export const useDeletedProjects = () => useKnown<DeletedProjects | null>(DELETED, { every: 60_000, read: deleted });

export const projectHref = (id: string) => `/dashboard/projects/${encodeURIComponent(id)}`;

/** Brings a deleted project back and says so: under a new name (`as`) where its own is taken, or the way a server without `/v1/workspace/deleted` has (`old`). */
export async function bringProjectBack({ id, name }: { id: string; name: string }, open: (href: string) => void, { as, old }: { as?: string; old?: boolean } = {}) {
  const [now, left] = await toDo(`Bring back ${name}`, () => (old ? recoverProject(id).then((r) => [r.name, r.rotation_failed] as const) : workspaceApi.restore(id, as).then((r) => [r.project.name, r.rotation_failed] as const)));
  // An app that went with it isn't back by itself, and only here is there a way to it.
  const [apps] = await Promise.all([callQuiet<DeletedService[]>(`/v1/apps/services?project=${encodeURIComponent(id)}&deleted=true`).then((all) => all.map((s) => s.name), () => []), loadWorkspace()]);
  const more = left.length ? `. ${few(left)} still ${left.length === 1 ? "needs" : "need"} a new value` : apps.length ? `. ${few(apps)} can still be brought back too` : "";
  showNotice({
    text: `${now} is back${more}`,
    error: left.length > 0,
    action: !left.length && apps.length ? { label: "See them", run: () => open(settingsHref(id, "deleted")) } : { label: "Open it", run: () => open(projectHref(id)) },
  });
}
