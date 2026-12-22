import { useNavigate } from "@tanstack/react-router";
import { ArrowUpToLine, ListRestart, Pin, PinOff, Settings } from "lucide-react";
import { useState } from "react";
import { Menu, MenuItem, MenuPopup } from "@/components/agents/ui/menu";
import { noticeFailed } from "@/lib/notice";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import type { WorkspaceProject } from "@/lib/workspace-api";

/**
 * A project row's menu (a right-click, or its "…"): its settings, its place in the list, and for an
 * org's project a pin to the viewer's own view (`pins`: only in an org they're in).
 */
export function ProjectRowMenu({ project: p, at, pins, onTop, onReset, onClose }: { project: WorkspaceProject; at: Element | { x: number; y: number } | null; pins: boolean; onTop?: () => void; onReset?: () => void; onClose: () => void }) {
  const navigate = useNavigate();
  const shortcuts = useShortcuts();
  const [anchor] = useState(at);
  const point = anchor && !(anchor instanceof Element) ? anchor : null;
  const pinned = isPinned(shortcuts, "project", p.id);
  return (
    <Menu defaultOpen onOpenChange={(o) => o || onClose()}>
      <MenuPopup
        aria-label={`${p.name}'s actions`}
        anchor={point ? { getBoundingClientRect: () => DOMRect.fromRect({ x: point.x, y: point.y, width: 0, height: 0 }) } : ((anchor as Element | null) ?? undefined)}
        align={point ? "start" : "end"}
        sideOffset={point ? 2 : 4}
        className="w-52"
      >
        <MenuItem onClick={() => void navigate({ href: `/dashboard/projects/${p.id}?settings=general` })}>
          <Settings className="size-3.5" />
          Settings
        </MenuItem>
        {pins && shortcuts.status !== "none" && (
          <MenuItem onClick={() => void (pinned ? unpin("project", p.id) : pin("project", p.id)).catch((e) => noticeFailed(pinned ? "Couldn't unpin it" : "Couldn't pin it", e))}>
            {pinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
            {pinned ? "Unpin from your own view" : "Pin to your own view"}
          </MenuItem>
        )}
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
