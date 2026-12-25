import { accessApi } from "@/lib/access-api";
import { PRODUCT_NAMES } from "@/lib/access-approvals";
import { gatewayApi } from "@/lib/mcp-gateway-api";
import { confirmAction } from "../confirm-dialog";
import { relative } from "./shell";

/** Before a token stops for good: what would notice, as far as its log says. */
export async function askRevoke(g: { id: string; name: string; last_used_at: number | null }): Promise<boolean> {
  let used = "It was never used.";
  if (g.last_used_at !== null) {
    const [last] = await accessApi.audit({ grant: g.id, decision: "allow", limit: 1 }).catch(() => []);
    const what = last ? [last.product && (PRODUCT_NAMES[last.product] ?? last.product), last.action, last.resource].filter(Boolean).join(" · ") : "";
    used = `Last used ${relative(g.last_used_at)}${what && ": " + what}.`;
  }
  return confirmAction(`Revoke ${g.name}? It stops working at once, and can't be brought back. ${used}`, { action: "Revoke", danger: true });
}

/** Keeping an MCP server's calls for `days` deletes the ones that are older: asked where there are any, or nobody can say. */
export async function askOlderCalls(id: string, days: number): Promise<boolean> {
  const older = await gatewayApi.recordingsBefore(id, Date.now() - days * 86_400_000).then((r) => r.records.length, () => null);
  if (older === 0) return true;
  const which = older === null ? "Calls that are older" : older === 1 ? "The one call that's older" : `${older === 200 ? "The 200 or more" : `The ${older}`} calls that are older`;
  return confirmAction(`Keep calls for ${days} ${days === 1 ? "day" : "days"}? ${which} can't be opened any more and ${older === 1 ? "is" : "are"} deleted. That can't be undone.`, { action: "Remove the older ones", danger: true });
}
