import { ChartLine, Eye, FileText, GitPullRequest, Layers, History, ScrollText, Settings, Trash2, Users } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useRef, useState } from "react";
import { Portrait } from "@/components/repo/avatar";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { driftHref, type Drift } from "../apps/project-drift";
import { Menu, MenuCheckboxItem, MenuItem, MenuPopup, MenuSeparator } from "../agents/ui/menu";
import { useNew } from "./project-header";
import { useGone } from "./settings/gone";
import { openTeam, useProjectPeople } from "./team";

/** The project's "…": its other pages and its settings. On a phone also what has no room in the header. */
export function ProjectMenu({ project, drift, viewer, at, close, canvas, go, overlay, settings, previews, runs, environment }: {
  project: WorkspaceProject;
  drift: readonly Drift[];
  viewer?: string;
  /** Its button, while it's open. */
  at: Element | undefined;
  close: (by?: Event) => void;
  canvas: boolean;
  go: (to: string) => void;
  overlay: { on: boolean; toggle: () => void };
  settings: (section?: string) => void;
  previews: boolean;
  runs: boolean;
  /** Makes a new environment, for whoever may. */
  environment?: () => void;
}) {
  // Kept while it fades out.
  const [last, setLast] = useState(at);
  if (at && at !== last) setLast(at);
  /** What opened over the page has the keyboard, and gives it back to this button. */
  const gave = useRef(false);
  if (at) gave.current = false;
  const navigate = useNavigate();
  const { changed, asks } = useNew(project);
  const here = (useProjectPeople(project).people ?? []).filter((p) => !p.inactive);
  const gone = useGone(project, !!at).all.length;
  const team = (up: Parameters<typeof openTeam>[0]) => openTeam(up, last as HTMLElement);
  return (
    <Menu open={!!at} onOpenChange={(open, { event }) => !open && close(event)}>
      <MenuPopup align="end" sideOffset={6} className="w-56" anchor={at ?? last} finalFocus={() => (gave.current ? false : ((last as HTMLElement | undefined) ?? null))}>
        <div className="contents md:hidden">
          {changed > 0 && (
            <MenuItem onClick={() => team({ what: "happened" })}>
              <History strokeWidth={1.5} /> What changed <span className="ml-auto flex items-center gap-2 text-[12px] text-muted">{changed} <i className="size-1.5 rounded-full bg-subtle" /></span>
            </MenuItem>
          )}
        </div>
        <MenuItem onClick={() => team({ what: "people" })}>
          <Users strokeWidth={1.5} /> People
          <span className="ml-auto flex items-center gap-1 text-[12px] text-muted">
            {asks > 0 ? (asks === 1 ? "1 asks for a role" : `${asks} ask for a role`) : here.slice(0, 3).map((p) => <Portrait key={p.user} name={p.handle} size={18} />)}
            {!asks && here.length > 3 && `+${here.length - 3}`}
          </span>
        </MenuItem>
        <div className="contents md:hidden">
          {viewer && (
            <MenuItem onClick={() => team({ what: "role" })}>
              <Eye strokeWidth={1.5} /> View only <span className="ml-auto text-[12px] text-muted">Ask for more</span>
            </MenuItem>
          )}
          {drift.map((d) => (
            <MenuItem key={d.repo} onClick={() => void navigate({ href: driftHref(d, project.id) })}>
              <FileText strokeWidth={1.5} /> {d.missing.length === 1 ? "1 change" : `${d.missing.length} changes`} in roll.toml
            </MenuItem>
          ))}
          <MenuSeparator />
        </div>
        {previews && (
          <MenuItem onClick={() => go("/previews")}>
            <GitPullRequest strokeWidth={1.5} /> Previews
          </MenuItem>
        )}
        {runs && (
          <>
            <MenuItem onClick={() => go("/logs")}>
              <ScrollText strokeWidth={1.5} /> All logs
            </MenuItem>
            <MenuItem onClick={() => go("/metrics")}>
              <ChartLine strokeWidth={1.5} /> All metrics
            </MenuItem>
          </>
        )}
        {canvas && previews && (
          <>
            <MenuSeparator className="max-md:hidden" />
            <MenuCheckboxItem className="max-md:hidden" checked={overlay.on} onCheckedChange={overlay.toggle}>
              Previews on the canvas
            </MenuCheckboxItem>
          </>
        )}
        <MenuSeparator />
        {environment && (
          <MenuItem
            onClick={() => {
              (last as HTMLElement).focus();
              gave.current = true;
              environment();
            }}
          >
            <Layers strokeWidth={1.5} /> New environment
          </MenuItem>
        )}
        {gone > 0 && (
          <MenuItem onClick={() => settings("deleted")}>
            <Trash2 strokeWidth={1.5} /> Recently deleted <span className="ml-auto text-[12px] text-muted tabular-nums">{gone}</span>
          </MenuItem>
        )}
        <MenuItem onClick={() => settings()}>
          <Settings strokeWidth={1.5} /> Settings
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}
