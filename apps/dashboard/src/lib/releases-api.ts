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

/** A release file's part, at most (the server's `MAX_PART`): under Cloudflare's 100 MB request limit. */
export const PART_SIZE = 64 * 1024 * 1024;

/** roll couldn't be reached (the request never got an answer): a part is sent again. */
class Unreachable extends Error {
  constructor() {
    super("The upload failed: roll couldn't be reached");
  }
}

/** Waits (1 s, 2 s, 4 s) between tries; tests shorten it. */
export const retryWait = { ms: 1000 };

/**
 * `attempt` again, up to three more times, when roll couldn't be reached or was busy (429, or its
 * edge couldn't reach it: 502, 503, 504), waiting longer each time; stopped by `signal`.
 */
async function again<T>(attempt: () => Promise<T>, signal?: AbortSignal): Promise<T> {
  for (let n = 0; ; n++) {
    try {
      return await attempt();
    } catch (e) {
      const busy = e instanceof Unreachable || (e instanceof ApiError && [429, 502, 503, 504].includes(e.status));
      if (!busy || n >= 3 || signal?.aborted) throw e;
      await new Promise((r) => setTimeout(r, retryWait.ms * 2 ** n));
    }
  }
}

export type ReleasesApi = ReturnType<typeof createReleasesApi>;

export function createReleasesApi(base: string, token?: string | (() => string | undefined), onUnauthorized?: () => void) {
  const { call, auth } = codeCall(base, token, undefined, onUnauthorized);
  /** `body` sent to `path` by XHR (fetch can't report an upload's progress), its answer's JSON. */
  const send = (path: string, method: "POST" | "PUT", body: Blob, type: string, onProgress: (loaded: number) => void, signal?: AbortSignal) =>
    new Promise<unknown>((resolve, reject) => {
      const cancelled = () => new DOMException("The upload was cancelled", "AbortError");
      if (signal?.aborted) return reject(cancelled());
      const xhr = new XMLHttpRequest();
      xhr.open(method, `${base}${apiPath(path)}`);
      const init = withSession({ method, headers: { ...auth(), "content-type": type } });
      xhr.withCredentials = init.credentials === "include";
      for (const [k, v] of Object.entries((init.headers ?? {}) as Record<string, string>)) xhr.setRequestHeader(k, v);
      xhr.upload.onprogress = (e) => onProgress(e.loaded);
      xhr.onload = () => {
        let data: unknown = null;
        try {
          data = xhr.responseText ? JSON.parse(xhr.responseText) : null;
        } catch {
          data = null;
        }
        if (xhr.status >= 200 && xhr.status < 300) return resolve(data);
        if (xhr.status === 401) onUnauthorized?.();
        reject(new ApiError((data as { error?: string } | null)?.error ?? `${xhr.status} ${xhr.statusText}`, xhr.status, data));
      };
      xhr.onerror = () => reject(new Unreachable());
      xhr.onabort = () => reject(cancelled());
      signal?.addEventListener("abort", () => xhr.abort(), { once: true });
      xhr.send(body);
    });
  return {
    list: (repo: string, q: { before?: string; limit?: number } = {}) => {
      const s = new URLSearchParams(Object.entries(q).flatMap(([k, v]) => (v === undefined ? [] : [[k, String(v)]]))).toString();
      return call<Release[]>("GET", `${rp(repo)}${s ? `?${s}` : ""}`);
    },
    latest: (repo: string) => call<Release>("GET", `${rp(repo)}/latest`),
    /** Notes as GitHub generates them: what landed since the previous release (nothing stored). */
    notes: (repo: string, q: { tag: string; target?: string; previous?: string }) => call<{ name: string; body: string }>("POST", `${rp(repo)}/notes`, q),
    /** Whether the signed-in person watches the repo's releases (into their inbox). */
    watching: (repo: string) => call<{ watching: boolean }>("GET", `${rp(repo)}/watch`),
    setWatching: (repo: string, on: boolean) => call<null>(on ? "PUT" : "DELETE", `${rp(repo)}/watch`),
    byTag: (repo: string, tag: string) => call<Release>("GET", `${rp(repo)}/tags/${tagPath(tag)}`),
    create: (repo: string, r: NewRelease) => call<Release>("POST", rp(repo), r),
    update: (repo: string, id: string, patch: Partial<Pick<Release, "name" | "body" | "draft" | "prerelease">>) => call<Release>("PATCH", `${rp(repo)}/${enc(id)}`, patch),
    remove: (repo: string, id: string) => call<null>("DELETE", `${rp(repo)}/${enc(id)}`),
    /** A file's download by its release's tag and its name (`GET`), a link that stays the same: a
     *  link, or `DownloadLink` for a private repo read by token. */
    fileUrl: (repo: string, tag: string, name: string) => `${base}${apiPath(`${rp(repo)}/download/${tagPath(tag)}/${enc(name)}`)}`,
    /**
     * A file for the release. Up to `partSize` (64 MiB) its bytes are one request's body; past it they
     * go in parts, each its own request under the 100 MB a proxy in front lets through (Cloudflare on
     * api.roll.sh), each sent again when roll couldn't be reached or was busy, then finished. Progress is
     * the whole file's. `signal` stops it (an `AbortError`); a file stopped or failed in parts is
     * deleted, so its name is free again.
     */
    uploadAsset: async (
      repo: string,
      id: string,
      file: File,
      {
        onProgress,
        signal,
        partSize = PART_SIZE,
        replaces,
      }: { onProgress?: (loaded: number, total: number) => void; signal?: AbortSignal; partSize?: number; replaces?: string } = {},
    ): Promise<ReleaseAsset> => {
      const type = file.type || "application/octet-stream";
      const assets = `${rp(repo)}/${enc(id)}/assets`;
      // In place of another of the release's files (its id): it takes that one's place once it's in.
      const instead = replaces ? `&replaces=${enc(replaces)}` : "";
      if (file.size <= partSize) {
        // One key for every try: one sent again after its answer was lost gets the stored file back.
        const key = crypto.randomUUID();
        return (await again(() => send(`${assets}?name=${enc(file.name)}${instead}&key=${key}`, "POST", file, type, (loaded) => onProgress?.(loaded, file.size), signal), signal)) as ReleaseAsset;
      }
      const begun = await call<{ id: string; part_size: number; parts: number }>(
        "POST",
        `${assets}/uploads?name=${enc(file.name)}&size=${file.size}&part_size=${partSize}&content_type=${enc(type)}${instead}`,
      );
      try {
        for (let n = 0; n < begun.parts; n++) {
          const from = n * begun.part_size;
          const part = file.slice(from, Math.min(file.size, from + begun.part_size));
          await again(() => send(`${assets}/${enc(begun.id)}/parts/${n}`, "PUT", part, "application/octet-stream", (loaded) => onProgress?.(from + loaded, file.size), signal), signal);
        }
        return await call<ReleaseAsset>("POST", `${assets}/${enc(begun.id)}/complete`);
      } catch (e) {
        void call("DELETE", `${assets}/${enc(begun.id)}`).catch(() => {});
        throw e;
      }
    },
    removeAsset: (repo: string, id: string, asset: string) => call<null>("DELETE", `${rp(repo)}/${enc(id)}/assets/${enc(asset)}`),
    /** A file renamed: its bytes, digest and downloads stay. */
    renameAsset: (repo: string, id: string, asset: string, name: string) => call<ReleaseAsset>("PATCH", `${rp(repo)}/${enc(id)}/assets/${enc(asset)}`, { name }),
  };
}

/** The signed-in viewer's (anonymous without a token), as `codeApi` is. */
export const releasesApi = createReleasesApi(ROLL_API, getToken, requestSignIn);
