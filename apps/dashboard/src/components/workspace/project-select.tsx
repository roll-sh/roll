import { useEffect, useState } from "react";
import { useWorkspace } from "@/lib/workspace-store";
import { input } from "../ui";

/**
 * The project a database made outside a canvas starts in: `current` when it's one of the person's
 * projects, else the only one they have, else none (they choose). A project member makes databases
 * only in a project (`X-Roll-Project`; docs/members.md), so the form asks rather than refusing.
 */
export function initialProject(projects: readonly { id: string }[], current?: string | null): string {
  if (current && projects.some((p) => p.id === current)) return current;
  return projects.length === 1 ? projects[0].id : "";
}

/** The chosen project for a create form: its default once the projects are in, then the person's pick. */
export function useProjectChoice(current?: string | null): [string, (id: string) => void] {
  const { projects, status } = useWorkspace();
  const [chosen, setChosen] = useState<string | null>(null);
  useEffect(() => {
    if (chosen === null && status === "ready") setChosen(initialProject(projects, current));
  }, [chosen, status, projects, current]);
  return [chosen ?? initialProject(projects, current), setChosen];
}

/** Which workspace project a new resource goes in ("No project": roll's admins only). */
export function ProjectSelect({ value, onChange }: { value: string; onChange: (id: string) => void }) {
  const { projects } = useWorkspace();
  if (projects.length === 0) return null;
  return (
    <select aria-label="Project" value={value} onChange={(e) => onChange(e.target.value)} className={input}>
      <option value="">No project</option>
      {projects.map((p) => (
        <option key={p.id} value={p.id}>
          {p.name}
        </option>
      ))}
    </select>
  );
}
