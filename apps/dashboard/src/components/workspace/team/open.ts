import { useSyncExternalStore } from "react";
import type { Role } from "@/lib/workspace-api";

/** What a link fills an invite in with (`roll projects members invite … --push`). It's sent by whoever reads it, never by the link. */
export type Draft = { role: Role; environments: string[] | null; /** The repositories it asks for, as the canvas names them. */ push: string[] };
/** What of the team is open over the project. One at a time, for the header's buttons, ⌘K and a key alike. */
export type Open = { what: "people"; /** An address somebody typed already, as in "invite sam@acme.com". */ invite?: string; draft?: Draft; /** Whose role to change. */ at?: string } | { what: "happened"; /** Everything, not only what's new since the last visit. */ all?: boolean; /** Of everything, only what was wrong. */ wrongs?: boolean } | { what: "problem"; /** The card it's about, `service:svc_…`. */ card: string; /** The alert it was opened for, still told once it's over. */ alert: string } | { what: "deploys"; /** With the choice to stop them out. */ stop?: boolean } | { what: "role"; /** What a link from outside asks for, as its address says it. */ link?: string } | { what: "ask"; /** Who asked for a role for a while: that one, `apr_…`. */ id: string };
type Up = Open & { from?: HTMLElement };

let now: Up | null = null;
const readers = new Set<() => void>();
const set = (next: Up | null) => {
  now = next;
  readers.forEach((read) => read());
};
/** Opens at `from`, or at the header's own button for it. */
export const openTeam = (what: Open, from?: HTMLElement) => set({ ...what, from: from ?? document.querySelector<HTMLElement>(`[data-team="${["deploys", "role", "ask"].includes(what.what) ? "people" : what.what}"]`) ?? undefined });
export const closeTeam = () => set(null);
const subscribe = (read: () => void) => {
  readers.add(read);
  return () => void readers.delete(read);
};
export const useTeamOpen = () => useSyncExternalStore(subscribe, () => now, () => null);

/** Whether something stands in the column beside the canvas, where the page has one. */
export const inColumn = (up: Open | null) => up?.what === "happened" || up?.what === "problem";

/** Whether the page has a column for what's long. Without one it floats. */
let columns = 0;
export const useHasColumn = () => useSyncExternalStore(subscribe, () => columns > 0, () => false);
export function haveColumn() {
  columns++;
  readers.forEach((read) => read());
  return () => {
    columns--;
    readers.forEach((read) => read());
  };
}
