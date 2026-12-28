/**
 * What can be done with a machine, the same everywhere it shows (docs/code/agents.md,
 * "Machines"): its card's ⋯, its name on a project's group in the sidebar, and its settings.
 * `machineActions` is the one list: a new agent or project there, a sandbox's wake, start and
 * stop, copies, its disk's size and room, rename, settings, and deleting a sandbox or removing a connected machine (each asked
 * once more). What fails says so in a toast.
 */

import { ArrowUpCircle, Copy, Eraser, FolderPlus, HardDrive, Pencil, Play, Plus, Settings2, Square, Trash2, Unplug } from "lucide-react";
import { useState } from "react";
import { DISK_FEATURE, reachable, type Machine } from "@/lib/agents-api";
import { closeProjectDialog, openProjectDialog } from "@/lib/agents-project-dialogs";
import { setAgentsView } from "@/lib/agents-surface";
import { canCopy, canStart, canStop, sandboxUpdateNote, sandboxUpdateStatus } from "@/lib/sandboxes-api";
import { input, primary, btn } from "../ui";
import type { MenuItem } from "./menu";
import { showInboxToast } from "./threads-sidebar";
import { Dialog } from "./ui/dialog";
import { useAgents, type AgentsCtx } from "./use-agents";

export type MachineActionsEnv = Pick<AgentsCtx, "client" | "owner" | "startNew" | "services" | "sandboxes" | "readOnly">;

/** Run a machine action, saying in a toast what went wrong. */
async function attempt(what: string, fn: () => Promise<unknown>, after?: () => void) {
  try {
    await fn();
    after?.();
  } catch (e) {
    showInboxToast({ text: `Couldn't ${what}: ${e instanceof Error ? e.message : String(e)}`, error: true });
  }
}

/** A sandbox's one switch: wake or start it, or stop it. None for a computer, or while it's on its way. */
export function machinePower(env: MachineActionsEnv, machine: Machine): MenuItem | undefined {
  const { owner, services, sandboxes, readOnly } = env;
  const sb = machine.sandbox ? sandboxes?.byMachine.get(machine.id) : undefined;
  if (!sb || !services || readOnly) return;
  const reload = () => sandboxes?.reload();
  if (canStart(sb)) {
    const asleep = machine.sandbox?.status === "stopped" && machine.sandbox.stopped_reason !== "owner";
    return { label: asleep ? "Wake it now" : "Start", icon: <Play />, onSelect: () => void attempt(`start ${machine.name}`, () => services.sandboxes.start(owner, sb.id), reload) };
  }
  if (canStop(sb)) return { label: "Stop", icon: <Square />, onSelect: () => void attempt(`stop ${machine.name}`, () => services.sandboxes.stop(owner, sb.id), reload) };
}

/**
 * A machine's actions, in this order: new agent, add a project, wake or start and stop (a
 * sandbox), copies of it, its disk, freeing up space on it, rename, settings, then delete the sandbox or remove the machine.
 */
export function machineActions(env: MachineActionsEnv, machine: Machine, opts: { onGone?: () => void } = {}): MenuItem[] {
  const { owner, startNew, services, sandboxes, readOnly } = env;
  if (readOnly) return [{ label: "Settings", icon: <Settings2 />, onSelect: () => setAgentsView({ kind: "settings", target: `m:${machine.id}` }) }];
  const sb = machine.sandbox ? sandboxes?.byMachine.get(machine.id) : undefined;
  const update = sb && sandboxUpdateNote(sb);
  const up = reachable(machine);
  const reload = () => sandboxes?.reload();
  const gone = () => {
    reload();
    opts.onGone?.();
  };
  const items: (MenuItem | false | undefined)[] = [
    !!startNew && up && { label: "New agent here", icon: <Plus />, onSelect: () => startNew(undefined, { machine: machine.id }) },
    up && { label: "Add a project", icon: <FolderPlus />, onSelect: () => openProjectDialog({ kind: "add", machine: machine.id }) },
    machinePower(env, machine),
    !!sb && sb.image_pending && !update && {
      label: sandboxUpdateStatus(sb)!,
      icon: <ArrowUpCircle />,
      disabled: true,
      onSelect: () => {},
    },
    !!sb && !!services && !!update && {
      label: "Update",
      icon: <ArrowUpCircle />,
      line: sandboxUpdateStatus(sb) ?? undefined,
      confirm: "Update now?",
      note: update,
      onSelect: () => void attempt(`update ${machine.name}`, () => services.sandboxes.update(owner, sb.id), reload),
    },
    !!sb && !!services && !!sandboxes?.list?.copies && canCopy(sb) && { label: "Make copies…", icon: <Copy />, onSelect: () => openProjectDialog({ kind: "copy", machine: machine.id }) },
    !!sb?.disk_max_gb && !!services && sb.desired !== "deleted" && {
      label: "Disk size…",
      icon: <HardDrive />,
      line: sb.disk_max_gb > sb.size.disk_gb ? `${sb.size.disk_gb} GB, grows up to ${sb.disk_max_gb} GB` : `${sb.size.disk_gb} GB`,
      onSelect: () => openProjectDialog({ kind: "disk", machine: machine.id }),
    },
    !!machine.sandbox && machine.online && !!machine.info?.features?.includes(DISK_FEATURE) && {
      label: "Free up space…",
      icon: <Eraser />,
      onSelect: () => openProjectDialog({ kind: "space", machine: machine.id }),
    },
    !!services && { label: "Rename…", icon: <Pencil />, onSelect: () => openProjectDialog({ kind: "rename", machine: machine.id }) },
    { label: "Settings", icon: <Settings2 />, onSelect: () => setAgentsView({ kind: "settings", target: `m:${machine.id}` }) },
    !!sb && !!services && sb.status !== "deleting" && {
      label: "Delete sandbox",
      confirm: "Delete it and its disk?",
      icon: <Trash2 />,
      danger: true,
      onSelect: () => void attempt(`delete ${machine.name}`, () => services.sandboxes.remove(owner, sb.id), gone),
    },
    !machine.sandbox && !!services && {
      label: "Remove from roll",
      confirm: `Remove ${machine.name}?`,
      icon: <Unplug />,
      danger: true,
      onSelect: () => void attempt(`remove ${machine.name}`, () => services.machines.remove(owner, machine.id), opts.onGone),
    },
  ];
  return items.filter((i): i is MenuItem => !!i);
}

/** `machineActions` for a component. */
export function useMachineActions(machine: Machine, opts: { onGone?: () => void } = {}): MenuItem[] {
  return machineActions(useAgents(), machine, opts);
}

/** A machine's new name, in a small dialog (its settings have the same field). */
export function RenameMachineDialog({ machine, open, onExited }: { machine: Machine; open: boolean; onExited?: () => void }) {
  const { owner, services } = useAgents();
  const [name, setName] = useState(machine.name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const next = name.trim();
  return (
    <Dialog open={open} onExited={onExited} onClose={closeProjectDialog} busy={busy} title={`Rename ${machine.name}`}>
      <form
        className="space-y-3"
        onSubmit={async (e) => {
          e.preventDefault();
          if (!services || !next || next === machine.name) return closeProjectDialog();
          setBusy(true);
          setError(null);
          try {
            await services.machines.rename(owner, machine.id, next);
            closeProjectDialog();
          } catch (err) {
            setError(err instanceof Error ? err.message : String(err));
          } finally {
            setBusy(false);
          }
        }}
      >
        <input autoFocus value={name} onChange={(e) => setName(e.target.value)} aria-label="Machine name" spellCheck={false} className={`${input} w-full`} onFocus={(e) => e.currentTarget.select()} />
        {error && (
          <p role="alert" className="text-[12px] text-danger">
            {error}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <button type="button" className={btn} onClick={closeProjectDialog}>
            Cancel
          </button>
          <button type="submit" className={primary} disabled={busy || !next}>
            {busy ? <span className="shimmer">Renaming…</span> : "Rename"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
