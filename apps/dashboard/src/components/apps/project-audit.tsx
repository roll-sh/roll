import { History } from "lucide-react";
import { useEffect, useState } from "react";
import { appsApi, type AppEvent } from "@/lib/apps-api";
import { Connecting, Panel } from "../ui";
import { ChangeLines, describe } from "./activity";
import { clock } from "./shared";

/** A page of the project's audit log. */
const PAGE = 50;

/** A project's audit log (Vercel's, Render's team audit logs): who changed what in it, its own
 *  settings (drains, limits, notifications, signing) and every service's, newest first; a plain
 *  setting before → after, a variable or anything secret by name only. */
export function ProjectAuditPanel({ project }: { project: string }) {
  const [entries, setEntries] = useState<AppEvent[] | null>(null);
  const [more, setMore] = useState(false);
  const [loading, setLoading] = useState(false);
  const [names, setNames] = useState<Record<string, string>>({});
  useEffect(() => {
    appsApi.projectActivity(project, { limit: PAGE }).then(
      (e) => {
        setEntries(e);
        setMore(e.length >= PAGE);
      },
      () => setEntries([]),
    );
    appsApi.services(project).then(
      (list) => setNames(Object.fromEntries(list.map((s) => [s.id, s.name]))),
      () => setNames({}),
    );
  }, [project]);
  const older = () => {
    const last = entries?.[entries.length - 1];
    if (!last) return;
    setLoading(true);
    appsApi
      .projectActivity(project, { limit: PAGE, before: last.seq })
      .then((e) => {
        setEntries((o) => [...(o ?? []), ...e]);
        setMore(e.length >= PAGE);
      })
      .finally(() => setLoading(false));
  };
  return (
    <Panel title="Audit log" aside={<History className="size-3.5 text-subtle" strokeWidth={1.5} />}>
      {entries === null ? (
        <div className="px-5 py-4 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : entries.length === 0 ? (
        <p className="px-5 py-4 text-[13px] text-muted">Nothing changed yet. Who changes the project's drains, limits, notifications and signing, and every service's settings, variables and domains, shows here (90 days).</p>
      ) : (
        <ul className="divide-y divide-line">
          {entries.map((e) => {
            const who = typeof e.data?.actor === "string" ? (e.data.actor as string) : "the operator";
            const service = e.service ? (names[e.service] ?? e.service) : null;
            return (
              <li key={e.seq} className="flex gap-3 px-5 py-2 text-[12.5px]">
                <span className="w-[104px] shrink-0 font-mono text-[11.5px] text-subtle tabular-nums">{clock(e.at, true)}</span>
                <div className="min-w-0 flex-1">
                  <div className="break-words">
                    <span className="text-fg">{who}</span> <span className="text-muted">{describe(e)}</span>
                    {service && <span className="ml-1.5 rounded border border-line px-1.5 py-px font-mono text-[11px] text-muted">{service}{e.environment ? ` · ${e.environment}` : ""}</span>}
                  </div>
                  <ChangeLines event={e} />
                </div>
              </li>
            );
          })}
          {more && (
            <li className="px-5 py-2.5">
              <button type="button" className="text-[12px] text-muted hover:text-fg disabled:opacity-60" disabled={loading} onClick={older}>
                {loading ? <span className="shimmer">Loading…</span> : "Load more"}
              </button>
            </li>
          )}
        </ul>
      )}
    </Panel>
  );
}
