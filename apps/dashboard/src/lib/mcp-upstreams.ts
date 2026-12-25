/**
 * The part of the MCP gateway client every page carries: the upstreams the projects sidebar,
 * Home and the canvas list (`workspace-resources.ts`). A bundle keeps a module whole, so this is
 * its own file: `mcp-gateway-api.ts`, the rest of the client, loads with the MCP pages. It
 * re-exports this, and `gatewayApi` holds the call too.
 */

import type { Upstream } from "./mcp-gateway-api";
import { call } from "./roll-api";

export const upstreamsApi = {
  /** The upstreams the caller reaches: every one for the operator; for a person, the deployment's
   *  `oauth` ones and their projects' (only `project`'s, when it's given).
   *  A rolld from before `tools` was answered (a tab open across a deploy) lists none. */
  upstreams: async (project?: string) =>
    (await call<Upstream[]>("GET", project ? `/v1/mcp/upstreams?project=${encodeURIComponent(project)}` : "/v1/mcp/upstreams")).map((u): Upstream => ({ ...u, tools: u.tools ?? [] })),
};

/** How it is for whoever looks: the same words on its card and on its page. Only its page asks the outside server, so only it knows of one that's `silent`. */
export function standingOf(u: Upstream, silent = false): { says: string; tone: "good" | "quiet" | "bad" } {
  const mine = u.connection;
  if (!u.reviewed_at) return { says: "Not set up", tone: "quiet" };
  if (u.auth === "oauth" && mine !== undefined) {
    if (!mine) return { says: "Not signed in", tone: "quiet" };
    if (mine.state === "reconnect") return { says: "Sign in again", tone: "bad" };
  }
  if (silent) return { says: "Doesn't answer", tone: "bad" };
  return u.auth === "oauth" && mine ? { says: "You're signed in", tone: "good" } : { says: "Ready", tone: "good" };
}
