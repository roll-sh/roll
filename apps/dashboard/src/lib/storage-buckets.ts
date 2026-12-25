/**
 * The part of the storage client every page carries: the buckets the projects sidebar, Home and
 * the canvas list, the bucket a staged card makes on Deploy, and a bucket's usage
 * (`workspace-resources.ts`). A bundle keeps a module whole, so this is its own file:
 * `storage-api.ts`, the rest of the client, loads with the storage pages. It re-exports this, and
 * `storageApi` holds these calls too.
 */

import type { Look } from "./look";
import type { Bucket, StorageUsage } from "./storage-api";
import { storageCall as call } from "./storage-session";

export const bucketPath = (name: string) => `/v1/storage/buckets/${encodeURIComponent(name)}`;

/** Whether nobody from outside gets in, whatever else is set: blocked for this bucket, or for every one of this roll. */
export const sealed = (b: Bucket) => !!(b.public_access_blocked || b.public_access_block?.restrict_public_buckets);
/** Its folders' own rules, none where the server can't read them (nobody gets in from outside then) or doesn't know such rules. */
export const rulesOf = (b: Bucket) => b.folders ?? {};
/** Who can open a bucket's files without signing in: with a link to all of them, to those of some folders, or to none. */
export function openness(b: Bucket): "public" | "partly" | "private" {
  if (sealed(b) || b.folders === null) return "private";
  const rules = Object.values(rulesOf(b));
  if (b.public || b.policy_public) return rules.includes("private") || b.private_folders ? "partly" : "public";
  return rules.includes("public") ? "partly" : "private";
}
export const OPENNESS = { public: "Public", partly: "Partly public", private: "Private" } as const;
export const bucketLook = (b: Bucket): Look => ({ says: OPENNESS[openness(b)], tone: openness(b) === "private" ? "quiet" : "good" });
/** Everything it keeps and is paid for: its files, their older versions and the trash. */
export const keeps = (b: Bucket) => b.bytes + (b.version_bytes ?? 0) + (b.trash_bytes ?? 0);

export const bucketsApi = {
  buckets: () => call<Bucket[]>("GET", "/v1/storage/buckets"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`), as the others are. A bucket has no home yet, so it's only put there. */
  createBucket: (name: string, opts: { public?: boolean; recover_days?: number; object_lock?: boolean } = {}, projectId?: string) =>
    call<Bucket>("POST", "/v1/storage/buckets", { name, ...opts }, { project: projectId }),
  usage: (name: string, days = 30) => call<StorageUsage>("GET", `${bucketPath(name)}/usage?days=${days}`),
};
