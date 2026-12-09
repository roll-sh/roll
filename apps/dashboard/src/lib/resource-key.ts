import type { ResourceKind } from "./workspace-api";

/** A resource's key across the dashboard (`redis:rdb_…`): its own module, so code that only needs
 *  the key (the org scope, on every page with the teammate panel) doesn't load every product's client. */
export const resourceKey = (r: { kind: ResourceKind; ref: string }) => `${r.kind}:${r.ref}`;
