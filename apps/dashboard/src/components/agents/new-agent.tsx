import { FolderPlus, Server, X } from "lucide-react";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Machine, Project } from "@/lib/agents-api";
import { AddMachinePaths } from "./add-machine";
import { Composer } from "./composer";
import { openProjectDialog } from "@/lib/agents-project-dialogs";
import { readiness } from "@/lib/agents-setup";
import { ProviderSetup } from "./provider-setup";
import { AccountNeededHere } from "./model-access";
import { gatewayEndpoint } from "./gateway/shared";
import { MachineIcon, ProjectIcon } from "./identity";
import { Select } from "./ui";
import { DialogSheet, DialogTitle } from "./ui/dialog";
import { defaultProject, lastProject, rememberProject, usableIn, useStartThread } from "./new-thread";
import { roleMachine } from "@/lib/machine-roles";
import { machineOptions } from "./machine-options";
import { useAgents } from "./use-agents";

const ADD = "+";

/**
 * The launcher: a small composer over the canvas (T3's new thread, as a popup). Pick the machine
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
  // Dropped on the canvas: open there, kept inside the surface. Asked for somewhere else while it's
  // open (another + or drop), it glides there and starts over inside (it replayed its entrance).
  const panel = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState(at ? { left: at.x - 24, top: at.y - 20 } : null);
  useLayoutEffect(() => {
    const el = panel.current?.parentElement;
    const host = el?.offsetParent as HTMLElement | null;
    if (!at) return setPos(null);
    if (!el || !host) return;
    const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(v, Math.max(lo, hi)));
    setPos({ left: clamp(at.x - 24, 12, host.clientWidth - el.offsetWidth - 12), top: clamp(at.y - 20, 56, host.clientHeight - el.offsetHeight - 12) });
  }, [at]);
  return (
    // The shared dialog's frame (Base UI): focus taken, kept inside and given back; Escape (a
    // picker's closes the picker only) and a press outside close it; it shrinks back and fades,
    // inert, before it unmounts. Portaled into the surface, so a drop point is where it opens.
    <DialogSheet
      open={open}
      onClose={onClose}
      onExited={onExited}
      label="New agent"
      container={container}
      backdropClassName={`${container ? "absolute" : "fixed"} inset-0 z-40 bg-black/25`}
      viewportClassName={`${container ? "absolute" : "fixed"} inset-0 z-50`}
      // One surface, the composer's own (T3's new thread, Linear's new issue): no card inside a card.
      className={`absolute w-[min(640px,calc(100%-24px))] overflow-hidden rounded-2xl border border-outline bg-raised shadow-sheet inset-shadow-highlight ${pos ? "" : "top-[min(14vh,120px)] left-1/2 -ml-[min(320px,calc(50%-12px))]"}`}
      // Retargeted, it glides to the new point on the same curve.
      style={pos ? { left: pos.left, top: pos.top, transformOrigin: "24px 20px", transitionProperty: "scale, opacity, left, top" } : undefined}
    >
      <div ref={panel} data-launcher>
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

  return (
    <>
        {/* The title, then where it runs; every row starts on the text's left edge (16px). */}
        <div className="flex h-11 items-center gap-0.5 pr-2 pl-4 text-[12px] text-subtle">
          <DialogTitle className="pr-2 text-[13px] font-semibold tracking-[-0.02em] text-fg">New agent</DialogTitle>
          {machines.length > 0 && (
            <>
              <Select
                label="Machine"
                variant="ghost"
                icon={machine ? <MachineIcon machine={machine} className="size-3.5" /> : <Server className="size-3.5" />}
                value={machine?.id ?? null}
                onChange={(id) => {
                  setMachineId(id);
                  const first = projects.find((p) => p.machine === id);
                  if (first) choose(first);
                }}
                options={machineOptions(machines, (m) => ({ hint: m.online ? "online" : m.sandbox ? "asleep" : "offline" }))}
              />
              <span aria-hidden className="text-faint">/</span>
              <Select
                label="Project"
                variant="ghost"
                icon={inProject ? <ProjectIcon project={inProject} className="size-3.5" /> : <FolderPlus className="size-3.5 text-subtle" />}
                placeholder="No project yet"
                value={inProject?.id ?? null}
                onChange={(id) => {
                  if (id === ADD) return void addProject();
                  const p = projects.find((x) => x.id === id);
                  if (p) choose(p);
                }}
                options={[...here.map((p) => ({ value: p.id, label: p.name, icon: <ProjectIcon project={p} className="size-3.5" /> })), ...(machine?.online ? [{ value: ADD, label: "Add a project…", icon: <FolderPlus className="size-3.5 text-subtle" /> }] : [])]}
              />
            </>
          )}
          <button type="button" onClick={onClose} aria-label="Close (Esc)" title="Close (Esc)" className="ml-auto grid size-7 shrink-0 place-items-center rounded-md hover:bg-fg/[0.06] hover:text-fg">
            <X className="size-3.5" />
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
        ) : inProject && machine ? (
          <>
          {gatewayEndpoint(machine) && <AccountNeededHere machine={machine} className="mx-3 mb-2" />}
          <Composer
            key={inProject.id}
            bare
            mode={{ kind: "new", project: inProject, machine }}
            onSubmit={(c, opts) => start(machine, { type: "thread.create", project: inProject.id, ...c }, undefined, opts?.open !== false)}
          />
          </>
        ) : (
          <div className="px-3 pb-3">
            <Offline machine={machine} onAdd={addProject} />
          </div>
        )}
        {inProject && machine && !needsSetup(machine) && (
          // Keys, for a keyboard: not on a touch screen.
          // A footer flush with the surface's bottom (Raycast's action bar), one line at every width.
          <p className="flex h-9 items-center gap-4 overflow-hidden border-t border-line px-4 text-[11.5px] whitespace-nowrap text-subtle pointer-coarse:hidden">
            <span className="flex items-center gap-1.5">
              <Kbd>↵</Kbd> start
            </span>
            <span className="flex items-center gap-1.5 max-sm:hidden">
              <Kbd>⇧</Kbd>
              <Kbd>↵</Kbd> new line
            </span>
            <span className="flex items-center gap-1.5 max-sm:hidden">
              <Kbd>⇧</Kbd>
              <Kbd>⇥</Kbd> plan first
            </span>
            <span className="ml-auto flex items-center gap-1.5">
              <Kbd>esc</Kbd> close
            </span>
          </p>
        )}
    </>
  );
}

/** One key: a square cap (wider for a word), the same height for every key. */
function Kbd({ children }: { children: string }) {
  return <kbd className="inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-line-2 bg-fg/[0.03] px-1 font-sans text-[11px] leading-none text-muted">{children}</kbd>;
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
