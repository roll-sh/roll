import { ChevronRight, Plus } from "lucide-react";
import { Link } from "@/components/link";
import { KIND_LABEL, resourceKey, usd, type ResourceState, type ResourceView } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { AppShell } from "../app-shell";
import { Connecting, EmptyPanel, ErrorNote, primary } from "../ui";
import { openNewProject } from "../workspace/new-project-open";

const DOT: Record<ResourceState, string> = {
  online: "bg-ok",
  idle: "bg-subtle",
  starting: "bg-accent animate-pulse motion-reduce:animate-none",
  missing: "bg-danger",
  failed: "bg-danger",
  off: "bg-subtle",
  closed: "bg-subtle",
};

interface Row {
  view: ResourceView;
  project: { id: string; name: string };
  spend: number | null | undefined;
}

/**
 * Every service, across the projects: what Home's Resources row opens, as every other kind's row
 * opens its product's page. Services live on their projects' canvases, so this reads only what the
 * workspace store already holds and asks rolld for nothing.
 */
export function Services() {
  const ws = useWorkspace();
  const rows: Row[] = ws.projects.flatMap((p) =>
    p.resources
      .filter((r) => r.kind === "service")
      .flatMap((r) => {
        const view = ws.inventory.get(resourceKey(r));
        return view ? [{ view, project: { id: p.id, name: p.name }, spend: ws.spend.get(resourceKey(r)) }] : [];
      }),
  );
  const firstProject = ws.projects[0];
  return (
    <AppShell crumb="Services">
      <div>
        <h1 className="text-2xl font-semibold tracking-[-0.04em]">Services</h1>
        <p className="mt-1 text-[13px] text-muted">Your own code, built and run by roll: each sleeps when nothing uses it and wakes on the next request.</p>
      </div>
      <ErrorNote error={ws.status === "error" ? (ws.error ?? "Couldn't load the projects") : null} />
      {ws.status === "loading" ? (
        <div className="mt-6">
          <Connecting shape="list" />
        </div>
      ) : rows.length === 0 && !ws.kinds.has("service") ? (
        <EmptyPanel>
          <h2 className="text-[15px] font-medium">roll apps isn&apos;t running here</h2>
          <p className="max-w-md text-[13px] text-muted">This roll doesn&apos;t run services, so a project&apos;s canvas offers none to add.</p>
        </EmptyPanel>
      ) : rows.length === 0 ? (
        <EmptyPanel>
          <h2 className="text-[15px] font-medium">No services yet</h2>
          <p className="max-w-md text-[13px] text-muted">
            A service is added on a project&apos;s canvas, from a repository or an image, beside the databases it uses.
          </p>
          {firstProject ? (
            <Link href={`/dashboard/projects/${encodeURIComponent(firstProject.id)}?add=service`} className={primary}>
              <Plus className="size-3.5" /> Add a service to {firstProject.name}
            </Link>
          ) : (
            <button type="button" onClick={openNewProject} className={primary}>
              <Plus className="size-3.5" /> New project
            </button>
          )}
        </EmptyPanel>
      ) : (
        <section className="mt-6 overflow-hidden rounded-xl border border-line bg-panel">
          <div className="flex items-center justify-between border-b border-line px-5 py-3">
            <h2 className="text-[13px] font-medium">{KIND_LABEL.service}s</h2>
            <span className="font-mono text-[12px] text-subtle">{rows.length}</span>
          </div>
          <ul>
            {rows.map(({ view, project, spend }) => (
              <li key={view.ref} className="border-b border-line last:border-0">
                <Link
                  href={view.href ?? `/dashboard/projects/${encodeURIComponent(project.id)}`}
                  className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-4 px-5 py-3.5 transition hover:bg-panel-2/60 md:grid-cols-[auto_minmax(0,1.4fr)_minmax(0,0.8fr)_minmax(0,0.6fr)_auto]"
                >
                  <i aria-hidden className={`size-2 rounded-full ${DOT[view.state]}`} />
                  <div className="min-w-0">
                    <p className="truncate text-[13px]">{view.name}</p>
                    <p title={view.sub} className="truncate font-mono text-[11px] text-subtle">
                      {view.sub}
                    </p>
                  </div>
                  <p className="hidden truncate text-[12px] text-muted md:block">{project.name}</p>
                  <p className="hidden truncate font-mono text-[11px] text-subtle md:block">{spend == null ? "—" : `${usd(spend)} this month`}</p>
                  <span className="flex items-center gap-2 text-[12px] text-subtle">
                    <span className="max-sm:sr-only">{view.stateLabel}</span>
                    <ChevronRight className="size-3.5" />
                  </span>
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}
    </AppShell>
  );
}
