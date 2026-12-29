import { useNavigate } from "@tanstack/react-router";
import { ArrowUpToLine, ListRestart, Settings } from "lucide-react";
import { useState } from "react";
import { Menu, MenuItem, MenuPopup } from "@/components/agents/ui/menu";
import { useOpening } from "@/components/agents/ui/opening";
import { scopeOfProject } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { OnDesks } from "../desks/on-desks";

/**
 * A project row's menu (a right-click, or its "…"): its settings, the spaces it's in, and its place in the list.
 */
export function ProjectRowMenu({ project: p, at, onTop, onReset, onClose }: { project: WorkspaceProject; at: Element | { x: number; y: number } | null; onTop?: () => void; onReset?: () => void; onClose: () => void }) {
  const navigate = useNavigate();
  const orgs = useOrgs();
  const [anchor] = useState(at);
  const point = anchor && !(anchor instanceof Element) ? anchor : null;
  return (
    <Menu {...useOpening(onClose)}>
      <MenuPopup
        aria-label={`${p.name}'s actions`}
        anchor={point ? { getBoundingClientRect: () => DOMRect.fromRect({ x: point.x, y: point.y, width: 0, height: 0 }) } : ((anchor as Element | null) ?? undefined)}
        align={point ? "start" : "end"}
        sideOffset={point ? 2 : 4}
        className="w-48"
      >
        <MenuItem onClick={() => void navigate({ href: `/dashboard/projects/${p.id}?place=settings` })}>
          <Settings className="size-3.5" />
          Settings
        </MenuItem>
        <OnDesks kind="projects" id={p.id} scope={scopeOfProject(p, orgs)} />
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
