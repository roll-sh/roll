import { Link } from "@/components/link";

export type ProjectView = "canvas" | "secrets" | "previews" | "logs" | "metrics" | "members";

const VIEWS: { view: ProjectView; label: string }[] = [
  { view: "canvas", label: "Canvas" },
  { view: "secrets", label: "Secrets" },
  { view: "previews", label: "Previews" },
  { view: "logs", label: "Logs" },
  { view: "metrics", label: "Metrics" },
  { view: "members", label: "Members" },
];

/** A project's views, the same in every one of them (the canvas's header and the secrets page's). */
export function ProjectTabs({ project, current }: { project: string; current: ProjectView }) {
  const base = `/dashboard/projects/${encodeURIComponent(project)}`;
  return (
    <nav aria-label="Project views" className="flex h-7 shrink-0 items-center rounded-md border border-line-2 bg-canvas p-0.5">
      {VIEWS.map(({ view, label }) => (
        <Link
          key={view}
          href={view === "canvas" ? base : `${base}/${view}`}
          aria-current={current === view ? "page" : undefined}
          className={`flex h-full items-center rounded-[5px] px-2 text-[12px] font-medium transition-colors ${current === view ? "bg-panel-3 text-fg" : "text-muted hover:text-fg"}`}
        >
          {label}
        </Link>
      ))}
    </nav>
  );
}
