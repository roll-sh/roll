/**
 * Which project dialog is open (docs/code/agents.md, "Projects"): adding a project to a machine,
 * putting a repo on a machine or a new sandbox, renaming a machine, copying a sandbox, or its disk's
 * size and room. Page state, opened from
 * wherever a project or machine shows (its card, the folded rows, the sidebar, ⌘K, the empty
 * states, a workspace project's Agents) and shown by one host.
 */

import { useSyncExternalStore } from "react";
import type { RepoRef } from "./agents-api";

export type ProjectDialog =
  /** Add a project (folder, clone, new repo), on a machine or one picked in the dialog. */
  | { kind: "add"; machine: string | null }
  /** Clone a roll repo onto a machine the owner has (waking it) or a sandbox rented for it, then start an agent there. */
  | { kind: "place"; repo: RepoRef; name: string }
  /** A machine's new name. */
  | { kind: "rename"; machine: string }
  /** Copies of a sandbox (its machine). */
  | { kind: "copy"; machine: string }
  /** What takes room on a sandbox's disk and can be made again (its machine). */
  | { kind: "space"; machine: string }
  /** How large a sandbox's disk is and may get (its machine). */
  | { kind: "disk"; machine: string };

let current: ProjectDialog | null = null;
const subs = new Set<() => void>();

function set(next: ProjectDialog | null) {
  current = next;
  for (const f of subs) f();
}

const subscribe = (f: () => void) => {
  subs.add(f);
  return () => {
    subs.delete(f);
  };
};

export function useProjectDialog(): ProjectDialog | null {
  return useSyncExternalStore(subscribe, () => current, () => null);
}

export const openProjectDialog = (d: ProjectDialog) => set(d);
export const closeProjectDialog = () => current && set(null);

/** What's open now (outside React). */
export const currentProjectDialog = () => current;

/** Tests start with none open. */
export function resetProjectDialogs() {
  current = null;
}
