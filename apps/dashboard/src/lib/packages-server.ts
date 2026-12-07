/**
 * roll packages for the public roll.sh pages, read on the server: anonymously, so only public
 * packages are there. A signed-in viewer's browser reads again as them (`packages-data.ts`).
 */

import { createServerFn } from "@tanstack/react-start";
import { PAGE_VERSIONS, type OwnerPackages, type Package, type Version } from "./packages-api";
import { serverApi } from "./roll-api";

/** A package's page: the package and its newest tagged versions. */
export interface PackagePage {
  pkg: Package;
  /** Whether its owner is an organisation (their mark in the header is a square). */
  org: boolean;
  versions: Version[];
  /** Unix milliseconds, so the server and the browser say the same "3d ago". */
  now: number;
}

export type PackageLookup = PackagePage | { redirect: string } | null;

const enc = encodeURIComponent;
const at = (owner: string, name: string) => `/v1/packages/owners/${enc(owner)}/packages/${enc(name)}`;

const anonymous = (path: string) => fetch(`${serverApi()}${path}`, { cache: "no-store", redirect: "manual" });

/** How many packages the world reads of an owner's; null where this roll runs no registry (or the owner's unknown). */
export const loadOwnerPackages = createServerFn({ method: "GET" })
  .validator((owner: string) => owner)
  .handler(async ({ data: owner }): Promise<OwnerPackages | null> => {
    try {
      const res = await anonymous(`/v1/packages/owners/${enc(owner)}`);
      return res.ok ? ((await res.json()) as OwnerPackages) : null;
    } catch {
      // The tab is an extra on the owner's page: an API that can't be reached never takes the page down.
      return null;
    }
  });

/** A package by owner and name; a renamed owner answers with its name now. */
export const loadPackage = createServerFn({ method: "GET" })
  .validator((d: { owner: string; name: string }) => d)
  .handler(async ({ data }): Promise<PackageLookup> => {
    const res = await anonymous(at(data.owner, data.name));
    if (res.status === 301 || res.status === 308) {
      const body = (await res.json().catch(() => null)) as { redirect?: string } | null;
      return body?.redirect ? { redirect: body.redirect } : null;
    }
    if (res.status === 404) return null;
    if (!res.ok) throw new Error(`roll packages: ${res.status} ${res.statusText}`);
    const pkg = (await res.json()) as Package;
    const [versions, owner] = await Promise.all([
      anonymous(`${at(data.owner, data.name)}/versions?tagged=true&limit=${PAGE_VERSIONS}`),
      anonymous(`/v1/packages/owners/${enc(pkg.owner)}`),
    ]);
    return {
      pkg,
      org: owner.ok && ((await owner.json()) as OwnerPackages).kind === "org",
      versions: versions.ok ? ((await versions.json()) as Version[]) : [],
      now: Date.now(),
    };
  });



