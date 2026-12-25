/**
 * The Tasks servers of this roll, for the canvas and the page of one. In a file of its own: every page
 * carries this list, and `tasks-api.ts` only the ones that show what's in a server.
 */

import { noRoute, notOpen } from "./not-open";
import { call, callQuiet } from "./roll-api";

export interface TasksServer {
  id: string;
  name: string;
  /** Only its project's admins open what it holds, get its keys and change it. */
  protected: boolean;
  /** Where its API is: `/t/<id>/v1/tasks`, or `/v1/tasks` for `default`, which is the operator's own. */
  path: string;
  /** The one a preview made it beside. */
  parent?: string;
  made_by?: string;
  /** Unix ms. Unknown for one from before there was a list. */
  created_at?: number;
}

export const TASKS_SERVERS = "/v1/tasks/servers";
const one = (id: string) => `${TASKS_SERVERS}/${encodeURIComponent(id)}`;

// A server from before there was a list of them has only their ids, for roll's own admins. This goes
// once every server has the list.
const TENANTS = "/_roll/tenants";
const old = (id: string): TasksServer => ({ id, name: id, protected: false, path: id === "default" ? "/v1/tasks" : `/t/${id}/v1/tasks` });
/** Whoever was refused as no admin of roll's is refused there too, so isn't asked for a token. */
const older = (e: unknown) => {
  if (notOpen(e) || !noRoute(e)) throw e;
};

export const tasksServersApi = {
  list: () =>
    callQuiet<TasksServer[]>(TASKS_SERVERS).catch(async (e) => {
      older(e);
      return (await callQuiet<{ tenants: string[] }>(TENANTS)).tenants.map(old);
    }),
  get: (id: string) => callQuiet<TasksServer>(one(id)),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  create: (name: string, projectId?: string) =>
    call<TasksServer>("POST", TASKS_SERVERS, { name }, projectId ? { "x-roll-project": projectId } : undefined).catch(async (e) => {
      older(e);
      // Its answer has a token too, which goes no further than this.
      return old((await call<{ id: string }>("POST", TENANTS, { id: name })).id);
    }),
  change: (id: string, to: { name?: string; protected?: boolean }) => call<TasksServer>("PATCH", one(id), to),
  /** With everything in it, for good. */
  remove: (id: string) =>
    call<void>("DELETE", one(id)).catch((e) => {
      older(e);
      return call<void>("DELETE", `${TENANTS}/${encodeURIComponent(id)}`);
    }),
};
