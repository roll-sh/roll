import { FolderPlus, X } from "lucide-react";
import { useMemo, useState } from "react";
import { coming, machineState, type Machine, type Project } from "@/lib/agents-api";
import { useKeyboard } from "@/lib/keyboard-inset";
import { AddMachinePaths } from "./add-machine";
import { Composer } from "./composer";
import { openProjectDialog } from "@/lib/agents-project-dialogs";
import { readiness } from "@/lib/agents-setup";
import { ProviderSetup } from "./provider-setup";
import { MachineIcon, ProjectIcon } from "./identity";
import { Select } from "./ui";
import { DialogSheet, DialogTitle } from "./ui/dialog";
import { defaultProject, lastProject, rememberProject, usableIn, useStartThread } from "./new-thread";
import { roleMachine } from "@/lib/machine-roles";
import { machineOptions } from "./machine-options";
import { useAgents } from "./use-agents";

const ADD = "+";

/**
 * The launcher: a composer over the canvas (T3's new thread, as a popup). Pick the machine
 * and the project (the asked-for one, else the last used), say what to do with the model,
 * permissions and plan mode the project's defaults give, and Enter starts it: the popup closes and
 * the new thread opens beside the canvas. Opened from "New agent", ⌘N / ⌘⇧O, the + on a machine or
 * project card, or a card's handle dropped on the canvas (then it opens where it was dropped).
 * With no machine yet, the ways to connect one.
 */
export function Launcher({
  project: wanted,
  machine: wantedMachine,
  at,
  onClose,
  open = true,
  onExited,
  container,
}: {
  project?: string;
  machine?: string;
  at?: { x: number; y: number };
  onClose: () => void;
  /** False while it plays its way out (kept mounted by `useKept`). */
  open?: boolean;
  onExited?: () => void;
  /** The agents surface: a drop point is in its coordinates. */
  container?: HTMLElement | null;
}) {
  const keyboard = useKeyboard();
  // A click or shortcut centres the sheet in the window, above the keyboard. Only an explicit
  // drop uses canvas coordinates. Clamp against the live dimensions of both the surface (cq)
  // and the popup (%), including when attachments, long drafts or a resize change its size.
  const drop = keyboard.inset ? undefined : at;
  return (
    <DialogSheet
      open={open}
      onClose={onClose}
      onExited={onExited}
      label="New agent"
      // Centred, it's the window's (above the teammate panel); the agents surface is a layer of
      // its own (`isolate`), so a sheet in it stays under the panel whatever its z-index.
      container={drop ? container : undefined}
      backdropClassName={`${drop ? "absolute z-40" : "fixed z-[125]"} inset-0 bg-(--scrim)/75 backdrop-blur-[2px]`}
      viewportClassName={drop ? "absolute inset-0 z-50 [container-type:size]" : "fixed inset-0 z-[125] grid grid-cols-1 place-items-center overflow-y-auto overscroll-contain p-3"}
      className={`agent-launch-sheet w-fit min-w-0 text-fg ${drop ? "absolute top-0 left-0 max-h-[calc(100%-24px)] max-w-[calc(100%-24px)] overflow-y-auto overscroll-contain" : "max-w-full"}`}
      style={
        drop
          ? {
              translate: `clamp(12px, ${drop.x - 24}px, 100cqw - 100% - 12px) clamp(12px, ${Math.max(56, drop.y - 20)}px, 100cqh - 100% - var(--picker-room, 12px))`,
              transformOrigin: "24px 20px",
              transitionProperty: "scale, opacity, translate",
            }
          : keyboard.inset
            ? { marginBottom: keyboard.inset, maxHeight: keyboard.visible - 24, overflowY: "auto", "--visible-height": `${keyboard.visible}px` } as React.CSSProperties
            : undefined
      }
    >
      <div data-launcher>
        <LauncherBody key={`${wanted ?? ""}|${wantedMachine ?? ""}|${at?.x ?? ""},${at?.y ?? ""}`} project={wanted} machine={wantedMachine} onClose={onClose} />
      </div>
    </DialogSheet>
  );
}

function LauncherBody({ project: wanted, machine: wantedMachine, onClose }: { project?: string; machine?: string; onClose: () => void }) {
  const { client, focus } = useAgents();
  const start = useStartThread();
  const data = client.data;
  const machines = useMemo(() => [...data.machines.values()].map((r) => r.value).sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name)), [data.machines]);
  // With the machine each one is on (the record's, not the project's own).
  const projects = useMemo(() => [...data.projects.values()].filter((r) => !r.value.clone_status).map((r) => ({ ...r.value, machine: r.machine })), [data.projects]);
  const threads = useMemo(() => [...data.threads.values()].map((r) => r.value), [data.threads]);

  // A machine asked for wins; else, with no project asked for, the Development machine when it has
  // a project (docs/code/agents.md, "Roles"), read as the launcher opens.
  const [machineId, setMachineId] = useState<string | null>(() => {
    if (wantedMachine || wanted) return wantedMachine ?? null;
    const dev = roleMachine(data, "development");
    return dev && projects.some((p) => p.machine === dev.id) ? dev.id : null;
  });
  const [picked, setPicked] = useState<string | null>(() => {
    // On a machine asked for (or the Development one), only its projects count.
    const on = machineId;
    const pool = on ? projects.filter((p) => p.machine === on) : projects;
    const ts = on ? threads.filter((t) => pool.some((p) => p.id === t.project)) : threads;
    return defaultProject(pool, ts, wanted, lastProject(), usableIn(new Map(machines.map((m) => [m.id, m]))))?.id ?? null;
  });
  const project = projects.find((p) => p.id === picked);
  const machine = machines.find((m) => m.id === (machineId ?? project?.machine)) ?? machines.find((m) => m.online) ?? machines[0];
  const here = projects.filter((p) => p.machine === machine?.id).sort((a, b) => a.name.localeCompare(b.name));
  const inProject = project && project.machine === machine?.id ? project : here[0];
  // Adding a project is the one dialog (project-new.tsx); its "Start an agent" comes back here.
  const addProject = () => machine && openProjectDialog({ kind: "add", machine: machine.id });

  const choose = (p: Project) => {
    setPicked(p.id);
    rememberProject(p.id);
  };

  const state = machine && machineState(machine);
  const status = state === "asleep" || state === "stopped" ? "Starts with the agent" : state && coming(state) ? "Waiting for the sandbox" : state;
  const target = machine && (
    <div className="flex min-w-0 items-center gap-0.5 text-[12px] text-muted">
      <Select
        label="Project"
        title={inProject ? `Project · ${inProject.name}` : "Project"}
        variant="ghost"
        className="min-w-20 max-w-36 font-medium text-fg focus-visible:ring-2 focus-visible:ring-accent/60"
        popupClassName="max-w-[min(22rem,calc(100vw-2rem))]"
        icon={inProject ? <ProjectIcon project={inProject} className="size-4" /> : <FolderPlus className="size-3.5 text-subtle" />}
        placeholder="No project yet"
        value={inProject?.id ?? null}
        onChange={(id) => {
          if (id === ADD) return void addProject();
          const p = projects.find((x) => x.id === id);
          if (p) choose(p);
        }}
        options={[...here.map((p) => ({ value: p.id, label: p.name, icon: <ProjectIcon project={p} className="size-3.5" /> })), ...(machine?.online ? [{ value: ADD, label: "Add a project…", icon: <FolderPlus className="size-3.5 text-subtle" /> }] : [])]}
      />
      <span className="text-faint" aria-hidden>/</span>
      <Select
        label="Machine"
        title={`Machine · ${machine.name} · ${status}`}
        variant="ghost"
        className="min-w-0 max-w-44 focus-visible:ring-2 focus-visible:ring-accent/60"
        popupClassName="max-w-[min(22rem,calc(100vw-2rem))]"
        icon={<MachineIcon machine={machine} className="size-3.5" />}
        value={machine.id}
        onChange={(id) => {
          setMachineId(id);
          const first = projects.find((p) => p.machine === id);
          if (first) choose(first);
        }}
        options={machineOptions(machines, (m) => ({ hint: machineState(m) }))}
      />
    </div>
  );

  if (machine && inProject && !needsSetup(machine)) {
    return (
      <Composer
        key={inProject.id}
        mode={{ kind: "new", project: inProject, machine }}
        target={target}
        onSubmit={(c, opts) => start(machine, { type: "thread.create", project: inProject.id, ...c }, undefined, opts?.open !== false)}
      />
    );
  }

  return (
    <div className="agent-launcher w-[35rem] max-w-full rounded-2xl">
      <div className="flex min-h-12 items-center gap-2 pr-2.5 pl-4 text-muted">
        <DialogTitle className="shrink-0 text-[14px] font-medium text-fg max-sm:sr-only">New agent</DialogTitle>
        {target}
        <button type="button" onClick={onClose} aria-label="Close (Esc)" className="ml-auto grid size-8 shrink-0 place-items-center rounded-lg hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-4" />
        </button>
      </div>
      {machines.length === 0 ? (
        <div className="space-y-4 px-4 pt-2 pb-4 text-center">
          <h3 className="text-[20px] leading-tight font-semibold tracking-[-0.045em]">Connect a machine first</h3>
          <p className="mx-auto max-w-md text-[13px] text-muted">Agents run on your own computer or on a sandbox roll hosts.</p>
          <AddMachinePaths
            onCreated={(m) => {
              onClose();
              focus(`m:${m.id}`);
            }}
          />
        </div>
      ) : machine && needsSetup(machine) ? (
        // Nothing could run the prompt there yet: the next step instead of a composer that fails.
        <ProviderSetup machine={machine} className="mx-3 mb-3" />
      ) : (
        <div className="px-3 pb-3">
          <Offline machine={machine} onAdd={addProject} />
        </div>
      )}
    </div>
  );
}

/** Online, but no provider installed or none logged in. */
const needsSetup = (m: Machine) => m.online && ["none", "login"].includes(readiness(m).state);

function Offline({ machine, onAdd }: { machine: Machine | undefined; onAdd: () => void }) {
  return (
    <div className="rounded-xl border border-dashed border-line-2 px-4 py-6 text-center text-[13px] text-muted">
      {!machine?.online ? (
        <>
          {machine?.name ?? "The machine"} is offline. Start it with <code className="font-mono text-fg">roll agent up</code>.
        </>
      ) : (
        <>
          No project on {machine.name} yet.{" "}
          <button onClick={onAdd} className="text-accent hover:underline">
            Add one
          </button>
          .
        </>
      )}
    </div>
  );
}
