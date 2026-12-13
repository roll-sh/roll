import { useState, type ReactNode } from "react";
import { getToken } from "@/lib/code-token";
import { noticeFailed } from "@/lib/notice";

/** The file name the server gave (`Content-Disposition`), else the URL's last part. */
function fileName(res: Response, url: string): string {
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
  const named = /filename="?([^";]+)"?/i.exec(cd)?.[1];
  return named ?? decodeURIComponent(new URL(url).pathname.split("/").pop() ?? "download");
}

/**
 * A download from roll's API (a revision's archive). A plain link carries a session's cookie but
 * never a token: when this browser reads with a token and the repo isn't public, the file is
 * fetched with it and saved from memory instead (an archive is at most 2 GiB; the server says
 * past that). A public repo, or a session, keeps the plain link and the browser's own download.
 */
export function DownloadLink({ href, open, className, children }: { href: string; open: boolean; className?: string; children: ReactNode }) {
  const [busy, setBusy] = useState(false);
  const save = async () => {
    setBusy(true);
    try {
      const res = await fetch(href, { headers: { authorization: `Bearer ${getToken()}` } });
      if (!res.ok) {
        const body = (await res.json().catch(() => null)) as { error?: string } | null;
        throw new Error(body?.error ?? `${res.status} ${res.statusText}`);
      }
      const url = URL.createObjectURL(await res.blob());
      const a = document.createElement("a");
      a.href = url;
      a.download = fileName(res, href);
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 60_000);
    } catch (e) {
      noticeFailed("The download didn't start", e);
    } finally {
      setBusy(false);
    }
  };
  return (
    <a
      href={href}
      download
      aria-busy={busy || undefined}
      className={className}
      onClick={(e) => {
        if (open || !getToken()) return;
        e.preventDefault();
        if (!busy) void save();
      }}
    >
      {children}
    </a>
  );
}
