import { useEffect, useRef } from "react";
import type { NotifyTarget, OpenAlert, Silence } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import type { Desk } from "./desk";

/** What was wrong and is over, for 30 days. `since`: not all of it was read, only back to then. */
export type Past = { all: OpenAlert[]; since?: number };
const PAGE = 100;
/** The server answers for the whole project, a hundred at a time. */
async function readPast(path: string, service: string, environment: string): Promise<Past> {
  const all: OpenAlert[] = [];
  for (let page = 0; page < 5; page++) {
    const before: number | undefined = all.at(-1)?.seq;
    const more = await callQuiet<OpenAlert[]>(`${path}?state=closed&limit=${PAGE}${before === undefined ? "" : `&before=${before}`}`);
    all.push(...more);
    if (more.length < PAGE) return { all: all.filter((a) => a.service === service && a.environment === environment) };
  }
  return { all: all.filter((a) => a.service === service && a.environment === environment), since: all.at(-1)!.opened_at };
}

/** What only this place reads. None of it wakes the app. */
export function useAlerts({ app, project }: Desk) {
  const path = `/v1/apps/projects/${encodeURIComponent(project.id)}`;
  const past = useKnown<Past>(app.at && `past of ${app.at}`, { every: 120_000, read: () => readPast(`${path}/alerts`, app.id, app.name) });
  const quiet = useKnown<Silence[]>(app.at && `${app.at}/silences`, { every: 60_000, read: () => callQuiet(`${app.at}/silences`) });
  const told = useKnown<NotifyTarget[]>(`${path}/notifications`, { every: 120_000, read: () => callQuiet(`${path}/notifications`) });
  // One that ends goes from the open ones to those.
  const open = app.alerts.value?.filter((a) => a.service === app.id && a.environment === app.name);
  const ids = open?.map((a) => a.id).join();
  const was = useRef(ids);
  const again = useRef(past.again);
  again.current = past.again;
  useEffect(() => {
    if (was.current !== undefined && was.current !== ids) void again.current();
    was.current = ids;
  }, [ids]);
  return { open, past, quiet, told };
}
export type Alerts = ReturnType<typeof useAlerts>;
