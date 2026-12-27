import { Boxes, Database, Inbox, ListChecks, Package, Search, Waves, Zap, type LucideIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { endpointSlower, qrUrl, type EndpointTime, type PreviewKind, type TextDiff } from "@/lib/previews-api";
import { errorText } from "./previews-common";

/**
 * A preview's small parts that a change's page shows too (its kind's icon, its words, API and
 * endpoints against main, a service's phone code): here, so that page doesn't load the whole
 * preview sheet (and its session replay) to show them.
 */

export const PREVIEW_KIND_ICON: Record<PreviewKind, LucideIcon> = {
  postgres: Database,
  redis: Zap,
  nosql: Boxes,
  stream: Waves,
  bucket: Package,
  queue: Inbox,
  tasks: ListChecks,
  search: Search,
  neon: Database,
};

export function TextAgainst({ diff, branch, what = "words" }: { diff: TextDiff; branch: string; what?: "words" | "api" }) {
  if (diff.added_n + diff.removed_n === 0) return null;
  // Without the lines, for who may not read them, the counts above say it all.
  const listed = diff.added.length + diff.removed.length;
  const more = listed && diff.added_n + diff.removed_n - listed;
  const label = what === "api" ? `Its API against ${branch}` : `Its words against ${branch}`;
  return (
    <div className="mt-1.5 text-[13px]" aria-label={label}>
      <p className={what === "api" && diff.removed_n > 0 ? "text-danger" : "text-muted"}>
        {what === "api" ? `${label}: ${diff.added_n} added, ${diff.removed_n} removed${diff.removed_n > 0 ? " (breaking for its callers)" : ""}` : `${label}: ${diff.added_n} new, ${diff.removed_n} gone`}
      </p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[12.5px] [overflow-wrap:anywhere]">
        {diff.removed.map((l, i) => (
          <li key={`-${i}`} className="text-subtle line-through decoration-white/20">
            − {l}
          </li>
        ))}
        {diff.added.map((l, i) => (
          <li key={`+${i}`} className="text-fg">
            + {l}
          </li>
        ))}
      </ul>
      {more > 0 && <p className="mt-0.5 text-subtle">and {more} more lines</p>}
    </div>
  );
}

/** The project's endpoints timed on the preview's data (`checks.endpoints`: the median of 10
 * GETs) against main's, the clearly slower ones in red, and what each JSON answer lost (a field
 * gone, a type widened) under it. */
export function Endpoints({ items, branch }: { items: EndpointTime[]; branch: string }) {
  if (!items.length) return null;
  return (
    <div className="mt-1.5 text-[13px]" aria-label={`Its endpoints against ${branch}`}>
      <p className="text-muted">Its endpoints against {branch}</p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[12.5px] tabular-nums">
        {items.map((e) => (
          <li key={e.path} className={endpointSlower(e) ? "text-danger" : "text-fg"}>
            GET {e.path} {e.ms} ms{e.main_ms != null ? ` (${branch} ${e.main_ms} ms)` : ""}
            {e.status === 0 ? ", no answer" : e.status >= 400 ? `, ${e.status}` : ""}
            {!!e.shape_changes?.length && (
              <ul className="ml-3 text-danger" aria-label={`What its answer lost against ${branch}`}>
                {e.shape_changes.map((c) => (
                  <li key={c.path} className="break-words">
                    {c.path} {c.now == null ? "gone" : `${c.main} → ${c.now}`}
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

export function ApiBreaking({ items }: { items: string[] }) {
  if (!items.length) return null;
  return (
    <div className="mt-1.5 text-[13px]" aria-label="What it breaks in the operations it keeps">
      <p className="text-danger">It breaks callers of the operations it keeps:</p>
      <ul className="mt-0.5 space-y-0.5 font-mono text-[12.5px] text-fg [overflow-wrap:anywhere]">
        {items.map((b, i) => (
          <li key={i}>{b}</li>
        ))}
      </ul>
    </div>
  );
}

export function PhoneCode({ id, service }: { id: string; service: string }) {
  const [src, setSrc] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let url: string | null = null;
    let live = true;
    qrUrl(id, service).then(
      (u) => {
        url = u;
        if (live) setSrc(u);
        else URL.revokeObjectURL(u);
      },
      (e) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, service]);
  if (error) return <p className="mt-1 text-[12.5px] text-danger">{error}</p>;
  return (
    <div className="mt-1.5 flex items-center gap-2.5">
      {src ? <img src={src} alt={`A QR code that opens ${service} on a phone`} className="size-28 rounded-md bg-white p-1" /> : <div className="size-28 rounded-md bg-fg/[0.04]" />}
      <p className="text-[12.5px] text-subtle">Scan it with a phone's camera: it opens with the preview's access, so share it only with people who may see it.</p>
    </div>
  );
}
