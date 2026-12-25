import { ApiError } from "@/lib/roll-api";
import type { Sync, SyncKind } from "@/lib/secrets-api";
import { send, SecretsError } from "@/lib/secrets-call";

// Apart from the page's other data, for its card on the canvas: both ask the same paths, so each is asked once and they say the same.
export const pathOf = (project: string) => `/v1/secrets/projects/${encodeURIComponent(project)}`;

/** Quiet: nobody asked for it just now, so it never asks anybody to sign in. */
export async function read<T>(path: string): Promise<T> {
  try {
    return await send<T>("GET", path, undefined, true);
  } catch (e) {
    throw e instanceof SecretsError ? new ApiError(e.message, e.status, e.code ?? undefined) : e;
  }
}

/** What `GET …/syncs` answers. */
export type Sent = { syncs: Sync[]; kinds: SyncKind[] };
