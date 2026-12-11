import { createFileRoute } from "@tanstack/react-router";
import { DeployRepo } from "@/components/apps/deploy-repo";
import { AppShell } from "@/components/app-shell";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/deploy")({
  head: () => pageHead({ title: "Deploy to roll" }),
  component: function DeployRoute() {
    const { repo, git, template, project } = Route.useSearch() as { repo?: string; git?: string; template?: string; project?: string };
    return (
      <AppShell crumb="Deploy">
        <DeployRepo repo={repo} git={git} template={template} project={project} />
      </AppShell>
    );
  },
});
