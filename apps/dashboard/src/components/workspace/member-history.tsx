import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { MEMBER_EVENT_FAMILIES, workspaceApi, type Member, type WorkspaceEvent } from "@/lib/workspace-api";
import { before, eventLine, HISTORY_PAGE, namesOf } from "@/lib/workspace-history";
import { agoMs } from "@/lib/time";
import { LoadFailed } from "../loading";
import { btn, Connecting, panel } from "../ui";

/**
 * Who joined, left, and changed role on a project, newest first (GitHub's org audit log, Linear's
 * member activity): the project's events feed read backward a page at a time. `changed` reads it
 * again after the page changed a member.
 */
export function MemberHistory({ project, members, changed }: { project: string; members: Member[] | null; changed: number }) {
  // Newest first; null while the first page is on its way.
  const [events, setEvents] = useState<WorkspaceEvent[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  // The newest read wins: a fresh read supersedes one in flight (two quick changes, another
  // project), and Older waits for the read before it.
  const reads = useRef(0);

  const read = useCallback(
    async (from: number | null) => {
      const n = ++reads.current;
      setBusy(true);
      setError(null);
      try {
        // The first page ends at the head: `latest` answers its cursor and no events.
        const end = from ?? (await workspaceApi.events(project, { latest: true })).next + 1;
        const page = end > 1 ? (await workspaceApi.events(project, { after: before(end), limit: HISTORY_PAGE, kinds: MEMBER_EVENT_FAMILIES })).events.filter((e) => e.seq < end).reverse() : [];
        if (n !== reads.current) return;
        setEvents((had) => (from === null ? page : [...(had ?? []), ...page]));
        setMore((page.at(-1)?.seq ?? 1) > 1);
      } catch (e) {
        if (n === reads.current) setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (n === reads.current) setBusy(false);
      }
    },
    [project],
  );
  useEffect(() => {
    void read(null);
  }, [read, changed]);

  const names = useMemo(() => namesOf(members ?? [], events ?? []), [members, events]);
  const lines = (events ?? []).flatMap((e) => {
    const line = eventLine(e, names);
    return line ? [{ e, line }] : [];
  });

  return (
    <section className={`${panel} overflow-hidden`} aria-labelledby="member-history">
      <h2 id="member-history" className="border-b border-line px-4 py-2.5 text-[13px] font-medium">
        History
      </h2>
      {events === null && error ? (
        <LoadFailed what="Its history" error={error} onRetry={() => void read(null)} className="m-3" />
      ) : events === null ? (
        <div className="px-4 py-4">
          <Connecting shape="lines" rows={2} label="Loading history…" />
        </div>
      ) : lines.length === 0 ? (
        <p className="px-4 py-4 text-[13px] text-muted">Nothing has changed in who&apos;s here yet.</p>
      ) : (
        <ol className="divide-y divide-line">
          {lines.map(({ e, line }) => (
            <li key={e.seq} className="flex items-baseline gap-3 px-4 py-2 text-[13px]">
              <span className="min-w-0 flex-1">{line}</span>
              <time dateTime={new Date(e.at).toISOString()} title={new Date(e.at).toLocaleString()} className="shrink-0 font-mono text-[11.5px] text-subtle tabular-nums">
                {agoMs(e.at)}
              </time>
            </li>
          ))}
        </ol>
      )}
      {events !== null && (more || error) && (
        <div className="flex items-center gap-3 border-t border-line px-4 py-2.5 text-[12.5px]">
          {error && <span role="alert" className="text-danger">{error}</span>}
          <button type="button" className={btn} disabled={busy} onClick={() => void read(events.at(-1)?.seq ?? 1)}>
            {busy ? "Reading…" : error ? "Try again" : "Older"}
          </button>
        </div>
      )}
    </section>
  );
}
