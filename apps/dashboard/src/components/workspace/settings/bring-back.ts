import { appsApi } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { searchApi } from "@/lib/search-api";
import { recoverEnvironment } from "@/lib/secrets-home";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, outsideWhy, service, spotWithin } from "@/lib/workspace-resources";
import { secretsChanged } from "@/lib/workspace-secrets-card";
import { loadWorkspace, PlaceError, workspace, workspaceState } from "@/lib/workspace-store";
import type { Address } from "../../resource/address";
import { refusalOf } from "../../resource/service/words";
import type { Gone } from "./gone";
import { few } from "./words";

/** Another one has its name now. The first words are an older server's. */
export const taken = (it: Gone, e: unknown) => it.kind === "search" && /is taken|isn't free/.test(String(e));

/**
 * An app, back as it was, its card on `spot` or where the server put it. One that's back without a card gets the card of
 * something made and not placed: why, and the way to put it there. Whether it's on the canvas.
 */
async function appBack(ref: string, name: string, { id }: WorkspaceProject, spot?: { x: number; y: number }): Promise<boolean> {
  const back = await appsApi.restoreService(ref).catch((e) => {
    // Its project may have been deleted meanwhile. Read anew, its page is the one that brings a project back.
    if ((e as { status?: number }).status === 409) void loadWorkspace();
    throw e;
  });
  const why = outsideWhy(back);
  if (!why && spot) {
    workspace.added(id, service(back), spot.x, spot.y);
    await workspace.place(id, "service", ref, spot.x, spot.y).catch(() => loadWorkspace());
  } else await loadWorkspace();
  if (!why) return true;
  const taken = workspaceState().projects.find((p) => p.id === id)?.resources ?? [];
  workspace.unplaced(id, "service", name, spot ?? ((taken.length > 0 && spotWithin(taken)) || freeSpot([...taken])), new PlaceError(ref, new Error(why)));
  return false;
}
const OFF = (name: string) => `${name} is back, but it couldn't be put on the canvas`;

/** Right after it was deleted, on the canvas it was on. */
export const undoDelete = (ref: string, name: string, project: WorkspaceProject, spot?: { x: number; y: number }) =>
  toDo(`Bring back ${name}`, () => appBack(ref, name, project, spot)).then(
    (on) => showNotice(on ? { text: `${name} is back` } : { text: OFF(name), error: true }),
    (e) => noticeFailed(`Couldn't bring ${name} back`, new Error(refusalOf(e))),
  );

/** Brings back something of the project that was deleted, and says so. */
export async function bringBack(it: Gone, project: WorkspaceProject, name: string, address: Address) {
  const title = `Bring back ${name}`;
  if (it.kind === "secrets") {
    const { rotation_failed: left } = await toDo(title, () => recoverEnvironment(project.id, it.ref));
    secretsChanged();
    showNotice({ text: left.length ? `${name} is back. ${few(left)} still ${left.length === 1 ? "needs" : "need"} a new value` : `${name} is back`, error: left.length > 0 });
    return;
  }
  if (it.kind === "search") await toDo(title, () => searchApi.restore(it.ref)).then(loadWorkspace);
  else if (!(await toDo(title, () => appBack(it.ref, name, project)))) return showNotice({ text: OFF(name), error: true, action: { label: "Show it", run: () => address.close() } });
  // Where the address asks for it already, its page is open by now.
  showNotice({ text: `${name} is back`, ...(!address.get().includes(it.ref) && { action: { label: "Open it", run: () => address.open(it.key) } }) });
}
