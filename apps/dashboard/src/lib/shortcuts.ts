/**
 * A person's shortcuts to what lives in their orgs (docs/workspace.md, "Shortcuts"), for their own
 * view: one store, read when the workspace or the person's orgs are read again (what they reach may
 * have changed), and changed in place when they pin or unpin. Only ever where to look: the org's
 * roles decide everything done to the thing itself, on every request.
 */

import { useEffect, useSyncExternalStore } from "react";
import { workspaceApi, type Shortcut, type WorkspaceProject } from "./workspace-api";

export interface ShortcutsState {
  status: "loading" | "ready" | "none";
  list: Shortcut[];
}

let state: ShortcutsState = { status: "loading", list: [] };
const serverState = state;
const listeners = new Set<() => void>();
let loading: Promise<void> | null = null;

function set(next: Partial<ShortcutsState>) {
  state = { ...state, ...next };
  listeners.forEach((l) => l());
}

const key = (kind: string, ref: string) => `${kind}:${ref}`;

/** Read them again. No session (the operator's token, signed out): there are none. */
export function loadShortcuts(): Promise<void> {
  loading ??= workspaceApi
    .shortcuts()
    .then(
      (list) => set({ status: "ready", list }),
      () => set({ status: "none", list: [] }),
    )
    .finally(() => {
      loading = null;
    });
  return loading;
}

/** For tests: back to the start, or to `next`. */
export function resetShortcuts(next: Partial<ShortcutsState> = {}) {
  loading = null;
  state = { status: "loading", list: [], ...next };
  listeners.forEach((l) => l());
}

export const shortcutsState = () => state;

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

/** The shortcuts, read again whenever `deps` change (the workspace's projects, the person's orgs). */
export function useShortcuts(deps: unknown[] = []): ShortcutsState {
  const s = useSyncExternalStore(subscribe, () => state, () => serverState);
  useEffect(() => {
    void loadShortcuts();
  }, deps); // eslint-disable-line react-hooks/exhaustive-deps
  return s;
}

export function isPinned(s: Pick<ShortcutsState, "list">, kind: Shortcut["kind"], ref: string): boolean {
  return s.list.some((x) => key(x.kind, x.ref) === key(kind, ref));
}

/** The orgs the person shows whole in their own view, by id. */
export const shownOrgs = (list: Shortcut[]): ReadonlySet<string> => new Set(list.flatMap((x) => (x.kind === "org" ? [x.ref] : [])));

/** Whether an org's project is in the person's own view: its whole org is, or it's pinned itself. */
export function inOwnView(p: Pick<WorkspaceProject, "id" | "owner">, list: Shortcut[]): boolean {
  return list.some((x) => (x.kind === "org" && x.ref === p.owner) || (x.kind === "project" && x.ref === p.id));
}

/** Pin it to the person's own view; the answer (with where it lives) replaces any older one. */
export async function pin(kind: Shortcut["kind"], ref: string): Promise<Shortcut> {
  const made = await workspaceApi.pin(kind, ref);
  set({ status: "ready", list: [made, ...state.list.filter((x) => key(x.kind, x.ref) !== key(kind, ref))] });
  return made;
}

/** Take it out of the person's own view at once; put back if the API refuses. */
export async function unpin(kind: Shortcut["kind"], ref: string): Promise<void> {
  const before = state.list;
  set({ list: before.filter((x) => key(x.kind, x.ref) !== key(kind, ref)) });
  try {
    await workspaceApi.unpin(kind, ref);
  } catch (e) {
    set({ list: before });
    throw e;
  }
}
