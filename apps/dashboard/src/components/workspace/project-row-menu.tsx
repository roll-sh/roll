import { useNavigate } from "@tanstack/react-router";
import { ArrowUpToLine, ListRestart, Settings } from "lucide-react";
import { useState } from "react";
import { Menu, MenuItem, MenuPopup } from "@/components/agents/ui/menu";
import type { WorkspaceProject } from "@/lib/workspace-api";

/**
 * A project row's menu (a right-click, or its "…"): its settings, and its place in the list.
 */
export function ProjectRowMenu({ project: p, at, onTop, onReset, onClose }: { project: WorkspaceProject; at: Element | { x: number; y: number } | null; onTop?: () => void; onReset?: () => void; onClose: () => void }) {
  const navigate = useNavigate();
  const [anchor] = useState(at);
  const point = anchor && !(anchor instanceof Element) ? anchor : null;
  return (
    <Menu defaultOpen onOpenChange={(o) => o || onClose()}>
      <MenuPopup
        aria-label={`${p.name}'s actions`}
        anchor={point ? { getBoundingClientRect: () => DOMRect.fromRect({ x: point.x, y: point.y, width: 0, height: 0 }) } : ((anchor as Element | null) ?? undefined)}
        align={point ? "start" : "end"}
        sideOffset={point ? 2 : 4}
        className="w-48"
      >
        <MenuItem onClick={() => void navigate({ href: `/dashboard/projects/${p.id}?settings=general` })}>
          <Settings className="size-3.5" />
          Settings
        </MenuItem>
        {onTop && (
          <MenuItem onClick={onTop}>
            <ArrowUpToLine className="size-3.5" />
            Move to top
          </MenuItem>
        )}
        {onReset && (
          <MenuItem onClick={onReset}>
            <ListRestart className="size-3.5" />
            Back to roll&apos;s order
          </MenuItem>
        )}
      </MenuPopup>
    </Menu>
  );
}
