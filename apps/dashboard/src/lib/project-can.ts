import { useCallback, useEffect, useRef } from "react";
import { ahead, knownNow, useKnown } from "./known";
import { subscribeRefused } from "./reach";
import { resourceKey } from "./resource-key";
import { workspaceApi, type ProjectCan, type WorkspaceProject } from "./workspace-api";

const pathOf = (id: string) => `/v1/workspace/projects/${encodeURIComponent(id)}/can`;
/** Asked with the project, so what somebody may do is there when its canvas is. */
export const canAhead = (id: string) => ahead(pathOf(id), () => workspaceApi.can(id));
/** What's known of it already, when something is done. Asks nothing. */
export const canNow = (id: string) => knownNow<ProjectCan>(pathOf(id));

/** A timer can't wait longer. */
const LONGEST = 2 ** 31 - 1;
/** When each was last asked again: whoever else reads it heard of the same reason. */
const asked = new Map<string, number>();

/**
 * What whoever looks may do on a project's cards (docs/workspace.md, "What you may do here"): one answer,
 * for its canvas and every opened card. Asked again when a card comes or goes, when what was only
 * borrowed ends, when they come back, and when the server refused something.
 */
export function useProjectCan(project: WorkspaceProject): { said?: ProjectCan; again: () => void } {
  const { id, role } = project;
  const { value: said, again: hear } = useKnown<ProjectCan>(id ? pathOf(id) : null, { read: () => workspaceApi.can(id) });
  const again = useCallback(() => {
    if (Date.now() - (asked.get(id) ?? 0) < 300) return;
    asked.set(id, Date.now());
    void hear();
  }, [id, hear]);
  const cards = project.resources.map(resourceKey).sort().join();
  const was = useRef({ cards, role });
  useEffect(() => {
    if (was.current.cards === cards && was.current.role === role) return;
    was.current = { cards, role };
    again();
  }, [cards, role, again]);
  useEffect(() => {
    // One that's always refused, as something asked every minute, says it once.
    const told = new Set<string>();
    const off = subscribeRefused((url) => {
      if (told.has(url) || url.split("?")[0].endsWith("/can")) return;
      told.add(url);
      again();
    });
    window.addEventListener("focus", again);
    return () => {
      off();
      window.removeEventListener("focus", again);
    };
  }, [again]);
  useEffect(() => {
    if (!said?.until) return;
    const timer = setTimeout(again, Math.min(LONGEST, Math.max(1000, said.until - Date.now())));
    return () => clearTimeout(timer);
  }, [said, again]);
  return { said, again };
}
