import { useMemo } from "react";
import { PRODUCTION } from "@/lib/apps-services";
import { useProjectCan } from "@/lib/project-can";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { canOf } from "../page";
import { useApp } from "./data";
import { useHand } from "./desk";
import { GoBack } from "./go-back";
import type { Fix } from "./model";
import { SizeBack } from "./size-back";

/**
 * What takes a problem back, with the question that belongs to it, for wherever a problem is told besides the app's own
 * page. It reads what it needs by itself, and is nothing for whoever may not and for what's only a place to look at.
 */
export function Repair({ project, service, env = PRODUCTION, fix }: { project: WorkspaceProject; service: string; env?: string; fix: Fix }) {
  const { said } = useProjectCan(project);
  const can = useMemo(() => canOf("service", project.role, said, "service:" + service), [project.role, said, service]);
  const hand = useHand(useApp(service, env, project.id), project.id, can);
  const { app, rights } = hand;
  // One that's gone by now shows another one's numbers, which this fix isn't for.
  if (!rights.deploy || !app.env.value || app.name !== env) return null;
  if (fix.do === "size") return rights.service ? <SizeBack desk={hand} fix={fix} /> : null;
  const to = fix.do === "back" ? app.deploys.value?.find((d) => d.id === fix.to) : undefined;
  return to ? (
    <GoBack desk={hand} to={to} main>
      {fix.name}
    </GoBack>
  ) : null;
}
