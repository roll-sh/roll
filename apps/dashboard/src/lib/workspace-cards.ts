/**
 * Where each resource sits on a canvas this person sees, kept by the workspace store as it changes
 * (`lib/workspace-store.ts`), with nothing else imported: a bot's receipt links to the card of what
 * it made (`/dashboard/projects/{project}?card=kind:ref`) without bringing the store and every
 * product's client into the pages the chat is on.
 */

import { useSyncExternalStore } from "react";

export interface CardLink {
  project: string;
  /** `kind:ref`, as the canvas keys its cards. */
  key: string;
  href: string;
}

let byRef = new Map<string, CardLink>();
const listeners = new Set<() => void>();

/** The projects as the store holds them now. */
export function setCards(projects: readonly { id: string; resources: readonly { kind: string; ref: string }[] }[]) {
  const next = new Map<string, CardLink>();
  for (const p of projects)
    for (const r of p.resources) {
      const key = `${r.kind}:${r.ref}`;
      const link = { project: p.id, key, href: `/dashboard/projects/${encodeURIComponent(p.id)}?card=${encodeURIComponent(key)}` };
      next.set(key, link);
      if (!next.has(r.ref)) next.set(r.ref, link);
    }
  byRef = next;
  for (const l of listeners) l();
}

/** The card of `target` (a ref, or `kind:ref`) on a canvas, once the workspace has it. */
export const cardLink = (target: string): CardLink | null => byRef.get(target) ?? null;

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

export function useCardLink(target: string | null): CardLink | null {
  return useSyncExternalStore(
    subscribe,
    () => (target ? cardLink(target) : null),
    () => null,
  );
}
