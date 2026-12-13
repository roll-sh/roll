/**
 * A repo's releases (docs/code/http-api.md, "Releases"), apart from `code-api.ts` so only the pages
 * that show releases load their calls. The types are `code-api.ts`'s.
 */

import { codeCall } from "./code-call";
import type { NewRelease, Release, ReleaseAsset } from "./code-api";
import { ApiError } from "./code-call";
import { apiPath } from "./api-path";
import { withSession } from "./code-token";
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
  const { call, auth } = codeCall(base, token, undefined, onUnauthorized);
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
    /** A file's download by its release's tag and its name (`GET`), a link that stays the same: a
     *  link, or `DownloadLink` for a private repo read by token. */
    fileUrl: (repo: string, tag: string, name: string) => `${base}${apiPath(`${rp(repo)}/download/${tagPath(tag)}/${enc(name)}`)}`,
    /** A file for the release: its bytes as the body (never JSON), streamed by the browser. */
    uploadAsset: async (repo: string, id: string, file: File): Promise<ReleaseAsset> => {
      const res = await fetch(
        `${base}${apiPath(`${rp(repo)}/${enc(id)}/assets?name=${enc(file.name)}`)}`,
        withSession({ method: "POST", headers: { ...auth(), "content-type": file.type || "application/octet-stream" }, body: file }),
      );
      const data = await res.json().catch(() => null);
      if (!res.ok) throw new ApiError((data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`, res.status, data);
      return data as ReleaseAsset;
    },
    removeAsset: (repo: string, id: string, asset: string) => call<null>("DELETE", `${rp(repo)}/${enc(id)}/assets/${enc(asset)}`),
  };
}

/** The signed-in viewer's (anonymous without a token), as `codeApi` is. */
export const releasesApi = createReleasesApi(ROLL_API, getToken, requestSignIn);
