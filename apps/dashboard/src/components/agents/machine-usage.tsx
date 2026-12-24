import { useSyncExternalStore } from "react";
import { USAGE_FEATURE, type Gauge, type Machine } from "@/lib/agents-api";
import { useAgents } from "./use-agents";

const GB = 1024 ** 3;
const gb = (bytes: number) => (bytes / GB).toLocaleString("en-US", { maximumFractionDigits: bytes < 10 * GB ? 1 : 0 });
/** Memory or a disk this full is about to stop the work on it. */
const FULL = 90;

/**
 * What a machine is using right now (docs/code/agents.md, "Usage"): its CPU, memory and disk, each a
 * number over a thin bar, moving as its daemon says so. The room is there from the start, so a card
 * doesn't grow as the first numbers come. Nothing for a machine that's off, or whose daemon is older.
 */
export function MachineUsage({ machine }: { machine: Machine }) {
  const { client } = useAgents();
  const u = useSyncExternalStore((f) => client.onUsage(machine.id, f), () => client.usageOf(machine.id), () => undefined);
  if (!machine.online || !machine.info?.features?.includes(USAGE_FEATURE)) return null;
  return (
    <div data-usage role="group" aria-label="In use now" className="grid grid-cols-3 gap-3">
      <Meter label="CPU" value={u?.cpu} busy={(u?.cpu ?? 0) >= 10} title={u && `CPU: ${u.cpu}% in use`} />
      <Meter label="RAM" {...gauge(u?.memory, "Memory")} />
      <Meter label="Disk" {...gauge(u?.disk, "Disk")} />
    </div>
  );
}

function gauge(g: Gauge | undefined, what: string) {
  if (!g?.total) return {};
  const value = Math.round((g.used / g.total) * 100);
  return { value, full: value >= FULL, title: `${what}: ${gb(g.used)} of ${gb(g.total)} GB in use` };
}

function Meter({ label, value, title, busy = false, full = false }: { label: string; value?: number; title?: string; busy?: boolean; full?: boolean }) {
  return (
    <div title={title} className="min-w-0">
      <p className="flex items-baseline justify-between gap-1 text-[10.5px] leading-4 text-subtle">
        <span data-line>{label}</span>
        <span data-line className={`font-mono tabular-nums ${full ? "text-danger" : "text-muted"}`}>{value === undefined ? "–" : `${value}%`}</span>
      </p>
      <div data-meter data-mark className="mt-0.5 h-[3px] overflow-hidden rounded-full bg-fg/10">
        <span className={`block h-full origin-left rounded-full transition-transform duration-700 ease-out motion-reduce:transition-none ${full ? "bg-danger" : busy ? "bg-accent" : "bg-fg/35"}`} style={{ transform: `scaleX(${(value ?? 0) / 100})` }} />
      </div>
    </div>
  );
}
