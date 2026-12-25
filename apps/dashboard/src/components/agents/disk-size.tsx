/**
 * A sandbox's disk (docs/code/agents.md, "Room on the disk"): how full it is, how large it may get
 * by itself, and making it larger now. Nothing running on it stops.
 */

import { useState, useSyncExternalStore } from "react";
import { DISK_FEATURE, type Machine } from "@/lib/agents-api";
import { closeProjectDialog, openProjectDialog } from "@/lib/agents-project-dialogs";
import { formatBytes, formatUsd } from "@/lib/roll-api";
import { diskMonthly, diskSteps } from "@/lib/sandbox-disk";
import type { Sandbox } from "@/lib/sandboxes-api";
import { btn, primary } from "../ui";
import { DiskBar } from "./machine-usage";
import { ago } from "./shared";
import { Dialog } from "./ui/dialog";
import { Select } from "./ui/select";
import { useAgents } from "./use-agents";

export function DiskDialog({ machine, open, onExited }: { machine: Machine; open: boolean; onExited?: () => void }) {
  const { sandboxes } = useAgents();
  const sb = sandboxes?.byMachine.get(machine.id);
  if (!sb?.disk_max_gb) return null;
  return <Disk machine={machine} sb={sb} most={sb.disk_max_gb} open={open} onExited={onExited} />;
}

function Disk({ machine, sb, most, open, onExited }: { machine: Machine; sb: Sandbox; most: number; open: boolean; onExited?: () => void }) {
  const { client, owner, services, sandboxes } = useAgents();
  const u = useSyncExternalStore((f) => client.onUsage(machine.id, f), () => client.usageOf(machine.id), () => undefined);
  const now = sb.size.disk_gb;
  const limit = Math.max(sb.disk_limit_gb ?? most, now);
  const [gb, setGb] = useState(now);
  const was = Math.min(Math.max(most, now), limit);
  const [max, setMax] = useState(was);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // It may have grown by itself while this was open.
  const size = Math.max(gb, now);
  const upTo = Math.max(max, size);
  const same = size === now && upTo === was;
  const save = async () => {
    if (!services) return;
    setBusy(true);
    setError(null);
    try {
      await services.sandboxes.disk(owner, sb.id, { ...(size !== now && { gb: size }), ...(upTo !== was && { max_gb: upTo }) });
      sandboxes?.reload();
      closeProjectDialog();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const [cost, costMost] = [diskMonthly(sb, size), diskMonthly(sb, upTo)];
  const running = sb.status === "running";
  return (
    <Dialog
      open={open}
      onExited={onExited}
      onClose={closeProjectDialog}
      busy={busy}
      title={`Disk on ${machine.name}`}
      footer={
        now >= limit ? (
          <button type="button" className={primary} onClick={closeProjectDialog}>
            Done
          </button>
        ) : (
          <>
            <button type="button" className={btn} disabled={busy} onClick={closeProjectDialog}>
              Cancel
            </button>
            <button type="button" className={primary} disabled={busy || same} onClick={() => void save()}>
              {busy ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </>
        )
      }
    >
      <div className="space-y-4">
        <div>
          <p className="flex items-baseline justify-between text-[13px]">
            <span>
              <span className="font-[510]">{now} GB</span>
              {u?.disk && <span className="text-muted">, {formatBytes(Math.max(u.disk.total - u.disk.used, 0))} free</span>}
            </span>
            {machine.online && machine.info?.features?.includes(DISK_FEATURE) && (
              <button type="button" className="rounded-sm text-[12px] font-medium text-accent outline-none hover:underline focus-visible:ring-2 focus-visible:ring-accent/60" onClick={() => openProjectDialog({ kind: "space", machine: machine.id })}>
                Free up space
              </button>
            )}
          </p>
          {u?.disk && <DiskBar disk={u.disk} />}
          {u?.cleared && (
            <p className="mt-1.5 text-[12px] text-subtle">
              Cleared {formatBytes(u.cleared.bytes)} of build files by itself {ago(u.cleared.at)}, as it was almost full.
            </p>
          )}
        </div>
        {now >= limit ? (
          <p className="text-[13px] text-muted">This is the largest disk this sandbox can have. A larger plan or a sandbox with more memory can have more.</p>
        ) : (
          <>
            <Choice title="Grows by itself" text="Gets larger as it fills up. Nothing on it stops." value={upTo} disabled={busy} onChange={setMax} options={diskSteps(size, limit).map((n) => ({ value: n, label: n === size ? "Off" : `Up to ${n} GB` }))} />
            <Choice
              title="Size now"
              text={running ? "It can't be made smaller again." : "Start the sandbox to make it larger."}
              value={size}
              disabled={busy || !running}
              onChange={setGb}
              options={diskSteps(now, limit).map((n) => ({ value: n, label: `${n} GB` }))}
            />
            {!!cost && (
              <p className="text-[12px] text-subtle">
                {size} GB is {formatUsd(cost)} a month{costMost && upTo > size ? `, and ${formatUsd(costMost)} if it grows to ${upTo} GB` : ""}. You pay for the size it has.
              </p>
            )}
          </>
        )}
        {error && (
          <p role="alert" className="text-[12px] text-danger">
            {error}
          </p>
        )}
      </div>
    </Dialog>
  );
}

function Choice({ title, text, value, options, disabled, onChange }: { title: string; text: string; value: number; options: { value: number; label: string }[]; disabled: boolean; onChange: (n: number) => void }) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div className="min-w-0">
        <p className="text-[13px] font-[510]">{title}</p>
        <p className="text-[12px] text-subtle">{text}</p>
      </div>
      <Select label={title} value={String(value)} onChange={(v) => onChange(Number(v))} disabled={disabled} className="w-36 shrink-0" options={options.map((o) => ({ value: String(o.value), label: o.label }))} />
    </div>
  );
}
