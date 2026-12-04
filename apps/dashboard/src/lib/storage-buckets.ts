/**
 * The part of the storage client every page carries: the buckets the projects sidebar, Home and
 * the canvas list, the bucket a staged card makes on Deploy, and a bucket's usage
 * (`workspace-resources.ts`). A bundle keeps a module whole, so this is its own file:
 * `storage-api.ts`, the rest of the client, loads with the storage pages. It re-exports this, and
 * `storageApi` holds these calls too.
 */

import type { Bucket, StorageUsage } from "./storage-api";
import { storageCall as call } from "./storage-session";

export const bucketPath = (name: string) => `/v1/storage/buckets/${encodeURIComponent(name)}`;

export const bucketsApi = {
  buckets: () => call<Bucket[]>("GET", "/v1/storage/buckets"),
  createBucket: (name: string, opts: { public?: boolean; recover_days?: number; object_lock?: boolean } = {}) =>
    call<Bucket>("POST", "/v1/storage/buckets", { name, ...opts }),
  usage: (name: string, days = 30) => call<StorageUsage>("GET", `${bucketPath(name)}/usage?days=${days}`),
};
