import type { Upstream } from "@/lib/mcp-gateway-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { RegisterUpstream } from "../access/mcp-upstream-admin";
import { MakeHead } from "./pick-row";

/**
 * Registering an MCP server in the project (its admins'; docs/mcp.md, "In a project"): MCP &
 * access's own form, at home here. Nothing is offered before a review, so `onMade` goes there.
 */
export function NewMcpServerSheet({ project, onClose, onMade }: { project: WorkspaceProject; onClose: () => void; onMade: (u: Upstream) => Promise<void> }) {
  return (
    <>
      <MakeHead title="Add an MCP server" sub={`Its tools, for ${project.name}'s agents`} onClose={onClose} />
      <RegisterUpstream popup homes={[{ id: project.id, name: project.name }]} onCancel={onClose} onMade={onMade} />
    </>
  );
}
