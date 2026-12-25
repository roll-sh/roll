import { useMemo } from "react";
import { appsApi, type Deployment } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { cardHref } from "./address";
import type { Mark } from "./chart";
import { useOpenCard } from "./open";

type Live = { service: string; name: string; id: string; at: number; label: string };
/** More would hide the line they're for. */
const most = 8;

/** When the services that use what's open went live with something new, for its chart. */
export function useDeployMarks(): readonly Mark[] | undefined {
  const { usedBy, project } = useOpenCard();
  const users = usedBy.slice(0, most);
  const { value } = useKnown<Live[]>(users.length ? "deploys of " + users.map((u) => `${u.id}/${u.environment}`).join() : null, {
    every: 60_000,
    // One this person may not read leaves its marks out, and not everybody's.
    read: async () => (await Promise.all(users.map((u) => appsApi.deploys(u.id, u.environment).then((all) => all.flatMap((d) => went(d, u.name)), () => [])))).flat(),
  });
  return useMemo(() => value?.map((l) => ({ at: l.at, label: l.label, href: cardHref(project.id, `service:${l.service}`, { place: "deployments", item: l.id }) })), [value, project.id]);
}
function went(d: Deployment, name: string): Live[] {
  if (!d.finished_at || !["active", "inactive", "superseded"].includes(d.status)) return [];
  const what = d.rollback_of ? "Rolled back" : d.message.split("\n")[0];
  return [{ service: d.service, name, id: d.id, at: d.finished_at / 1000, label: what ? `${name}: ${what}` : name }];
}
