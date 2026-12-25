import { subscribeToken } from "./code-token";

/**
 * What roll answers only its own admins for now (the gate's 403 `operator_only`, docs/members.md): a
 * whole product, or a route that isn't open to members yet. It has nothing to do with the thing that
 * was asked about or a role in its project, so it's asked once and not again while this person looks.
 */
export const notOpen = (e: unknown) => {
  const { status, code } = (e ?? {}) as { status?: unknown; code?: unknown };
  return status === 403 && code === "operator_only";
};

/**
 * The server has no such route: an older one, while roll is being updated. It says 404 and nothing with it,
 * or refuses what it doesn't know as something for its admins.
 */
export const noRoute = (e: unknown) => {
  const { status, code, body } = (e ?? {}) as { status?: unknown; code?: unknown; body?: { error?: unknown } | null };
  return notOpen(e) || (status === 404 && !code && !body?.error);
};

const refusals = new Map<string, unknown>();
if (typeof window !== "undefined") subscribeToken(() => refusals.clear());

/** `ask`, unless `what` was refused that way before: then it's refused again without asking. */
export async function unlessClosed<T>(what: string, ask: () => Promise<T>): Promise<T> {
  if (refusals.has(what)) throw refusals.get(what);
  try {
    return await ask();
  } catch (e) {
    if (notOpen(e)) refusals.set(what, e);
    throw e;
  }
}
