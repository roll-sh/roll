/**
 * Where a package page's data comes from, as `repo-data.ts` does it for repos: the server reads
 * anonymously (`packages-server.ts`), so a public package's page renders for everyone; a signed-in
 * viewer's browser asks as them, so a private package they can read is found and stays a 404 for
 * everyone else. Loaders `await import()` this module.
 */

import { notFound, redirect } from "@tanstack/react-router";
import { PAGE_VERSIONS, packageHref, packagesQuery, viewerPackages, type OwnerPackages } from "./packages-api";
import type { PackagePage } from "./packages-server";
import { asSomeone } from "./repo-data";
import { ApiError } from "./roll-api";

/** A 401 reads as nobody (a session that ended): ask as the world does. Anything else is thrown. */
const signedOut = (e: unknown) => {
  if (!(e instanceof ApiError && e.status === 401)) throw e;
};

/** An owner's packages, counted as this viewer reads them; null where this roll runs no registry. */
export async function findOwnerPackages(owner: string): Promise<OwnerPackages | null> {
  if (asSomeone()) {
    try {
      return await viewerPackages.owner(owner);
    } catch (e) {
      // The tab is an extra: only a session that ended asks again; any other failure hides it.
      if (!(e instanceof ApiError && e.status === 401)) return null;
    }
  }
  const { loadOwnerPackages } = await import("./packages-server");
  return loadOwnerPackages({ data: owner });
}

/**
 * A package's page, or the answer instead: a 404 (`notFound()`), or a 308 to the owner's name now.
 * `search` is the request's query, with its `?`.
 */
export async function findPackage(owner: string, name: string, search = ""): Promise<PackagePage> {
  const moved = (to: string) => redirect({ href: `${packageHref(to, name)}${search}`, statusCode: 308 });
  if (asSomeone()) {
    try {
      const pkg = await viewerPackages.get(owner, name);
      if (!pkg) throw notFound();
      // The browser followed a renamed owner's 308: the package says where it lives now.
      if (pkg.owner.toLowerCase() !== owner.toLowerCase()) throw moved(pkg.owner);
      const [versions, of] = await Promise.all([viewerPackages.versions(pkg.owner, pkg.name, { tagged: true, limit: PAGE_VERSIONS }), viewerPackages.owner(pkg.owner)]);
      return { pkg, org: of?.kind === "org", versions, now: Date.now() };
    } catch (e) {
      signedOut(e);
    }
  }
  const { loadPackage } = await import("./packages-server");
  const found = await loadPackage({ data: { owner, name } });
  if (!found) throw notFound();
  if ("redirect" in found) throw moved(found.redirect);
  return found;
}

/** `/packages/<owner>` names no package: the owner's Packages tab is that list. */
export const ownerPackagesTab = (owner: string) =>
  redirect({ href: `/${encodeURIComponent(owner)}${packagesQuery({ q: "", kind: "", sort: "updated", trash: false })}`, statusCode: 307 });
