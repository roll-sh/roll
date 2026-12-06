import { MoreHorizontal } from "lucide-react";
import { KIND_LABEL, type ResourceView } from "@/lib/workspace-resources";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";

export const moreClass = "grid size-6 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg";

/**
 * A resource sheet's More menu. Its own module, loaded with the canvas's other on-demand parts
 * (project-page.tsx's `ON_DEMAND`): Base UI's menu isn't in the canvas's first load, and a sheet
 * only shows after a card is picked.
 */
export function ResourceMenu({ view, onRemove }: { view: ResourceView; onRemove: () => void }) {
  return (
    <Menu>
      <MenuTrigger className={moreClass} aria-label={`More for ${view.name}`}>
        <MoreHorizontal className="size-3.5" />
      </MenuTrigger>
      <MenuPopup align="end" className="w-60">
        <MenuItem onClick={onRemove}>
          <span className="leading-tight">
            Remove from project
            <span className="block text-[11px] text-subtle">The {KIND_LABEL[view.kind].toLowerCase()} itself stays</span>
          </span>
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}
