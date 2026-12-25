/**
 * Who may do what in roll code, as the server decides it: the part of the merge queue's view logic
 * (lib/queue.ts, which re-exports these) that the public header and every page's viewer need, so
 * the whole queue logic stays with the pages that show a queue.
 */

import type { CodeInfo, Repo } from "./code-api";

/** Open mode (no tokens configured) treats every caller as an admin, like the server does. */
export function isAdmin(info: Pick<CodeInfo, "auth"> | null | undefined) {
  if (!info) return false;
  return !info.auth.required || info.auth.caller.kind === "admin";
}

/** Admins, the repo owner's tokens, and an org's members whose permission there is write or admin can write. */
export function canWrite(info: Pick<CodeInfo, "auth"> | null | undefined, repo: Pick<Repo, "owner">) {
  if (isAdmin(info)) return true;
  const c = info?.auth.caller;
  if (c?.kind !== "owner") return false;
  const org = c.orgs?.[repo.owner]?.repos;
  return c.owner === repo.owner || org === "write" || org === "admin";
}

/** Who changes a repo's settings: admins, its owner, and an org's members with admin there (docs/orgs.md). */
export function canManageRepo(info: Pick<CodeInfo, "auth"> | null | undefined, repo: Pick<Repo, "owner">) {
  if (isAdmin(info)) return true;
  const c = info?.auth.caller;
  return c?.kind === "owner" && (c.owner === repo.owner || c.orgs?.[repo.owner]?.repos === "admin");
}

/** Who makes an owner's tokens: admins, the owner, and whoever manages an org (admin on its repos alone isn't it). */
export function canManageOwner(info: Pick<CodeInfo, "auth"> | null | undefined, owner: string) {
  if (isAdmin(info)) return true;
  const c = info?.auth.caller;
  return c?.kind === "owner" && (c.owner === owner || !!c.orgs?.[owner]?.manages);
}
