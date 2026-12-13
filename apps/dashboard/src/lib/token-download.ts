/**
 * A download fetched with this browser's token, for `DownloadLink` (a plain link can't carry one).
 * Where the browser can write a file as its bytes come (Chromium's File System Access save
 * picker), they go straight to disk, never held whole; elsewhere they're held until the end and
 * saved from memory (a file is at most 2 GiB: the server refuses past that).
 */

import { getToken } from "./code-token";

type SavePicker = (options: { suggestedName?: string }) => Promise<FileSystemFileHandle>;

/** The name a URL's last part gives, before the server's answer names it. */
function urlName(url: string): string {
  try {
    return decodeURIComponent(new URL(url).pathname.split("/").pop() || "download");
  } catch {
    return "download";
  }
}

/** The file name the server gave (`Content-Disposition`), else the URL's last part. */
export function fileName(res: Response, url: string): string {
  const cd = res.headers.get("content-disposition") ?? "";
  // The UTF-8 name first (RFC 6266's `filename*`), then the plain one.
  const utf8 = /filename\*=UTF-8''([^;]+)/i.exec(cd)?.[1];
  if (utf8) {
    try {
      return decodeURIComponent(utf8);
    } catch {
      // A malformed one: the plain name below.
    }
  }
  return /filename="?([^";]+)"?/i.exec(cd)?.[1] ?? urlName(url);
}

/**
 * Fetch `href` with the token and save it, telling `onProgress` how far it is (0–100, when the
 * answer says its length). Resolves once it's saved, or at once when the person closes the save
 * picker; a failed download leaves no half-written file.
 */
export async function saveWithToken(href: string, onProgress: (pct: number) => void): Promise<void> {
  const picker = (globalThis as { showSaveFilePicker?: SavePicker }).showSaveFilePicker;
  let sink: FileSystemWritableFileStream | null = null;
  if (picker) {
    try {
      sink = await (await picker({ suggestedName: urlName(href) })).createWritable();
    } catch (e) {
      if (e instanceof DOMException && e.name === "AbortError") return;
      // Refused for another reason (the click's activation ran out): saved from memory instead.
    }
  }
  try {
    const res = await fetch(href, { headers: { authorization: `Bearer ${getToken()}` } });
    if (!res.ok) {
      const body = (await res.json().catch(() => null)) as { error?: string } | null;
      throw new Error(body?.error ?? `${res.status} ${res.statusText}`);
    }
    const total = Number(res.headers.get("content-length")) || 0;
    let got = 0;
    const counted = res.body?.pipeThrough(
      new TransformStream<Uint8Array, Uint8Array>({
        transform(chunk, out) {
          got += chunk.byteLength;
          if (total) onProgress(Math.min(100, Math.floor((got * 100) / total)));
          out.enqueue(chunk);
        },
      }),
    );
    if (sink && counted) {
      // `pipeTo` closes the file when the bytes end (and discards it when they fail).
      const file = sink;
      sink = null;
      await counted.pipeTo(file);
      return;
    }
    const url = URL.createObjectURL(await new Response(counted ?? null).blob());
    const a = document.createElement("a");
    a.href = url;
    a.download = fileName(res, href);
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  } finally {
    await sink?.abort().catch(() => {});
  }
}
