import { useState } from "react";
import { ShellDialog } from "@/components/lazy-dialogs";
import { walkArrows } from "@/components/menu-keys";
import { openNewProject } from "@/components/workspace/new-project-open";
import { PickRow } from "@/components/workspace/pick-row";
import { ProjectIcon } from "@/components/workspace/project-icon";
import { toDo } from "@/lib/reauth";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { freeSpot, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { newer, useWorkspace, workspace } from "@/lib/workspace-store";
import { Button } from "./states";
import { refusalOf } from "./service/words";

type Props = { view: ResourceView; open: boolean; close: () => void };
/** Asks which project it goes into. Its page goes there with it. */
export function AddToProject({ view, open, close }: Props) {
  const { projects } = useWorkspace();
  const [busy, set] = useState("");
  const [wrong, say] = useState("");
  const add = async (to: WorkspaceProject) => {
    set(to.id);
    say("");
    const at = freeSpot([...to.resources]);
    try {
      const key = resourceKey(view);
      const target = await newer(projects.flatMap((p) => p.resources).find((r) => resourceKey(r) === key));
      await toDo(`Add ${view.name} to ${to.name}`, () => workspaceApi.place(to.id, view.kind, view.ref, at.x, at.y, target));
      workspace.added(to.id, view, at.x, at.y);
    } catch (e) {
      say(`It wasn't added to ${to.name}. ${refusalOf(e)}`);
      set("");
    }
  };
  const all = projects.filter((p) => manages(p.role));
  return (
    <ShellDialog open={open} onClose={close} onExited={() => say("")} busy={!!busy} title={`Add ${view.name} to a project`} className="w-[min(400px,100%)]">
      <div className="max-h-[min(420px,60dvh)] overflow-y-auto" onKeyDown={walkArrows}>
        {all.map((p) => (
          <PickRow key={p.id} mark={<ProjectIcon project={p} className="size-6" />} title={p.name} note={p.org && (p.org.display_name || p.org.name)} busy={busy === p.id} disabled={!!busy && busy !== p.id} onClick={() => void add(p)} />
        ))}
        {!all.length && (
          <div className="rp-say">
            <strong>There&apos;s no project you can add it to</strong>
            <Button onClick={() => (close(), openNewProject())}>New project</Button>
          </div>
        )}
      </div>
      {wrong && <p role="alert" className="mt-3 text-[12.5px] text-danger">{wrong}</p>}
    </ShellDialog>
  );
}
