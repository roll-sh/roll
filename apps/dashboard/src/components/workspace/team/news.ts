import { useMemo } from "react";
import { useSession } from "@/lib/accounts-session";
import { appsApi, type AppEvent, type Service } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { workspaceApi, type WorkspaceEvent, type WorkspaceProject } from "@/lib/workspace-api";
import { bareDeploy, type Deploy } from "../../resource/service/data";
import { deployedSince, EVENTS, newsOf, ofAudit, ofDeploys, ofEvents } from "./did";
import { useRuns } from "./runs";
import { useVisit } from "./visit";

const PAGE = 200;
const EVERY = 60_000;
/** The last `limit` of the project's own events before `seq`, or before now. */
export async function eventsBefore(project: string, seq: number | null, limit = PAGE): Promise<{ events: WorkspaceEvent[]; oldest: number }> {
  const end = seq ?? (await workspaceApi.events(project, { latest: true })).next + 1;
  const after = Math.max(0, end - 1 - limit);
  const { events } = end > 1 ? await workspaceApi.events(project, { after, limit, kinds: EVENTS }) : { events: [] };
  return { events: events.filter((e) => e.seq < end), oldest: after + 1 };
}

/** The handle of who looks, for their own face. */
export function useMyHandle() {
  const session = useSession();
  return session.status === "signed_in" ? session.user.handle : undefined;
}
/** Who looks, as the server names whoever did something: an admin too by their own id. */
export function useMe() {
  const session = useSession();
  return session.status === "signed_in" ? session.user.id : undefined;
}

/** What others changed since this person was here before. Nothing is asked on a first visit. */
export function useNews(project: WorkspaceProject) {
  const me = useMe();
  const visit = useVisit(me, project.id);
  const { since } = visit;
  const have = useRuns();
  const on = since !== undefined;
  const runs = on && !!have;
  const apps = `/v1/apps/projects/${encodeURIComponent(project.id)}`;
  const audit = useKnown<AppEvent[]>(runs ? `${apps}/activity?limit=${PAGE}` : null, { every: EVERY });
  const events = useKnown<WorkspaceEvent[]>(on ? `/v1/workspace/projects/${encodeURIComponent(project.id)}/events?last` : null, { every: EVERY, read: () => eventsBefore(project.id, null).then((p) => p.events) });
  const services = useKnown<Service[]>(runs ? `${apps}/services` : null, { every: EVERY, read: () => appsApi.services(project.id) });
  const which = on && services.value ? deployedSince(services.value, since) : [];
  const ids = which.map((s) => `${s.id}@${s.environments.map((e) => e.active?.id).join()}`).join(" ");
  const deploys = useKnown<{ all: Deploy[]; unheard: string[] }>(ids ? `deploys: ${ids}` : null, {
    read: async () => {
      const asked = await Promise.all(which.map((s) => appsApi.serviceDeploys(s.id).then((all) => ({ all: all.filter((d) => !s.environments.find((e) => e.name === d.environment)?.ephemeral).map(bareDeploy) }), () => ({ not: s.name }))));
      return { all: asked.flatMap((a) => ("all" in a ? a.all : [])), unheard: asked.flatMap((a) => ("not" in a ? [a.not] : [])) };
    },
  });
  const cards = useMemo(
    () => (since === undefined ? [] : newsOf([...(audit.value ?? []).map(ofAudit), ...ofEvents(events.value ?? []), ...ofDeploys(deploys.value?.all ?? [])], since, me)),
    [since, me, audit.value, events.value, deploys.value],
  );
  return {
    since,
    cards,
    /** Changed after they last looked at the list. */
    unseen: cards.filter(([, all]) => all[0].at > (visit.looked ?? 0)).length,
    look: visit.look,
    /** What couldn't be asked, so something may be missing. */
    unheard: [...((audit.error && !audit.value) || (services.error && !services.value) ? ["the apps"] : []), ...(events.error && !events.value ? ["the project's people and cards"] : []), ...(deploys.value?.unheard ?? [])],
    again: () => void Promise.all([audit, events, services, deploys].map((k) => k.again())),
  };
}
