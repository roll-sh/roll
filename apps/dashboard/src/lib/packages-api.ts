/**
 * Client for roll packages' control API (`crates/packages-control`, `/v1/packages`): an OCI
 * registry under roll code's owners. The contract is docs/packages/http-api.md and the types below
 * are its "Shapes". Change both together. Registry clients use `/v2` (docker, helm, oras); the
 * dashboard never does.
 *
 * In the browser, calls go out as the viewer (`call`: their session or saved token). Public pages
 * read on the server anonymously with `publicPackages(serverApi())`, so only public packages are
 * there, and the browser asks again as the viewer, as `repo-data.ts` does for repos.
 */

import { ApiError, call, callPage, callQuiet } from "./roll-api";

// ── shapes (docs/packages/http-api.md) ──

/** `sha256:<64 hex>`. */
export type Digest = string;

export const PACKAGE_KINDS = ["container", "helm", "wasm", "artifact"] as const;
export type PackageKind = (typeof PACKAGE_KINDS)[number];

export const VERSION_KINDS = ["image", "index", "helm", "wasm", "signature", "sbom", "attestation", "artifact"] as const;
export type VersionKind = (typeof VERSION_KINDS)[number];

export type PackageVisibility = "public" | "private";

/** Who pushed or tagged: a person's handle, an agent's name, a roll token's name, the operator, or roll itself (retention, the trash). */
export interface Identity {
  kind: "person" | "agent" | "token" | "admin" | "roll";
  name: string;
}

export interface Platform {
  os: string;
  architecture: string;
  variant?: string;
  os_version?: string;
}

/** `GET /v1/packages`: where the registry is (`roll login`'s and the pull commands' host). */
export interface PackagesInfo {
  /** What image names start with: `roll.sh`, `localhost:7070`. */
  host: string;
  /** `ROLL_PACKAGES_URL`. */
  url: string;
  /** Docker's token endpoint: `<url>/v2/token`. */
  realm: string;
  /** Where uploads (and big reads) go when the main host is behind a proxy that caps bodies. */
  data_url: string | null;
  limits: { max_blob_bytes: number; max_manifest_bytes: number; trash_days: number };
}

export interface OwnerPackages {
  owner: string;
  kind: "user" | "org";
  /** The packages the caller can read, not in the trash. */
  packages: number;
  /** The owner's managers only. */
  stored_bytes: number | null;
  can_manage: boolean;
}

export interface PackageRepo {
  full_name: string;
  visibility: PackageVisibility;
}

export interface PackageSummary {
  /** `pkg_…`. */
  id: string;
  owner: string;
  /** Below the owner: `api`, `shop/web`. */
  name: string;
  /** `acme/shop/web`. */
  full_name: string;
  /** `roll.sh/acme/shop/web`. */
  image: string;
  kind: PackageKind;
  /** Effective: the linked repo's while `follows_repo`. */
  visibility: PackageVisibility;
  follows_repo: boolean;
  /** Null when it isn't linked, or the caller can't read the repo. */
  repo: PackageRepo | null;
  description: string | null;
  /** The newest tagged version. */
  latest: { tag: string; digest: Digest; pushed_at: number } | null;
  tags: number;
  versions: number;
  /** Distinct blobs linked. */
  size_bytes: number;
  pulls: number;
  pulls_30d: number;
  created_at: number;
  /** The last push. */
  updated_at: number;
  /** Only in the trash listing (`deleted: true`). */
  deleted_at: number | null;
  purge_at: number | null;
}

export interface Retention {
  /** Untagged versions older than this many days are deleted; null keeps every version. */
  untagged_days: number | null;
}

export interface Package extends PackageSummary {
  /** What a manager set, before following the repo. */
  visibility_set: PackageVisibility;
  /** Set by hand; null: the newest tagged version's description annotation. */
  description_set: string | null;
  retention: Retention;
  /** `docker pull roll.sh/acme/api:1.4.0`, `helm pull oci://…`, `oras pull …`. */
  pull_command: string;
  /** The latest version's. */
  platforms: Platform[];
  viewer: { can_write: boolean; can_manage: boolean };
}

export interface Version {
  digest: Digest;
  media_type: string;
  artifact_type: string | null;
  kind: VersionKind;
  tags: string[];
  /** Manifest, config and layers; an index's children counted once each. */
  size_bytes: number;
  platforms: Platform[];
  /** The kept `org.opencontainers.image.*` keys. */
  annotations: Record<string, string>;
  pushed_at: number;
  pushed_by: Identity;
  pulls: number;
  last_pulled_at: number | null;
  /** Signatures, SBOMs and attestations that refer to it, by artifact type. */
  referrers: { artifact_type: string; count: number }[];
}

export interface Descriptor {
  media_type: string;
  digest: Digest;
  size: number;
  artifact_type?: string;
  platform?: Platform;
  annotations?: Record<string, string>;
}

export interface VersionDetail extends Version {
  subject: Digest | null;
  /** Images and artifacts. */
  config: Descriptor | null;
  layers: Descriptor[];
  /** An index's children. */
  manifests: Descriptor[];
  /** Indexes in the package that list it. */
  parents: Digest[];
  /** What refers to it (at most 100). */
  referrers_list: Descriptor[];
  /** By digest. */
  pull_command: string;
}

export interface PackageTag {
  tag: string;
  digest: Digest;
  updated_at: number;
  updated_by: Identity;
}

export interface PackagePulls {
  days: { day: string; pulls: number; bytes: number }[];
}

export interface OwnerPackagesUsage {
  stored_bytes: number;
  /** `stored_bytes`: the day's average. `internal_bytes`: roll apps' own pulls (free). */
  days: { day: string; stored_bytes: number; egress_bytes: number; internal_bytes: number }[];
}

/** What `PATCH …/packages/{name}` changes: the fields given. `repo: null` unlinks (and makes it private). */
export interface PackagePatch {
  visibility?: PackageVisibility;
  follows_repo?: boolean;
  /** `<repo>` or `<owner>/<repo>`: one of the package's owner's. */
  repo?: string | null;
  /** At most 4000 characters; null follows the annotations again. */
  description?: string | null;
}

export type PackageSort = "updated" | "name" | "pulls";

export interface PackageListQuery {
  q?: string;
  kind?: PackageKind;
  visibility?: PackageVisibility;
  sort?: PackageSort;
  /** The trash instead (managers only). */
  deleted?: boolean;
  limit?: number;
  after?: string;
}

export interface VersionListQuery {
  /** true: tagged only; false: untagged only. */
  tagged?: boolean;
  kind?: VersionKind;
  limit?: number;
  after?: string;
}

/** A page of a list, and where the next one starts (`X-Roll-Next-After`; null: the last page). */
export interface Paged<T> {
  page: T[];
  next: string | null;
}

/** The control API's refusal codes (docs/packages/http-api.md). Branch on these, never on `error`'s words. */
export type PackagesErrorCode = "invalid" | "not_linked" | "repo_not_owned" | "in_trash" | "not_in_trash" | "name_taken";

// ── names ──

/** One component of a name below the owner (OCI's grammar). */
const COMPONENT = /^[a-z0-9]+(?:(?:\.|_|__|-+)[a-z0-9]+)*$/;
/** Components that would make a `/v2` path read two ways. */
const RESERVED_COMPONENTS = new Set(["blobs", "manifests", "tags", "referrers", "uploads"]);

/** Whether `name` (below the owner) is a package name roll takes: 1–4 components, at most 200 characters. */
export function validPackageName(name: string): boolean {
  const parts = name.split("/");
  return name.length > 0 && name.length <= 200 && parts.length <= 4 && parts.every((p) => COMPONENT.test(p) && !RESERVED_COMPONENTS.has(p));
}

/** A package's page in the dashboard: `/packages/acme/shop/web` (the name's slashes kept). */
export function packageHref(owner: string, name: string): string {
  return `/packages/${encodeURIComponent(owner)}/${name.split("/").map(encodeURIComponent).join("/")}`;
}

/** An image reference: `roll.sh/acme/api:1.4.0`, or `…@sha256:…` for a digest. */
export function imageRef(host: string, fullName: string, ref?: string): string {
  if (!ref) return `${host}/${fullName}`;
  return ref.startsWith("sha256:") ? `${host}/${fullName}@${ref}` : `${host}/${fullName}:${ref}`;
}

/** A digest as people read it: the algorithm dropped, the first 12 hex. */
export const shortDigest = (d: Digest) => d.replace(/^sha256:/, "").slice(0, 12);

// ── paths ──

const enc = encodeURIComponent;

function qs(q: Record<string, string | number | boolean | undefined>): string {
  const p = Object.entries(q).filter(([, v]) => v !== undefined);
  return p.length ? `?${p.map(([k, v]) => `${k}=${enc(String(v))}`).join("&")}` : "";
}

const owner = (o: string) => `/v1/packages/owners/${enc(o)}`;
/** The name is one segment: its slashes are encoded (`shop%2Fweb`). */
const pkg = (o: string, name: string) => `${owner(o)}/packages/${enc(name)}`;

// ── calls ──

export const packagesApi = {
  info: () => call<PackagesInfo>("GET", "/v1/packages"),
  owner: (o: string) => call<OwnerPackages>("GET", owner(o)),
  /** One page; follow `next` (rows the caller can't read are left out after the page is cut, so never count rows). */
  list: async (o: string, query: PackageListQuery = {}): Promise<Paged<PackageSummary>> => {
    const { page, next } = await callPage<PackageSummary[]>(`${owner(o)}/packages${qs({ ...query })}`);
    return { page, next };
  },
  /** Managers only. */
  usage: (o: string, days?: number) => call<OwnerPackagesUsage>("GET", `${owner(o)}/usage${qs({ days })}`),
  get: (o: string, name: string) => call<Package>("GET", pkg(o, name)),
  /** Managers only. 409 `repo_not_owned`, `not_linked`. */
  update: (o: string, name: string, patch: PackagePatch) => call<Package>("PATCH", pkg(o, name), patch),
  setRetention: (o: string, name: string, untagged_days: number | null) => call<Retention>("PUT", `${pkg(o, name)}/retention`, { untagged_days }),
  /** To the trash for `limits.trash_days`; managers only. */
  remove: (o: string, name: string) => call<null>("DELETE", pkg(o, name)),
  /** 409 `not_in_trash`. */
  restore: (o: string, name: string) => call<Package>("POST", `${pkg(o, name)}/restore`),
  versions: async (o: string, name: string, query: VersionListQuery = {}): Promise<Paged<Version>> => {
    const { page, next } = await callPage<Version[]>(`${pkg(o, name)}/versions${qs({ ...query })}`);
    return { page, next };
  },
  version: (o: string, name: string, digest: Digest) => call<VersionDetail>("GET", `${pkg(o, name)}/versions/${enc(digest)}`),
  /** The manifest and every tag on it; managers only. */
  deleteVersion: (o: string, name: string, digest: Digest) => call<null>("DELETE", `${pkg(o, name)}/versions/${enc(digest)}`),
  tags: async (o: string, name: string, query: { limit?: number; after?: string } = {}): Promise<Paged<PackageTag>> => {
    const { page, next } = await callPage<PackageTag[]>(`${pkg(o, name)}/tags${qs({ ...query })}`);
    return { page, next };
  },
  /** The tag only; the version stays. Writers. */
  untag: (o: string, name: string, tag: string) => call<null>("DELETE", `${pkg(o, name)}/tags/${enc(tag)}`),
  pulls: (o: string, name: string, days?: number) => call<PackagePulls>("GET", `${pkg(o, name)}/pulls${qs({ days })}`),
  /** The packages linked to a repo that the caller can read (at most 100). */
  forRepo: (o: string, repo: string) => call<PackageSummary[]>("GET", `/v1/packages/repos/${enc(o)}/${enc(repo)}`),
};

/** Whether a refusal is the control API's `code` (`repo_not_owned`, `in_trash`…). */
export function isPackagesError(e: unknown, code: PackagesErrorCode): boolean {
  return e instanceof ApiError && e.code === code;
}

/** What a public page reads anonymously: only public packages. 404 is null, not an error. */
export interface PublicPackages {
  list: (o: string, query?: PackageListQuery) => Promise<Paged<PackageSummary>>;
  get: (o: string, name: string) => Promise<Package | null>;
  versions: (o: string, name: string, query?: VersionListQuery) => Promise<Paged<Version>>;
  forRepo: (o: string, repo: string) => Promise<PackageSummary[]>;
}

/**
 * Anonymous reads against `base` (`serverApi()` on the server), for public pages' loaders: no
 * session, no token, no sign-in prompt, never a remembered answer.
 */
export function publicPackages(base: string): PublicPackages {
  const get = async (path: string): Promise<Response | null> => {
    const res = await fetch(`${base}${path}`, { cache: "no-store", redirect: "manual" });
    // A renamed owner answers 308: the page's own loader redirects (public-pages.ts), so here it's nothing.
    if (res.status === 404 || (res.status >= 300 && res.status < 400)) return null;
    if (!res.ok) throw new Error(`roll packages: ${res.status} ${res.statusText}`);
    return res;
  };
  const paged = async <T>(path: string): Promise<Paged<T>> => {
    const res = await get(path);
    if (!res) return { page: [], next: null };
    return { page: (await res.json()) as T[], next: res.headers.get("x-roll-next-after") };
  };
  return {
    list: (o, query = {}) => paged<PackageSummary>(`${owner(o)}/packages${qs({ ...query })}`),
    get: async (o, name) => {
      const res = await get(pkg(o, name));
      return res ? ((await res.json()) as Package) : null;
    },
    versions: (o, name, query = {}) => paged<Version>(`${pkg(o, name)}/versions${qs({ ...query })}`),
    forRepo: async (o, repo) => {
      const res = await get(`/v1/packages/repos/${enc(o)}/${enc(repo)}`);
      return res ? ((await res.json()) as PackageSummary[]) : [];
    },
  };
}

/** A quiet read's 404 as null; any other refusal is thrown (a 401: the session ended). */
async function found<T>(path: string): Promise<T | null> {
  try {
    return await callQuiet<T>(path);
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return null;
    throw e;
  }
}

/**
 * What a public page's loader reads in a signed-in browser, as the viewer: the same answers as
 * `publicPackages`, plus the private packages they can read. Quiet: a refusal here never opens a
 * sign-in prompt (the loader asks again as the world does, lib/packages-data.ts).
 */
export const viewerPackages = {
  owner: (o: string) => found<OwnerPackages>(owner(o)),
  get: (o: string, name: string) => found<Package>(pkg(o, name)),
  versions: async (o: string, name: string, query: VersionListQuery = {}) => (await found<Version[]>(`${pkg(o, name)}/versions${qs({ ...query })}`)) ?? [],
  /** The packages linked to a repo; none where this roll runs no registry. */
  forRepo: async (o: string, repo: string) => (await found<PackageSummary[]>(`/v1/packages/repos/${enc(o)}/${enc(repo)}`)) ?? [],
};

/** The tagged versions a package's Overview shows. */
export const PAGE_VERSIONS = 8;

/** A package's kind, as people say it. */
export const KIND_LABEL: Record<PackageKind, string> = { container: "Container image", helm: "Helm chart", wasm: "WebAssembly module", artifact: "Artifact" };

/** A platform as `linux/arm64/v8`. */
export const platformName = (p: Platform) => [p.os, p.architecture, p.variant].filter(Boolean).join("/");

/** The platforms worth showing: an index's attestation manifests say `unknown/unknown`. */
export const realPlatforms = (ps: Platform[]) => ps.filter((p) => p.os !== "unknown");

/** What a referrer's or a version's artifact type is, as people say it. */
export function artifactLabel(type: string | null | undefined): string {
  if (!type) return "Artifact";
  if (/cosign|sigstore|notary|signature/i.test(type)) return "Signature";
  if (/spdx|cyclonedx|sbom/i.test(type)) return "SBOM";
  if (/in-toto|attestation|provenance|slsa/i.test(type)) return "Attestation";
  if (/helm/i.test(type)) return "Helm chart";
  if (/wasm/i.test(type)) return "WebAssembly";
  return type;
}

/** How to pull a package's newest tagged version with the tool its kind is made for (the package's page has the API's own). */
export function pullCommand(p: Pick<PackageSummary, "image" | "kind" | "latest">): string {
  const tag = p.latest?.tag;
  if (p.kind === "helm") return `helm pull oci://${p.image}${tag ? ` --version ${tag}` : ""}`;
  const ref = tag ? `${p.image}:${tag}` : p.image;
  return p.kind === "container" ? `docker pull ${ref}` : `oras pull ${ref}`;
}

// ── the Packages tab's filter (`/<owner>?tab=packages&q=…`) ──

export interface PackagesFilter {
  q: string;
  kind: PackageKind | "";
  sort: PackageSort;
  /** The trash instead (managers). */
  trash: boolean;
}

const SORTS: PackageSort[] = ["updated", "name", "pulls"];

export function readPackagesFilter(search: Record<string, string | undefined>): PackagesFilter {
  return {
    q: (search.q ?? "").trim(),
    kind: PACKAGE_KINDS.find((k) => k === search.kind) ?? "",
    sort: SORTS.find((s) => s === search.sort) ?? "updated",
    trash: search.view === "trash",
  };
}

/** The filter as a query, leaving out what's the default. */
export function packagesQuery(f: PackagesFilter): string {
  const p = new URLSearchParams({ tab: "packages" });
  if (f.trash) p.set("view", "trash");
  if (f.q) p.set("q", f.q);
  if (f.kind) p.set("kind", f.kind);
  if (f.sort !== "updated") p.set("sort", f.sort);
  return `?${p.toString()}`;
}
