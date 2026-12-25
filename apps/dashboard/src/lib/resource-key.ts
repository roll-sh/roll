import type { PlacedResource, ResourceKind } from "./workspace-api";

/** A resource's key across the dashboard (`redis:rdb_…`): its own module, so code that only needs
 *  the key (the org scope, on every page with the teammate panel) doesn't load every product's client. */
export const resourceKey = (r: { kind: ResourceKind; ref: string }) => `${r.kind}:${r.ref}`;

/** A card whose thing is still there. */
export const stands = (r: Partial<Pick<PlacedResource, "deleted">>) => !r.deleted;
/** What's on these projects' canvases, by key. */
export const placedIn = (projects: readonly { resources: readonly PlacedResource[] }[]) => new Set(projects.flatMap((p) => p.resources.filter(stands).map(resourceKey)));
