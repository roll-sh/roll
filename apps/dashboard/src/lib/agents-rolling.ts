/** What agents are doing now, as every page counts it: apart from `agents-graph.ts`, which only a canvas needs. */

import { isBusy, type Request, type Thread } from "./agents-api";
import { pendingRequests, stranded, type AgentsData } from "./agents-store";

/** Everything the "rolling" popover lists: busy threads and the requests waiting on someone. */
export interface Rolling {
  busy: Thread[];
  requests: Request[];
}

/** A thread on a machine that went offline is in neither: nothing there moves until it's back. */
export function rolling(data: AgentsData): Rolling {
  const busy: Thread[] = [];
  for (const r of data.threads.values()) if (isBusy(r.value.status) && r.value.archived_at === null && !stranded(data, r.value.id)) busy.push(r.value);
  busy.sort((a, b) => b.updated_at - a.updated_at);
  return { busy, requests: pendingRequests(data).filter((q) => !stranded(data, q.thread)) };
}
