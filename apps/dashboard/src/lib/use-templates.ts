import { useMemo } from "react";
import { appsApi, type Region } from "./apps-api";
import { useKnown } from "./known";
import { TEMPLATES, type Template } from "./templates";
import { useWorkspace } from "./workspace-store";

/** The templates that run where there's no disk (a database made from one keeps its data on it), or no Postgres for this person. */
export const runnable = ({ disks, postgres }: { disks: boolean; postgres: boolean }): Template[] => TEMPLATES.filter((t) => (disks || !/^(volume|template)\s*=/m.test(t.rollToml)) && (postgres || !/^kind\s*=\s*"postgres"/m.test(t.rollToml)));

/** The templates this roll can run for this person. All of them until it has said what it has. */
export function useTemplates(): Template[] {
  const { off } = useWorkspace();
  const { value } = useKnown<Region[]>("/v1/apps/regions", { read: appsApi.regions });
  const [disks, postgres] = [value?.find((r) => r.default)?.disks !== false, !off?.has("postgres")];
  return useMemo(() => runnable({ disks, postgres }), [disks, postgres]);
}
