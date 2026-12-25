import { tally, viewsOf } from "@/lib/home-overview";
import type { Waiting } from "@/lib/home-waiting";
import type { Whose } from "@/lib/org-scope";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { usd } from "@/lib/workspace-resources";
import { spendOf, useWorkspace } from "@/lib/workspace-store";
import { MiniMap, TallyWords } from "./home-panels";
import { OwnerMark } from "./owner-mark";
import { ProjectIcon } from "./project-icon";

/** What a project's hover card says: whose it is, its canvas small, what runs, and what's wrong. */
export function ProjectHover({ project: p, whose, waits }: { project: WorkspaceProject; whose: Whose | null; waits: Waiting }) {
  const ws = useWorkspace();
  const t = tally(viewsOf(p, ws.inventory));
  const s = spendOf(ws, p.resources);
  const heard = !p.resources.some((r) => ws.coming?.has(r.kind));
  return (
    <>
      <div className="flex items-center gap-2.5">
        <ProjectIcon project={p} className="size-8" />
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium">{p.name}</p>
          <p className="flex min-w-0 items-center gap-1.5 text-[12px] text-muted">
            {whose && <OwnerMark whose={whose} size={14} />}
            <span className="truncate">{whose ? whose.label : p.description || `${p.resources.length} ${p.resources.length === 1 ? "resource" : "resources"}`}</span>
          </p>
        </div>
      </div>
      {p.resources.length > 0 && (
        <div className="mt-2.5">
          <MiniMap project={p} ws={ws} />
        </div>
      )}
      {waits.alerts.slice(0, 2).map((a) => (
        <p key={a.id} className="mt-2 flex items-center gap-1.5 text-[12px] text-danger">
          <i aria-hidden className="size-1.5 shrink-0 rounded-full bg-danger" />
          <span className="truncate">{a.about}</span>
        </p>
      ))}
      <div className="mt-2.5 flex items-center gap-3 text-[11.5px] text-muted">
        {heard && (t.total ? <TallyWords t={t} /> : <span className="text-subtle">Nothing running</span>)}
        {p.resources.length > 0 && (s.usd > 0 || !(s.pending || s.unread)) && (
          <span className="ml-auto shrink-0 font-mono text-[11px] text-subtle" title="This month so far">
            {s.unread ? "≥ " : ""}
            {usd(s.usd)}
          </span>
        )}
      </div>
    </>
  );
}
