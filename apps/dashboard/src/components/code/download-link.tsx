import { useState, type ReactNode } from "react";
import { getToken } from "@/lib/code-token";
import { noticeFailed } from "@/lib/notice";
import { saveWithToken } from "@/lib/token-download";

/**
 * A download from roll's API (a revision's archive, a release's file). A plain link carries a
 * session's cookie but never a token: when this browser reads with a token and the repo isn't
 * public, the file is fetched with it (`lib/token-download.ts`), written to disk as it comes where
 * the browser can, its progress beside the link. A public repo, or a session, keeps the plain link
 * and the browser's own download.
 */
export function DownloadLink({
  href,
  open,
  className,
  children,
  view = false,
  label,
  title,
}: {
  href: string;
  open: boolean;
  className?: string;
  children: ReactNode;
  /** A link to look at (a file's Raw): no `download`, so the browser shows it. Read with a token it's
   *  still saved, never shown from memory: a hostile repo's HTML or SVG would run as the dashboard. */
  view?: boolean;
  label?: string;
  title?: string;
}) {
  const [busy, setBusy] = useState(false);
  const [pct, setPct] = useState<number | null>(null);
  const save = async () => {
    setBusy(true);
    setPct(null);
    try {
      await saveWithToken(href, setPct);
    } catch (e) {
      noticeFailed("The download failed", e);
    } finally {
      setBusy(false);
      setPct(null);
    }
  };
  return (
    <a
      href={href}
      download={view ? undefined : true}
      aria-label={label}
      title={title}
      aria-busy={busy || undefined}
      className={className}
      onClick={(e) => {
        if (open || !getToken()) return;
        e.preventDefault();
        if (!busy) void save();
      }}
      // A middle click opens the bare address, which a token reader can't: it saves too.
      onAuxClick={(e) => {
        if (e.button !== 1 || open || !getToken()) return;
        e.preventDefault();
        if (!busy) void save();
      }}
    >
      {children}
      {busy && pct !== null && <span className="ml-1 font-mono text-[11px] text-subtle tabular-nums">{pct}%</span>}
    </a>
  );
}
