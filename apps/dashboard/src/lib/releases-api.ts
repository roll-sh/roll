/**
 * A repo's releases (docs/code/http-api.md, "Releases"), apart from `code-api.ts` so only the pages
 * that show releases load their calls. The types are `code-api.ts`'s.
 */

import { codeCall } from "./code-call";
import type { NewRelease, Release } from "./code-api";
import { getToken, requestSignIn } from "./code-token";
import { ROLL_API } from "./roll-api";

const enc = encodeURIComponent;
const rp = (repo: string) => {
  const [owner, name] = repo.split("/");
  return `/v1/code/repos/${enc(owner)}/${enc(name ?? "")}/releases`;
};
/** Each part of a tag encoded (it may hold `/`). */
const tagPath = (tag: string) => tag.split("/").map(enc).join("/");

export type ReleasesApi = ReturnType<typeof createReleasesApi>;

export function createReleasesApi(base: string, token?: string | (() => string | undefined), onUnauthorized?: () => void) {
  const { call } = codeCall(base, token, undefined, onUnauthorized);
  return {
    list: (repo: string, q: { before?: string; limit?: number } = {}) => {
      const s = new URLSearchParams(Object.entries(q).flatMap(([k, v]) => (v === undefined ? [] : [[k, String(v)]]))).toString();
      return call<Release[]>("GET", `${rp(repo)}${s ? `?${s}` : ""}`);
    },
    latest: (repo: string) => call<Release>("GET", `${rp(repo)}/latest`),
    byTag: (repo: string, tag: string) => call<Release>("GET", `${rp(repo)}/tags/${tagPath(tag)}`),
    create: (repo: string, r: NewRelease) => call<Release>("POST", rp(repo), r),
    update: (repo: string, id: string, patch: Partial<Pick<Release, "name" | "body" | "draft" | "prerelease">>) => call<Release>("PATCH", `${rp(repo)}/${enc(id)}`, patch),
    remove: (repo: string, id: string) => call<null>("DELETE", `${rp(repo)}/${enc(id)}`),
  };
}

/** The signed-in viewer's (anonymous without a token), as `codeApi` is. */
export const releasesApi = createReleasesApi(ROLL_API, getToken, requestSignIn);
