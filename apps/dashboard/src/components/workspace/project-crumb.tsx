import { Link } from "@/components/link";
import type { ResourceKind } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";

/** The project a resource sits in, if one does (the first that holds it). */
export function useHomeProject(kind: ResourceKind, ref: string | null | undefined) {
  const ws = useWorkspace();
  return ref ? ws.projects.find((p) => p.resources.some((r) => r.kind === kind && r.ref === ref)) : undefined;
}

/**
 * A resource's page leads with the project it sits in ("shop / Redis / cache"), linked back to its
 * canvas, as a service's page does: the project is the frame people work in. Nothing when no
 * project holds it.
 */
export function ProjectCrumb({ kind, refId }: { kind: ResourceKind; refId: string | null | undefined }) {
  const project = useHomeProject(kind, refId);
  if (!project) return null;
  return (
    <>
      <Link href={`/dashboard/projects/${encodeURIComponent(project.id)}`} className="text-muted hover:text-fg">
        {project.name}
      </Link>{" "}
      <span className="text-subtle">/</span>{" "}
    </>
  );
}
