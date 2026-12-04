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
