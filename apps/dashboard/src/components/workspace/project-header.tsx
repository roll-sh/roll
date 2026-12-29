import { useNavigate } from "@tanstack/react-router";
import { ChevronLeft, ChevronRight, CircleAlert, Ellipsis, Plus } from "lucide-react";
import { Suspense, useRef, useState, type CSSProperties, type ReactNode, type Ref } from "react";
import { Link } from "@/components/link";
import { useShutBy } from "@/lib/shut-by";
import type { Whose } from "@/lib/org-scope";
import { useProjectList } from "@/lib/project-list";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { onDemand } from "../on-demand";
import { few } from "./settings/words";
import { ProjectIcon } from "./project-icon";
import type { ProjectTab } from "./project-page";
import { OwnerMark } from "./owner-mark";
import type { Drift } from "../apps/project-drift";
import { useNews } from "./team/news";
import { openTeam } from "./team/open";
import { useAsksForMe } from "./team/role";
import type { Fix } from "./to-fix";
import "./project-header.css";

/** Not in the page's first load. */
export const ProjectMenu = onDemand(() => import("./project-menu").then((m) => m.ProjectMenu));

const flat = "flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12.5px] font-medium transition-[color,background-color,scale] duration-150 hover:bg-fg/[0.06] active:scale-[0.97]";
const quiet = flat + " text-muted hover:text-fg";

/** What the project is called, and whose it is where the space before it doesn't say that. The name opens its settings. */
export function ProjectCrumb({ project, org, settings }: { project: WorkspaceProject; org?: { name: string; display_name?: string } | null; settings: () => void }) {
  const listed = useProjectList().projects.find((p) => p.project.id === project.id);
  const whose: Whose | null = listed ? listed.whose : org ? { kind: "org", name: org.name, label: org.display_name || org.name } : null;
  return (
    <button type="button" onClick={settings} className="flex min-h-7 min-w-0 items-center gap-2 rounded-md py-0.5 pr-1.5 pl-0.5 transition-colors hover:bg-fg/[0.05]" title={project.description || "Project settings"}>
      {whose && (
        <span className="flex min-w-0 items-center gap-1.5 text-muted max-md:hidden">
          <OwnerMark whose={whose} size={14} />
          <span className="truncate">{whose.label}</span>
          <span aria-hidden className="text-line-3">/</span>
        </span>
      )}
      <ProjectIcon project={project} className="size-5 shrink-0" />
      {/* One line that may break anywhere: cut off it needs no more than its first letters, so it gives way before a button does. */}
      <span data-name="" className="line-clamp-1 text-left break-all md:min-w-[min(var(--letters),var(--least,11ch))]" style={{ "--letters": `${project.name.length * 0.75}ch` } as CSSProperties}>
        {project.name}
      </span>
    </button>
  );
}

/** What others did here and ask for that this person hasn't seen or answered. */
export function useNew(project: WorkspaceProject) {
  const { since, unseen } = useNews(project);
  return { changed: since ? unseen : 0, asks: useAsksForMe(project.id).length };
}

/** A phone's header has no room for what others changed: behind "…", with a dot on it. Who asks for a role is in the top bar's "to approve". */
function NewHere({ project }: { project: WorkspaceProject }) {
  if (!useNew(project).changed) return null;
  return (
    <span className="absolute top-0.5 right-0.5 md:hidden">
      <i className="block size-1.5 rounded-full bg-subtle" />
      <span className="sr-only">, something changed</span>
    </span>
  );
}

/** On a phone, a line of its own under the header. */
export function ChangesLine({ count, deploy }: { count: number; deploy: () => void }) {
  return (
    <button type="button" onClick={deploy} className="flex min-h-10 w-full items-center justify-between border-b border-line px-4 text-[13px] font-medium text-fg md:hidden">
      {howMany(count)} to deploy <ChevronRight className="size-4 text-muted" strokeWidth={1.5} />
    </button>
  );
}
const howMany = (n: number) => (n === 1 ? "1 change" : `${n} changes`);

/** What wants somebody's eye, beside the name. Nothing does: it takes no room. */
export function ProjectNews({ needs, counted, see, children }: {
  /** The cards somebody should see to, worst first. */
  needs: readonly Fix[];
  /** Every card was asked: until then there may be more, so it's only the sign. */
  counted: boolean;
  /** Goes to the next of them. */
  see: () => void;
  /** What the team and the project's files have to say. On a phone it's behind "…". */
  children?: ReactNode;
}) {
  const names = few(needs.map((n) => n.name));
  return (
    <>
      {needs.length > 0 && (
        <button type="button" onClick={see} className={flat + " text-danger"} title={needs.length === 1 ? `Something's wrong with ${names}. This goes there.` : `Something's wrong with ${names}. This goes from one to the next.`}>
          <CircleAlert className="size-3.5" strokeWidth={1.75} />
          {counted ? (
            <>
              <span data-said="" className="max-w-72 truncate max-md:hidden">{needs.length === 1 ? `${needs[0].name}: ${needs[0].says}` : `${needs.length} to fix`}</span>
              <span className="md:hidden">
                {needs.length}
                <span className="sr-only"> to fix</span>
              </span>
            </>
          ) : (
            <span className="sr-only">Something needs fixing</span>
          )}
        </button>
      )}
      <span className="contents max-md:hidden">{children}</span>
    </>
  );
}

/** Beside who's here: somebody else. On a phone that's in People, behind "…". */
export function InviteButton() {
  return (
    <button type="button" className="group -ml-1.5 grid size-7 shrink-0 place-items-center rounded-md" title="Invite somebody" aria-label="Invite somebody" aria-haspopup="dialog" onClick={(e) => openTeam({ what: "people", invite: "" }, e.currentTarget)}>
      <span className="grid size-[22px] place-items-center rounded-full border border-dashed border-line-3 text-muted transition-colors duration-150 group-hover:border-muted group-hover:text-fg">
        <Plus className="size-3.5" strokeWidth={1.5} />
      </span>
    </button>
  );
}

/** Everything about the whole project, the same on its canvas and on its other pages. */
export function ProjectActions({
  project,
  tab,
  people,
  overlay,
  changes,
  drift,
  viewer,
  settings,
  previews,
  runs,
  environment,
  add,
  addButton,
}: {
  project: WorkspaceProject;
  tab: ProjectTab;
  /** Who's here. */
  people?: ReactNode;
  /** Each preview's branches, drawn over the cards they came from. */
  overlay: { on: boolean; toggle: () => void };
  changes?: { count: number; deploy: () => void };
  drift: readonly Drift[];
  /** What they're here, when they may only look. */
  viewer?: string;
  /** Opens them, at a section. */
  settings: (section?: string) => void;
  /** This rolld makes previews. */
  previews: boolean;
  /** An app runs here: there are logs and metrics. */
  runs: boolean;
  /** Makes a new environment, for whoever may. */
  environment?: () => void;
  add?: () => void;
  addButton: Ref<HTMLButtonElement>;
}) {
  const navigate = useNavigate();
  const base = `/dashboard/projects/${encodeURIComponent(project.id)}`;
  const canvas = tab === "canvas";
  const [more, setMore] = useState<Element>();
  const shut = useShutBy();
  // Kept from its first opening on, so it closes as it opened.
  const asked = useRef(false);
  if (more) asked.current = true;
  return (
    <>
      {!canvas && (
        <Link href={base} className={quiet}>
          <ChevronLeft className="size-3.5" strokeWidth={1.5} /> Canvas
        </Link>
      )}
      <span data-roomy="" className="contents max-md:hidden">{people}</span>
      {previews && (
        <Link href={base + "/previews"} data-roomy="" aria-current={tab === "previews" ? "page" : undefined} className={`${quiet} max-md:hidden ${tab === "previews" ? "bg-fg/[0.06] text-fg" : ""}`} title="A copy of this project for each pull request">
          Previews
        </Link>
      )}
      <button
        type="button"
        data-more=""
        className={`${quiet} relative w-7 justify-center px-0 ${more ? "bg-fg/[0.06] text-fg" : ""}`}
        aria-haspopup="menu"
        aria-expanded={!!more}
        onPointerEnter={ProjectMenu.warm}
        onClick={(e) => setMore(more || shut.by(e.currentTarget) ? undefined : e.currentTarget)}
      >
        <Ellipsis className="size-4 shrink-0" />
        <span className="sr-only">More for this project</span>
        <NewHere project={project} />
      </button>
      {(more || asked.current) && (
        <Suspense fallback={null}>
          <ProjectMenu project={project} drift={drift} viewer={viewer} at={more} close={(by) => (shut.closed(by, more), setMore(undefined))} canvas={tab === "canvas"} go={(to) => void navigate({ href: base + to })} overlay={overlay} settings={settings} previews={previews} runs={runs} environment={environment} />
        </Suspense>
      )}
      {viewer && (
        <button type="button" onClick={(e) => openTeam({ what: "role" }, e.currentTarget)} className={`${quiet} max-md:hidden`} aria-haspopup="dialog" title={`You're a ${viewer} here. Ask for more.`}>
          View only
        </button>
      )}
      {changes && (
        <button type="button" data-changes="" onClick={changes.deploy} title="What's changed here and doesn't run yet. This shows it, then deploys it." className="flex h-7 shrink-0 items-center rounded-md border border-line-2 px-2.5 text-[12.5px] font-medium transition-[background-color,scale] duration-150 hover:bg-fg/[0.06] active:scale-[0.97] max-md:hidden">
          <span>
            {howMany(changes.count)}
            <span data-rest=""> to deploy</span>
          </span>
        </button>
      )}
      {canvas && add && (
        <button ref={addButton} type="button" onClick={add} className="flex h-7 shrink-0 items-center gap-1 rounded-md bg-fg pr-2.5 pl-2 max-md:w-8 max-md:justify-center max-md:px-0 text-[12.5px] font-medium text-bg transition-[opacity,scale] duration-150 hover:opacity-90 active:scale-[0.97]">
          <Plus className="size-4" /> <span className="max-md:sr-only">Add</span>
          <kbd className="ml-0.5 grid h-4 min-w-4 place-items-center rounded bg-bg/10 font-sans text-[11px] max-md:hidden">A</kbd>
        </button>
      )}
    </>
  );
}
