import type { IdentityColor } from "@/lib/agents-api";
import { monogram, seedColor } from "@/lib/agents-identity";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { Monogram, tint } from "../agents/identity";

/** The colour a project shows in: its icon's, else one made from its id (stable across renames). */
export const iconColor = (p: Pick<WorkspaceProject, "id" | "icon">): IdentityColor => p.icon?.color ?? seedColor(p.id);

/**
 * A project's icon, as the sidebar, Home, the top bar and the settings show it: its picture, its
 * emoji or its letters on its colour. Sized by `className`.
 */
export function ProjectIcon({ project, className = "size-6" }: { project: Pick<WorkspaceProject, "id" | "name" | "icon">; className?: string }) {
  const icon = project.icon;
  const color = iconColor(project);
  if (icon?.kind === "image")
    return (
      <span aria-hidden className={`inline-flex shrink-0 overflow-hidden rounded-[25%] shadow-[0_0_0_1px_var(--line-2)] ${className}`}>
        {/* A data: URL the API checked is PNG, JPEG or WebP; an <img> never runs script anyway. */}
        <img src={icon.url} alt="" draggable={false} className="size-full object-cover" />
      </span>
    );
  if (icon?.kind === "emoji")
    return (
      <span aria-hidden className={`inline-flex shrink-0 items-center justify-center rounded-[25%] bg-(--tint)/18 leading-none [container-type:size] ${className}`} style={tint(color)}>
        <span className="text-[length:64cqh] leading-none">{icon.emoji}</span>
      </span>
    );
  return <Monogram text={(icon?.kind === "monogram" && icon.text) || monogram(project.name)} color={color} className={className} />;
}
