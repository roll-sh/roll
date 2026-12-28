/**
 * The space's places (docs/code/agents-design.md, "The space's places"): each page is the canvas with only
 * what it's about. What a page leaves on it (`usePlace`), where a card is found (`placeOf`), the page
 * one up (`up`), and the bar's words and controls for it (`PlaceBar`).
 */
import { ChevronLeft, CircleStop, MoreHorizontal, Play, SquareTerminal } from "lucide-react";
import { useMemo, useState, type ReactNode } from "react";
import { machineState, type Machine, type Project } from "@/lib/agents-api";
import type { AgentsClient } from "@/lib/agents-client";
import type { AgentsData } from "@/lib/agents-store";
import { setAgentsView, type SpacePage } from "@/lib/agents-surface";
import type { Pin } from "@/lib/agents-views";
import { MachineIcon, ProjectIcon } from "./identity";
import { machinePower, useMachineActions } from "./machine-actions";
import { Menu } from "./menu";
import { useProjectActions } from "./project-actions";
import { IconButton } from "./session";
import { atWork, MachineState } from "./space-lists";
import { showInboxToast } from "./threads-sidebar";
import { useAgents } from "./use-agents";
import type { CanvasPlace } from "./views";

const WORDS = { canvas: "Everything", needs: "Needs you", running: "Running", machines: "Machines" } as const;

/** What a page is called: its own words, or its machine's or project's name. */
export function pageTitle(page: SpacePage, data: Pick<AgentsData, "machines" | "projects">): string {
  if (page.kind === "project") return data.projects.get(page.project)?.value.name ?? "Project";
  if (page.kind === "machines" && page.machine) return data.machines.get(page.machine)?.value.name ?? "Machine";
  return WORDS[page.kind];
}

/** The page Escape goes to, and the bar's way back. */
export const up = (page: SpacePage): SpacePage => (page.kind === "machines" && page.machine ? { kind: "machines" } : { kind: "canvas" });

/** Where a card is: a machine's own page, a project's, or for a terminal the one it's on. The page showing stays when it has it. */
export function placeOf(data: AgentsData, at: SpacePage, key: string): SpacePage {
  const id = key.slice(2);
  const terminal = key.startsWith("x:") ? data.terminals.get(id) : undefined;
  const project = key.startsWith("p:") ? id : (terminal?.value.project ?? (terminal?.value.thread && data.threads.get(terminal.value.thread)?.value.project));
  const machine = key.startsWith("m:") ? id : (terminal ?? data.projects.get(id))?.machine;
  if (at.kind === "machines" && at.machine && at.machine === machine) return at;
  // A terminal opened a moment ago isn't here yet: it's where it was opened.
  if (key.startsWith("x:") && !terminal) return at;
  if (project) return { kind: "project", project };
  return machine ? { kind: "machines", machine } : { kind: "machines" };
}

/** What the page leaves on the canvas; none for everything. */
export function usePlace(client: AgentsClient, page: SpacePage, data: Pick<AgentsData, "machines" | "projects">): CanvasPlace | undefined {
  const machine = page.kind === "machines" ? page.machine : undefined;
  const project = page.kind === "project" ? page.project : undefined;
  const name = pageTitle(page, data);
  return useMemo(() => {
    const record = (p: Pin) => (p.kind === "terminal" ? client.data.terminals : client.data.threads).get(p.id);
    const leave = () => setAgentsView({ kind: "canvas" });
    if (project) return { key: `p:${project}`, name, only: { projects: [project] }, display: { group: "machine" }, has: (p) => record(p)?.value.project === project, leave };
    if (machine) return { key: `m:${machine}`, name, only: { machines: [machine] }, display: { group: "machine" }, has: (p) => record(p)?.machine === machine, leave };
    switch (page.kind) {
      case "needs":
      case "running":
        return { key: page.kind, name, only: { status: [page.kind === "needs" ? "waiting" : "running"] }, has: () => false, leave };
      case "machines":
        return { key: page.kind, name, only: {}, display: { group: "machine", layout: undefined }, has: () => false, leave };
    }
  }, [client, page.kind, machine, project, name]);
}

/** Where the canvas is, in the bar: the way back, its name, how it's doing, and its controls. A phone's header has the name. */
export function PlaceBar({ page, data, phone }: { page: SpacePage; data: AgentsData; phone: boolean }) {
  const machine = page.kind === "machines" && page.machine ? data.machines.get(page.machine)?.value : undefined;
  const project = page.kind === "project" ? data.projects.get(page.project) : undefined;
  const back = up(page);
  const one = page.kind === "project" || (page.kind === "machines" && !!page.machine);
  return (
    <div className="flex min-w-36 flex-[1_1_auto] items-center gap-1 px-1 text-[12.5px] sm:mr-1 sm:@max-[660px]/views:min-w-0">
      {!phone && one && (
        <>
          <button type="button" onClick={() => setAgentsView(back)} title={`Back to ${pageTitle(back, data)} (Esc)`} className="-ml-1 flex h-7 shrink-0 items-center gap-0.5 rounded-md pr-1.5 pl-1 text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg">
            <ChevronLeft className="size-3.5" />
            <span className="@max-[760px]/views:sr-only">{pageTitle(back, data)}</span>
          </button>
          <span aria-hidden className="mr-1 text-line-3 @max-[760px]/views:hidden">/</span>
        </>
      )}
      {!phone && (
        <h2 className="flex min-w-0 items-center gap-1.5 px-1 font-[510] tracking-[-0.01em]">
          {machine && <MachineIcon machine={machine} tile className="size-5" />}
          {project && <ProjectIcon project={project.value} className="size-[18px]" />}
          <span className="truncate">{pageTitle(page, data)}</span>
        </h2>
      )}
      {machine && <MachineControls machine={machine} data={data} />}
      {project && <ProjectControls project={project.value} machine={data.machines.get(project.machine)?.value} />}
    </div>
  );
}

const Controls = ({ says, children }: { says?: ReactNode; children: ReactNode }) => (
  <>
    {says && <span className="ml-1.5 min-w-0 shrink-[2] truncate text-[12px] @max-[560px]/views:hidden">{says}</span>}
    <span className="ml-1 flex shrink-0 items-center text-subtle [&_svg]:size-3.5">{children}</span>
  </>
);

/** A terminal there, said if it can't be. */
function useTerminal(machine: string | undefined, project?: string): [opening: boolean, open: () => void] {
  const { client, focus } = useAgents();
  const [opening, setOpening] = useState(false);
  const open = async () => {
    setOpening(true);
    try {
      focus(`x:${(await client.run<{ type: "created"; id: string }>(machine!, { type: "terminal.open", ...(project ? { project } : {}), cols: 100, rows: 26 }, "created")).id}`);
    } catch (e) {
      showInboxToast({ text: `Couldn't open a terminal: ${e instanceof Error ? e.message : String(e)}`, error: true });
    }
    setOpening(false);
  };
  return [opening, () => void open()];
}

function MachineControls({ machine, data }: { machine: Machine; data: AgentsData }) {
  const env = useAgents();
  const items = useMachineActions(machine);
  const power = machinePower(env, machine);
  const [opening, terminal] = useTerminal(machine.id);
  return (
    <Controls says={<MachineState machine={machine} work={atWork(data)(machine.id)} />}>
      {power && (
        <IconButton label={`${power.label}: ${machine.name}`} title={power.label} onClick={power.onSelect}>
          {machineState(machine) === "online" ? <CircleStop /> : <Play />}
        </IconButton>
      )}
      {!env.readOnly && machine.online && (
        <IconButton label={`Open a terminal on ${machine.name}`} title="Open a terminal" disabled={opening} onClick={terminal}>
          <SquareTerminal />
        </IconButton>
      )}
      <Menu label={`${machine.name} actions`} align="start" trigger={<MoreHorizontal />} items={items} />
    </Controls>
  );
}

function ProjectControls({ project, machine }: { project: Project; machine: Machine | undefined }) {
  const { client, readOnly } = useAgents();
  const items = useProjectActions(project, { remove: () => void client.run(machine!.id, { type: "project.remove", project: project.id }).catch((e: Error) => showInboxToast({ text: `Couldn't remove ${project.name}: ${e.message}`, error: true })) });
  const [opening, terminal] = useTerminal(machine?.id, project.id);
  return (
    <Controls
      says={
        machine && (
          <button type="button" onClick={() => setAgentsView({ kind: "machines", machine: machine.id })} className="text-muted transition-colors hover:text-fg">
            on {machine.name}
          </button>
        )
      }
    >
      {!readOnly && machine?.online && !project.clone_status && (
        <IconButton label={`Open a terminal in ${project.name}`} title="Open a terminal" disabled={opening} onClick={terminal}>
          <SquareTerminal />
        </IconButton>
      )}
      <Menu label={`${project.name} actions`} align="start" trigger={<MoreHorizontal />} items={items} />
    </Controls>
  );
}
