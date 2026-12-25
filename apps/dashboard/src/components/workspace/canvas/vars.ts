import { useEffect, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import type { Edge } from "./geometry";

const known = new Map<string, Map<string, string[]>>();
const asking = new Set<string>();
/** What a service's links give it changed: asked again when somebody next looks. */
export const forgetVars = (service: string) => void known.delete("service:" + service);

/**
 * The names of the variables a connection gives, never what's in them. The list of services doesn't say, so
 * it's asked once for the one service somebody points at, or whose line they do: a canvas of a
 * hundred cards asks for nothing.
 */
export function useVars(front: readonly Edge[], about?: string) {
  const [, again] = useState(0);
  const service = about?.startsWith("service:") ? about : !about && front.length === 1 ? front[0][0] : "";
  useEffect(() => {
    if (!service.startsWith("service:") || known.has(service) || asking.has(service)) return;
    asking.add(service);
    appsApi
      .links(service.slice("service:".length))
      .then(
        (links) => {
          known.set(service, new Map(links.map((l) => [l.kind + ":" + l.ref, l.vars])));
          again((n) => n + 1);
        },
        () => {},
      )
      .finally(() => asking.delete(service));
  }, [service]);
  return ([from, to]: Edge) => known.get(from)?.get(to);
}
