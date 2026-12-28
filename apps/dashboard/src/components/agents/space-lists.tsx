/** The machines in the dashboard's sidebar while the space is open (`space-sidebar.tsx`): sandboxes and computers, each a row with its state and its controls. */
import { BellDot, MoreHorizontal, Play, Plus } from "lucide-react";
import { memo, type ReactNode } from "react";
import { Link } from "@/components/link";
import { coming, machineState, reachable, type Machine } from "@/lib/agents-api";
import { rolling } from "@/lib/agents-rolling";
import type { AgentsData } from "@/lib/agents-store";
import { agentsHref, setAgentsView, useAgentsSurface } from "@/lib/agents-surface";
import { SectionHead, useFolded } from "../workspace/side-section";
import type { Way } from "./add-machine";
import { MachineIcon } from "./identity";
import { machinePower, useMachineActions } from "./machine-actions";
import { Menu } from "./menu";
import { useAgents } from "./use-agents";

/** The owner's machines: roll's sandboxes, then their own computers, each by name. */
export function machinesOf(data: Pick<AgentsData, "machines">): { sandboxes: Machine[]; computers: Machine[] } {
  const all = [...data.machines.values()].map((r) => r.value).sort((a, b) => a.name.localeCompare(b.name));
  return { sandboxes: all.filter((m) => m.sandbox), computers: all.filter((m) => !m.sandbox) };
}

export interface AtWork {
  running: number;
  waiting: number;
}
const NONE: AtWork = { running: 0, waiting: 0 };

/** What goes on on each machine now: the threads that work, and those that wait for you. */
export function atWork(data: AgentsData): (machine: string) => AtWork {
  const out = new Map<string, AtWork>();
  const { busy, requests } = rolling(data);
  const waits = new Set(requests.map((q) => q.thread));
  for (const id of new Set([...busy.map((t) => t.id), ...waits])) {
    const r = data.threads.get(id);
    if (!r) continue;
    const n = out.get(r.machine) ?? NONE;
    out.set(r.machine, waits.has(id) || r.value.status === "waiting" ? { ...n, waiting: n.waiting + 1 } : { ...n, running: n.running + 1 });
  }
  return (m) => out.get(m) ?? NONE;
}

export const MachineLists = memo(function MachineLists({ data, onAdd }: { data: AgentsData; onAdd: (way: Way) => void }) {
  const { sandboxes, computers } = machinesOf(data);
  const work = atWork(data);
  return (
    <div className="mt-5 flex flex-col gap-4">
      <Section id="space-sandboxes" title="Sandboxes" add="New sandbox" onAdd={() => onAdd("sandbox")} machines={sandboxes} work={work} />
      <Section id="space-computers" title="Your computers" add="Connect a computer" onAdd={() => onAdd("computer")} machines={computers} work={work} />
    </div>
  );
});

function Section({ id, title, add, onAdd, machines, work }: { id: string; title: string; add: string; onAdd: () => void; machines: readonly Machine[]; work: (machine: string) => AtWork }) {
  const [open, toggle] = useFolded(id);
  return (
    <section aria-label={title}>
      <SectionHead title={title} open={open} onToggle={toggle}>
        <button type="button" data-goes="" onClick={onAdd} aria-label={add} title={add} className="mr-2 grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
          <Plus className="size-3.5" />
        </button>
      </SectionHead>
      {open && (
        <ul className="flex flex-col gap-0.5">
          {machines.map((m) => (
            <MachineRow key={m.id} machine={m} work={work(m.id)} />
          ))}
          {!machines.length && (
            <li>
              <button type="button" data-goes="" onClick={onAdd} className="w-full rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg">
                {add}
              </button>
            </li>
          )}
        </ul>
      )}
    </section>
  );
}

function MachineRow({ machine, work }: { machine: Machine; work: AtWork }) {
  const env = useAgents();
  const { page, view } = useAgentsSurface();
  const here = page.kind === "machines" && page.machine === machine.id && view.kind !== "automations";
  const items = useMachineActions(machine);
  const power = machinePower(env, machine);
  const to = { kind: "machines", machine: machine.id } as const;
  return (
    <li className={`group/m relative flex h-8 items-center rounded-lg transition-colors ${here ? "bg-fg/[0.06] text-fg" : "text-muted hover:bg-fg/[0.03] hover:text-fg"}`}>
      <Link
        href={agentsHref(to)}
        data-goes=""
        aria-current={here ? "page" : undefined}
        onClick={(e) => {
          if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
          e.preventDefault();
          setAgentsView(to);
        }}
        className="flex h-full min-w-0 flex-1 items-center gap-2.5 rounded-lg pl-2 text-[13px]"
      >
        <span className="grid w-[26px] shrink-0 place-items-center">
          <MachineIcon machine={machine} tile className={`size-5 transition-opacity ${machine.online ? "" : "opacity-45"}`} />
        </span>
        <span className="truncate">{machine.name}</span>
      </Link>
      <span className="shrink-0 pr-2 pl-1 text-[11px] group-focus-within/m:hidden group-hover/m:hidden group-has-data-popup-open/m:hidden [@media(hover:none)]:pr-1">
        <MachineState machine={machine} work={work} short />
      </span>
      <span className="hidden shrink-0 items-center pr-1 group-focus-within/m:flex group-hover/m:flex group-has-data-popup-open/m:flex [@media(hover:none)]:flex">
        {power && machineState(machine) !== "online" && (
          <Quick label={`${power.label}: ${machine.name}`} onClick={power.onSelect}>
            <Play className="size-3.5" />
          </Quick>
        )}
        {env.startNew && reachable(machine) && (
          <Quick label={`New agent on ${machine.name}`} goes onClick={() => env.startNew!(undefined, { machine: machine.id })}>
            <Plus className="size-3.5" />
          </Quick>
        )}
        <Menu label={`${machine.name} actions`} align="start" className="[&>button]:size-6" trigger={<MoreHorizontal className="size-3.5" />} items={items} />
      </span>
    </li>
  );
}

const Quick = ({ label, goes, onClick, children }: { label: string; goes?: boolean; onClick: () => void; children: ReactNode }) => (
  <button type="button" data-goes={goes ? "" : undefined} aria-label={label} title={label} onClick={onClick} className="grid size-6 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.07] hover:text-fg">
    {children}
  </button>
);

/** A machine's state in a word: what waits for you or works on it, else whether it's there. `short`: up and quiet is only its dot. */
export function MachineState({ machine, work, short = false }: { machine: Machine; work: AtWork; short?: boolean }) {
  const state = machineState(machine);
  const { running, waiting } = work;
  if (waiting && state !== "offline")
    return (
      <span className="flex items-center gap-1.5 text-accent tabular-nums" title={`${waiting} waiting for you${running ? `, ${running} running` : ""}`}>
        <BellDot aria-hidden className="size-3" />
        <span aria-label={`${waiting} waiting for you`}>{short ? waiting : `${waiting} ${waiting === 1 ? "needs" : "need"} you`}</span>
        {!short && running > 0 && <span className="text-muted">· {running} running</span>}
      </span>
    );
  if (running && state !== "offline")
    return (
      <span className="flex items-center gap-1.5 text-accent tabular-nums">
        <i aria-hidden className="pulse-dot size-1.5 rounded-full bg-accent" />
        <span aria-label={`${running} running`}>{short ? running : `${running} running`}</span>
      </span>
    );
  if (state === "online")
    return (
      <span className="flex items-center gap-1.5 text-muted">
        <i aria-hidden className="size-1.5 rounded-full bg-ok" />
        <span className={short ? "sr-only" : undefined}>{short ? "online" : "Online"}</span>
      </span>
    );
  return <span className={coming(state) ? "shimmer" : "text-subtle"}>{short ? state : state[0].toUpperCase() + state.slice(1)}</span>;
}
