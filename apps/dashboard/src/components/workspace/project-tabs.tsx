import { ChevronDown } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { Link } from "@/components/link";

export type ProjectView = "canvas" | "secrets" | "previews" | "logs" | "metrics" | "members";

const VIEWS: { view: ProjectView; label: string }[] = [
  { view: "canvas", label: "Canvas" },
  { view: "previews", label: "Previews" },
  { view: "logs", label: "Logs" },
  { view: "metrics", label: "Metrics" },
  { view: "members", label: "Members" },
];

/**
 * A project's views, the same in every one of them (the canvas's header and the secrets page's).
 * Secrets aren't one: they're a card on the canvas, edited there (the page is behind its
 * "Everything"). Below `xl` the views are one select showing the current one (the device's own
 * picker): the tabs and the header's buttons only fit side by side from 1280 px.
 */
export function ProjectTabs({ project, current }: { project: string; current: ProjectView }) {
  const navigate = useNavigate();
  const base = `/dashboard/projects/${encodeURIComponent(project)}`;
  const href = (view: ProjectView) => (view === "canvas" ? base : `${base}/${view}`);
  return (
    <>
      <nav aria-label="Project views" className="flex h-7 shrink-0 items-center rounded-md border border-line-2 bg-canvas p-0.5 max-xl:hidden">
        {VIEWS.map(({ view, label }) => (
          <Link
            key={view}
            href={href(view)}
            aria-current={current === view ? "page" : undefined}
            className={`flex h-full items-center rounded-[5px] px-2 text-[12px] font-medium transition-colors ${current === view ? "bg-panel-3 text-fg" : "text-muted hover:text-fg"}`}
          >
            {label}
          </Link>
        ))}
      </nav>
      <label className="relative flex h-7 shrink-0 items-center xl:hidden">
        <span className="sr-only">Project view</span>
        <select
          value={current === "secrets" ? "" : current}
          onChange={(e) => void navigate({ href: href(e.target.value as ProjectView) })}
          className="h-full appearance-none rounded-md border border-line-2 bg-canvas pr-6 pl-2 text-[12px] font-medium text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
        >
          {current === "secrets" && <option value="" disabled>Secrets</option>}
          {VIEWS.map(({ view, label }) => (
            <option key={view} value={view}>
              {label}
            </option>
          ))}
        </select>
        <ChevronDown aria-hidden className="pointer-events-none absolute right-1.5 size-3.5 text-muted" />
      </label>
    </>
  );
}
