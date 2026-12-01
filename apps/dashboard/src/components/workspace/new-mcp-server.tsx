import type { Upstream } from "@/lib/mcp-gateway-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { RegisterUpstream } from "../access/mcp-upstream-admin";
import { Head } from "./inspector";
import { KindTile } from "./kind";

/**
 * Registering an MCP server in the project (its admins'; docs/mcp.md, "In a project"): MCP &
 * access's own form, at home here. Nothing is offered before a review, so `onMade` goes there.
 */
export function NewMcpServerSheet({ project, onClose, onMade }: { project: WorkspaceProject; onClose: () => void; onMade: (u: Upstream) => Promise<void> }) {
  return (
    <>
      <Head tile={<KindTile kind="mcp_upstream" size={30} />} title="Add an MCP server" sub="Its tools, for this project's agents" onClose={onClose} />
      <div className="flex-1 overflow-y-auto border-t border-line [scrollbar-width:none]">
        <RegisterUpstream homes={[{ id: project.id, name: project.name }]} onCancel={onClose} onMade={onMade} />
      </div>
    </>
  );
}
