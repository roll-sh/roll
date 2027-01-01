import { MoreHorizontal } from "lucide-react";
import { KIND_LABEL, type ResourceView } from "@/lib/workspace-resources";
import { useSession } from "@/lib/accounts-session";
import { noticeFailed } from "@/lib/notice";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import { useWorkspace } from "@/lib/workspace-store";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";

export const moreClass = "grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg";

/**
 * A resource sheet's More menu. Its own module, loaded with the canvas's other on-demand parts
 * (project-page.tsx's `ON_DEMAND`): Base UI's menu isn't in the canvas's first load, and a sheet
 * only shows after a card is picked.
 */
export function ResourceMenu({ view, onRemove }: { view: ResourceView; onRemove?: () => void }) {
  const ws = useWorkspace();
  const session = useSession();
  const shortcuts = useShortcuts();
  // Something on an org's canvas can be pinned to the person's own view (docs/workspace.md, "Shortcuts").
  const inOrg = ws.projects.some((p) => p.owner?.startsWith("org_") && p.resources.some((r) => r.kind === view.kind && r.ref === view.ref && !r.shared_from));
  const pinnable = inOrg && session.status === "signed_in" && shortcuts.status !== "none";
  const pinned = isPinned(shortcuts, view.kind, view.ref);
  // Somebody who may only look, in a project of their own view: nothing to choose, so no button.
  if (!pinnable && !onRemove) return null;
  return (
    <Menu>
      <MenuTrigger className={moreClass} aria-label={`More for ${view.name}`}>
        <MoreHorizontal className="size-4" />
      </MenuTrigger>
      <MenuPopup align="end" className="w-60">
        {pinnable && (
          <MenuItem onClick={() => void (pinned ? unpin(view.kind, view.ref) : pin(view.kind, view.ref)).catch((e) => noticeFailed(`Couldn't ${pinned ? "unpin" : "pin"} ${view.name}`, e))}>
            <span className="leading-tight">
              {pinned ? "Unpin from your view" : "Pin to your view"}
              <span className="block text-[11px] text-subtle">{pinned ? "It stays on the organisation's canvas" : "A shortcut in your own; it stays the organisation's"}</span>
            </span>
          </MenuItem>
        )}
        {onRemove && (
          <MenuItem onClick={onRemove}>
            <span className="leading-tight">
              Remove from project
              <span className="block text-[11px] text-subtle">The {KIND_LABEL[view.kind].toLowerCase()} itself stays</span>
            </span>
          </MenuItem>
        )}
      </MenuPopup>
    </Menu>
  );
}
