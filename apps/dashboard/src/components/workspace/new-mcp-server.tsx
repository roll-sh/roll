import type { Upstream } from "@/lib/mcp-gateway-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { RegisterUpstream, type UpstreamStart } from "../access/mcp-upstream-admin";
import { MakeHead } from "./pick-row";

/**
 * Registering an MCP server in the project (its admins'; docs/mcp.md, "In a project"): MCP &
 * access's own form, at home here. Nothing is offered before a review, so `onMade` goes there.
 */
export function NewMcpServerSheet({ project, start, onClose, onMade }: { project: WorkspaceProject; start?: UpstreamStart; onClose: () => void; onMade: (u: Upstream) => Promise<void> }) {
  return (
    <>
      <MakeHead title="Add an MCP server" sub={`Its tools, for ${project.name}'s agents`} onClose={onClose} />
      <RegisterUpstream popup homes={[{ id: project.id, name: project.name }]} start={start} onCancel={onClose} onMade={onMade} />
    </>
  );
}
