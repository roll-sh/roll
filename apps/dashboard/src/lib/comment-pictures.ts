/**
 * Pictures in comments (GitHub's paste, drop or pick into a comment box): uploaded to the repo
 * (`POST …/attachments`, docs/code/http-api.md), written into the comment as `![name](url)`, and
 * shown only when the URL is one of roll's own (a comment never makes its readers' browsers ask
 * someone else's server for anything). A private repo's picture is read with the viewer's
 * credentials.
 */

import { ApiError } from "./code-call";
import { getToken, readyToWrite, withSession } from "./code-token";
import { apiUrl, ROLL_API } from "./roll-api";

/** What roll takes: a browser shows these safely (never SVG). */
export const PICTURE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"];
export const MAX_PICTURE = 10 << 20;

export interface Picture {
  id: string;
  name: string;
  content_type: string;
  size: number;
  url: string;
  markdown: string;
}

const auth = (): Record<string, string> => {
  const t = getToken();
  return t ? { authorization: `Bearer ${t}` } : {};
};
const enc = encodeURIComponent;

/** Why a file isn't one roll takes, before it's sent; null when it is. */
export function refusal(file: { type: string; size: number; name: string }): string | null {
  if (!PICTURE_TYPES.includes(file.type)) return `${file.name || "That file"} isn't a PNG, JPEG, GIF or WebP picture.`;
  if (file.size > MAX_PICTURE) return `${file.name || "That picture"} is over 10 MiB.`;
  return null;
}

/** A picture for a comment in `repo` (`owner/name`), as the viewer. */
export async function uploadPicture(repo: string, file: File): Promise<Picture> {
  await readyToWrite("POST");
  const [owner, name] = repo.split("/");
  const url = apiUrl(`/v1/code/repos/${enc(owner)}/${enc(name)}/attachments?name=${enc(file.name || "image")}`);
  const res = await fetch(url, withSession({ method: "POST", headers: { ...auth(), "content-type": file.type }, body: file }));
  const data = (await res.json().catch(() => null)) as (Picture & { error?: string }) | null;
  if (!res.ok || !data) throw new ApiError(data?.error ?? `${res.status} ${res.statusText}`, res.status, data);
  return data;
}

const PICTURE_PATH = /^\/v1\/code\/repos\/[^/?#]+\/[^/?#]+\/attachments\/att_[A-Za-z0-9_-]+$/;

/** Whether `src` is one of roll's own comment pictures (this API's, by its path). */
export function isPicture(src: string): boolean {
  try {
    const u = new URL(src);
    return u.origin === new URL(ROLL_API).origin && PICTURE_PATH.test(u.pathname) && !u.search && !u.hash;
  } catch {
    return false;
  }
}

/** A picture the browser couldn't load as an `<img>` (a private repo's, read by token): its
 *  bytes as the viewer reads them, as a blob URL the caller revokes. */
export async function readPicture(src: string): Promise<string> {
  const res = await fetch(src, withSession({ headers: auth() }));
  if (!res.ok) throw new ApiError(`${res.status} ${res.statusText}`, res.status, null);
  return URL.createObjectURL(await res.blob());
}

/** What a comment holds while a picture goes up (GitHub's), then its markdown takes its place. */
export function uploadingText(name: string, n: number): string {
  return `![Uploading ${name.replace(/[[\]]/g, "") || "image"} (${n})…]()`;
}

/** The placeholders of uploads going on in this page now (one from before a reload never ends). */
export const inFlight = new Set<string>();

/** Whether `text` still waits on a picture going up: it can't be sent yet. */
export function uploading(text: string): boolean {
  for (const h of inFlight) if (text.includes(h)) return true;
  return false;
}
