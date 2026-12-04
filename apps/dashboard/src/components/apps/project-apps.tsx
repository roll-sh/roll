import { Download } from "lucide-react";
import { useEffect, useState } from "react";
import { appsApi, isOperatorOnly } from "@/lib/apps-api";
import { useWorkspace } from "@/lib/workspace-store";
import { btn, Connecting, Panel } from "../ui";
import { DeletedPanel } from "./deleted";
import { PreviewDomainPanel } from "./preview-domain";
import { ProjectAuditPanel } from "./project-audit";
import { PromotePanel } from "./promote-project";
import { DrainsPanel } from "./drains";
import { NotificationsPanel } from "./notifications";
import { RunnerError, useRunner } from "./shared";
import { SigningPanel } from "./signing";
import { SpendPanel } from "./spend";
import { StatusPagePanel } from "./status-page";
import { TransfersPanel } from "./transfers";

/** A project's roll apps settings, which cover all of its services: promoting them together, where its notifications
 *  go, its log drains, its spending limits, its image signing rule, services offered to it by other owners, its recently deleted services, and its audit log. The same panels as a service's Settings → The
 *  project. */
export function ProjectApps({ project, projectName }: { project: string; projectName: string }) {
  const runner = useRunner(() => {});
  const ws = useWorkspace();
  // A signed-in person who isn't roll's admin is refused every panel here (403 operator_only) but
  // their own notifications: asked once, they get those and one quiet line instead of forms they
  // can't use. Any other answer shows the panels, and each says its own error as it does.
  const [admins, setAdmins] = useState<boolean | null>(null);
  useEffect(() => {
    let live = true;
    appsApi.services(project).then(
      () => live && setAdmins(false),
      (e: unknown) => live && setAdmins(isOperatorOnly(e)),
    );
    return () => {
      live = false;
    };
  }, [project]);
  // The project's services as a file to keep with the code (`roll up --all` makes what's missing).
  const download = () =>
    runner.run("export", async () => {
      const names: Record<string, string> = {};
      // What a file can declare goes by its name (the rest by its ref).
      for (const [key, v] of ws.inventory) if (["postgres", "redis", "bucket", "stream", "nosql", "search"].includes(v.kind)) names[key] = v.name;
      const { roll_toml } = await appsApi.exportProject(project, names);
      const a = document.createElement("a");
      a.href = URL.createObjectURL(new Blob([roll_toml], { type: "text/plain" }));
      a.download = "roll.toml";
      a.click();
      URL.revokeObjectURL(a.href);
    });
  if (admins === null) return <Connecting shape="list" label="Loading the project's settings…" />;
  if (admins)
    return (
      <div className="space-y-4">
        <p className="px-1 text-[13px] text-muted">Only roll's admins manage {projectName}'s services for now: promoting, log drains, spend limits, its status page and the rest.</p>
        <NotificationsPanel project={project} projectName={projectName} runner={runner} ownOnly />
        <RunnerError runner={runner} />
      </div>
    );
  return (
    <div className="space-y-4">
      <Panel
        title="As a file"
        aside={
          <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void download()}>
            <Download className="size-3.5" /> {runner.busy === "export" ? <span className="shimmer">Writing…</span> : "Download roll.toml"}
          </button>
        }
      >
        <p className="px-5 py-4 text-[13px] text-muted">
          {projectName}'s services, their settings and the databases they link, as the roll.toml <code className="font-mono text-fg">roll up --all</code> reads: keep it with the code. Variables go by name only, never a value.
        </p>
      </Panel>
      <PromotePanel project={project} projectName={projectName} runner={runner} />
      <NotificationsPanel project={project} projectName={projectName} runner={runner} />
      <DrainsPanel project={project} projectName={projectName} runner={runner} />
      <StatusPagePanel project={project} projectName={projectName} runner={runner} />
      <SpendPanel project={project} projectName={projectName} runner={runner} />
      <SigningPanel project={project} projectName={projectName} runner={runner} />
      <PreviewDomainPanel project={project} projectName={projectName} runner={runner} />
      <TransfersPanel project={project} projectName={projectName} runner={runner} />
      <DeletedPanel project={project} projectName={projectName} runner={runner} />
      <ProjectAuditPanel project={project} />
      <RunnerError runner={runner} />
    </div>
  );
}
