/**
 * roll code for the public roll.sh pages, read on the server. Page loaders call the server
 * functions here and in `repo-server.ts`: in-process while a request renders, over RPC on client
 * navigations. Either way requests go to `ROLL_API_URL` anonymously, so only public repos are
 * readable; a signed-in viewer's private repos are read in the browser (`repo-data.ts`).
 */

import { createServerFn } from "@tanstack/react-start";
import { createCodeApi, type Owner, type Repo } from "./code-api";
import { nowSeconds, orNull, readDirectory } from "./repo-read";
import { serverApi } from "./roll-api";

export const serverCode = () => createCodeApi(serverApi());

export type RepoLookup = { repo: Repo } | { redirect: string } | null;

/** A repo by owner and name; a renamed repo answers with where it lives now. */
export async function fetchRepo(owner: string, name: string): Promise<RepoLookup> {
  const res = await fetch(`${serverApi()}/v1/code/repos/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`, {
    cache: "no-store",
    redirect: "manual",
  });
  if (res.status === 404) return null;
  if (res.status === 301 || res.status === 308) {
    const body = (await res.json().catch(() => null)) as { redirect?: string } | null;
    const to = body?.redirect ?? res.headers.get("location")?.match(/\/v1\/code\/repos\/([^/]+\/[^/?#]+)/)?.[1];
    return to ? { redirect: decodeURIComponent(to) } : null;
  }
  if (!res.ok) throw new Error(`roll code: ${res.status} ${res.statusText}`);
  return { repo: (await res.json()) as Repo };
}

export const lookupRepo = createServerFn({ method: "GET" })
  .validator((d: { owner: string; repo: string }) => d)
  .handler(({ data }) => fetchRepo(data.owner, data.repo));

export const loadOwner = createServerFn({ method: "GET" })
  .validator((name: string) => name)
  .handler(async ({ data: name }) => ({ owner: await orNull<Owner & { repos: Repo[] }>(serverCode().owner(name)), now: nowSeconds() }));

export const loadDirectory = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string; path: string }) => d)
  .handler(({ data }) => readDirectory(serverCode(), data.repo, data.rev, data.path));
