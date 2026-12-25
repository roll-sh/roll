import { House, Plus } from "lucide-react";
import { ConnectAgent } from "./connect-agent";
import { openNewProject } from "./new-project-open";

/** Home's place in the top bar: the page's tile and name. What the workspace has to say is on the page. */
export function HomeCrumb() {
  return (
    <span className="flex shrink-0 items-center gap-2">
      <span aria-hidden className="grid size-6 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
        <House className="size-3.5" />
      </span>
      <span className="text-[13px] font-semibold tracking-[-0.015em]">Home</span>
    </span>
  );
}

/**
 * Home's buttons, at the bar's right: connect an agent (first, and the filled one, until something
 * is connected), then a new project. `connected`: an agent is, or there's something to do before that,
 * as with no project yet.
 */
export function HomeActions({ connected }: { connected: boolean }) {
  return (
    <>
      <ConnectAgent prominent={!connected} />
      <button
        onClick={openNewProject}
        aria-label="New project"
        className="flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-2.5 text-[12px] font-medium text-fg inset-shadow-highlight transition-colors duration-150 hover:border-line-3"
      >
        <Plus className="size-3.5" />
        <span className="max-sm:hidden">New project</span>
      </button>
    </>
  );
}
