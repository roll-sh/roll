import { onDemand } from "../on-demand";

/**
 * What the canvas's popup opens on, each loaded once the canvas is up and the browser idle, or on
 * first opening: New service brings apps' builds and imports (and four products' clients for an
 * import's links), a repository the picker and code hosting, an MCP server the access client. The
 * canvas's first load is the canvas.
 */
export const MakePopup = onDemand(() => import("./make-popup").then((m) => m.MakePopup));
export const NewServiceSheet = onDemand(() => import("../apps/new-service").then((m) => m.NewServiceSheet));
export const NewRepoSheet = onDemand(() => import("./new-repo").then((m) => m.NewRepoSheet));
export const NewMcpServerSheet = onDemand(() => import("./new-mcp-server").then((m) => m.NewMcpServerSheet));
export const CiSheet = onDemand(() => import("../ci/ci-setup").then((m) => m.CiSetup));
