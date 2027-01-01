/**
 * The live feed applied to the projects the dashboard holds (docs/workspace.md, "The live feed"):
 * what each event changes in place, and what has to be read again for it (a project's look, a
 * product's list for a resource this tab hasn't seen). Pure, so the store and its tests share it.
 */

import { resourceKey } from "./resource-key";
import { RESOURCE_KINDS, type LiveEvent, type PlacedResource, type Provisioning, type ResourceKind, type WorkspaceProject } from "./workspace-api";

export interface Applied {
  projects: WorkspaceProject[];
  /** Projects to read again (made, restored, renamed: their look or canvas changed beyond the event). */
  read: Set<string>;
  /** Projects gone from this person's view. */
  gone: Set<string>;
  /** The projects list to read again (someone's role changed: what's seen may have too). */
  list: boolean;
  /** Resources a product deleted: out of the inventory too. */
  forget: Set<string>;
  /** Kinds whose product list to read again: a resource this tab has no view of, or one whose state flipped. */
  kinds: Set<ResourceKind>;
  /** Resources that came onto a canvas: their arrival is shown (`.rise`). */
  arrived: Set<string>;
}

const isKind = (k: unknown): k is ResourceKind => typeof k === "string" && (RESOURCE_KINDS as readonly string[]).includes(k);

const placedOf = (e: LiveEvent): PlacedResource | null => {
  const d = e.data;
  if (!isKind(d.kind) || typeof d.ref !== "string" || typeof d.x !== "number" || typeof d.y !== "number") return null;
  const p = d.provisioning as Provisioning | null | undefined;
  return { kind: d.kind, ref: d.ref, x: d.x, y: d.y, added_at: typeof d.added_at === "number" ? d.added_at : e.at, ...(p ? { provisioning: p } : {}), ...(typeof d.moved_at === "number" && { moved_at: d.moved_at }), ...(d.deleted === true && { deleted: true }) };
};

/**
 * `events` (in feed order) applied to `projects`. `known` says whether this tab has a view of a
 * resource; `skip` whether a write of this tab's own to that resource is in flight (its answer
 * settles it, and an older event mustn't move the card back meanwhile).
 */
export function applyLive(projects: WorkspaceProject[], events: LiveEvent[], known: (key: string) => boolean, skip: (key: string) => boolean = () => false): Applied {
  const out: Applied = { projects, read: new Set(), gone: new Set(), list: false, forget: new Set(), kinds: new Set(), arrived: new Set() };
  const withProject = (id: string, f: (p: WorkspaceProject) => WorkspaceProject) => {
    out.projects = out.projects.map((p) => (p.id === id ? f(p) : p));
  };
  const has = (id: string) => out.projects.some((p) => p.id === id);
  for (const e of events) {
    switch (e.kind) {
      case "project.created":
      case "project.restored":
      case "project.updated":
        out.read.add(e.project);
        out.gone.delete(e.project);
        break;
      case "project.deleted":
        out.projects = out.projects.filter((p) => p.id !== e.project);
        out.gone.add(e.project);
        out.read.delete(e.project);
        break;
      case "resource.placed": {
        const r = placedOf(e);
        if (!r) break;
        const k = resourceKey(r);
        if (skip(k)) break;
        if (!has(e.project)) {
          out.read.add(e.project);
          break;
        }
        withProject(e.project, (p) => {
          const old = p.resources.find((x) => resourceKey(x) === k);
          if (!old) out.arrived.add(k);
          if (old && old.x === r.x && old.y === r.y && old.added_at === r.added_at && old.moved_at === r.moved_at && old.deleted === r.deleted && JSON.stringify(old.provisioning) === JSON.stringify(r.provisioning)) return p;
          // The event doesn't say whose it is.
          return { ...p, resources: [...p.resources.filter((x) => resourceKey(x) !== k), { ...r, ...(old?.home && { home: old.home }), ...(old?.shared !== undefined && { shared: old.shared }), ...(old?.shared_from && { shared_from: old.shared_from }), ...(old?.shared_to && { shared_to: old.shared_to }) }] };
        });
        // Who shared it is the project's to say.
        if (e.data.shared === true) out.read.add(e.project);
        if (!known(k)) out.kinds.add(r.kind);
        break;
      }
      case "resource.removed": {
        const d = e.data;
        if (!isKind(d.kind) || typeof d.ref !== "string") break;
        const k = resourceKey({ kind: d.kind, ref: d.ref });
        if (d.reason === "deleted") out.forget.add(k);
        // Whether it's still theirs another way is its product's to say.
        if (d.reason === "unshared") out.kinds.add(d.kind);
        if (skip(k) && d.reason !== "deleted") break;
        withProject(e.project, (p) => (p.resources.some((x) => resourceKey(x) === k) ? { ...p, resources: p.resources.filter((x) => resourceKey(x) !== k) } : p));
        break;
      }
      case "resource.state": {
        const d = e.data;
        if (!isKind(d.kind) || typeof d.ref !== "string") break;
        const k = resourceKey({ kind: d.kind, ref: d.ref });
        const provisioning: Provisioning | undefined = d.state === "creating" || d.state === "failed" ? { state: d.state, ...(typeof d.error === "string" ? { error: d.error } : {}), at: e.at } : undefined;
        withProject(e.project, (p) =>
          p.resources.some((x) => resourceKey(x) === k)
            ? {
                ...p,
                resources: p.resources.map((x) => {
                  if (resourceKey(x) !== k) return x;
                  const { provisioning: _, ...rest } = x;
                  return provisioning ? { ...rest, provisioning } : rest;
                }),
              }
            : p,
        );
        // Its product says what it's like now (an import's branch, a service's instances).
        out.kinds.add(d.kind);
        break;
      }
      case "resource.changed": {
        // A part of it moved (a search cluster's connector syncing, lagging, failed): its
        // product's status is the truth, read again for the card.
        if (e.data.part === "shared") out.read.add(e.project);
        else if (isKind(e.data.kind)) out.kinds.add(e.data.kind);
        break;
      }
      case "resource.owner_changed": {
        const d = e.data;
        if (!isKind(d.kind) || typeof d.ref !== "string") break;
        const k = resourceKey({ kind: d.kind, ref: d.ref });
        const moved_at = typeof d.moved_at === "number" ? d.moved_at : undefined;
        withProject(e.project, (p) => ({ ...p, resources: p.resources.map((x) => (resourceKey(x) === k ? { ...x, moved_at } : x)) }));
        out.kinds.add(d.kind);
        break;
      }
      case "resource.renamed": {
        const d = e.data;
        if (!isKind(d.kind) || typeof d.ref !== "string" || typeof d.to !== "string") break;
        const [from, to] = [resourceKey({ kind: d.kind, ref: d.ref }), resourceKey({ kind: d.kind, ref: d.to })];
        const ref = d.to;
        withProject(e.project, (p) => ({
          ...p,
          resources: p.resources.filter((x) => from === to || resourceKey(x) !== to).map((x) => (resourceKey(x) === from ? { ...x, ref, moved_at: undefined } : x)),
        }));
        out.kinds.add(d.kind);
        break;
      }
      case "member.removed":
      case "member.deactivated":
      case "member.added":
      case "member.role_changed":
      case "group.role_set":
      case "group.role_removed":
        out.list = true;
        break;
      default:
        break;
    }
  }
  return out;
}
