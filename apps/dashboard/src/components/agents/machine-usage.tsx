import { useSyncExternalStore } from "react";
import { DISK_FEATURE, USAGE_FEATURE, type Gauge, type Machine } from "@/lib/agents-api";
import { openProjectDialog } from "@/lib/agents-project-dialogs";
import { useAgents } from "./use-agents";

const GB = 1024 ** 3;
const gb = (bytes: number) => (bytes / GB).toLocaleString("en-US", { maximumFractionDigits: bytes < 10 * GB ? 1 : 0 });
/** Memory or a disk this full is about to stop the work on it. */
const FULL = 90;
/** A sandbox's disk this full says so in words, with what to do about it. */
const FILLING = 80;

/**
 * What a machine is using right now (docs/code/agents.md, "Usage"): its CPU, memory and disk, each a
 * number over a thin bar, moving as its daemon says so. The room is there from the start, so a card
 * doesn't grow as the first numbers come. Nothing for a machine that's off, or whose daemon is older;
 * among many machines (`tiled`) a sandbox that's off keeps them, empty, so its card stays the size it was.
 * A sandbox whose disk is filling up says how much is left, with a way to free some.
 */
export function MachineUsage({ machine, tiled = false }: { machine: Machine; tiled?: boolean }) {
  const { client } = useAgents();
  const said = useSyncExternalStore((f) => client.onUsage(machine.id, f), () => client.usageOf(machine.id), () => undefined);
  const kept = tiled && !!machine.sandbox && !machine.online;
  if (!kept && (!machine.online || !machine.info?.features?.includes(USAGE_FEATURE))) return null;
  if (kept && machine.info && !machine.info.features?.includes(USAGE_FEATURE)) return null;
  const u = machine.online ? said : undefined;
  return (
    <>
      <div data-usage role="group" aria-label="In use now" className={`grid grid-cols-3 gap-3 ${kept ? "opacity-50" : ""}`}>
        <Meter label="CPU" value={u?.cpu} busy={(u?.cpu ?? 0) >= 10} title={u && `CPU: ${u.cpu}% in use`} />
        <Meter label="RAM" {...gauge(u?.memory, "Memory")} />
        {tiled && machine.sandbox && u?.disk ? <DiskMeter machine={machine} disk={u.disk} /> : <Meter label="Disk" {...gauge(u?.disk, "Disk")} />}
      </div>
      {!tiled && machine.sandbox && u?.disk && <DiskFilling machine={machine} disk={u.disk} />}
    </>
  );
}

/** Among many machines the meter itself is the way to free some space: a line of its own came and went with every sleep. */
function DiskMeter({ machine, disk }: { machine: Machine; disk: Gauge }) {
  const { readOnly } = useAgents();
  const g = gauge(disk, "Disk");
  const meter = <Meter label="Disk" {...g} />;
  if ((g.value ?? 0) < FILLING || readOnly || !machine.info?.features?.includes(DISK_FEATURE)) return meter;
  const says = `${g.full ? "Disk almost full" : "Disk filling up"}, ${gb(disk.total - disk.used)} GB left. Free up space`;
  return (
    <button type="button" data-nodrag title={says} aria-label={says} onClick={() => openProjectDialog({ kind: "space", machine: machine.id })} className="-m-1 min-w-0 rounded-md p-1 text-left outline-none transition-colors duration-150 hover:bg-fg/[0.06] focus-visible:ring-1 focus-visible:ring-accent/60">
      <Meter label="Disk" value={g.value} full={g.full} filling />
    </button>
  );
}

function DiskFilling({ machine, disk }: { machine: Machine; disk: Gauge }) {
  const { readOnly } = useAgents();
  const { value = 0, full } = gauge(disk, "Disk");
  if (value < FILLING) return null;
  return (
    <div data-nodrag role="status" className="flex items-center justify-between gap-2 text-[11.5px]">
      <span data-line className={`min-w-0 truncate ${full ? "text-danger" : "text-muted"}`}>
        {full ? "Disk almost full" : "Disk filling up"}, {gb(disk.total - disk.used)} GB left
      </span>
      {!readOnly && machine.info?.features?.includes(DISK_FEATURE) && (
        <button type="button" onClick={() => openProjectDialog({ kind: "space", machine: machine.id })} className="shrink-0 rounded-sm font-medium text-accent outline-none hover:underline focus-visible:ring-2 focus-visible:ring-accent/60">
          Free up space
        </button>
      )}
    </div>
  );
}

function gauge(g: Gauge | undefined, what: string) {
  if (!g?.total) return {};
  const value = Math.round((g.used / g.total) * 100);
  return { value, full: value >= FULL, title: `${what}: ${gb(g.used)} of ${gb(g.total)} GB in use` };
}

function Meter({ label, value, title, busy = false, full = false, filling = false }: { label: string; value?: number; title?: string; busy?: boolean; full?: boolean; filling?: boolean }) {
  return (
    <div title={title} className="min-w-0">
      <p className="flex items-baseline justify-between gap-1 text-[10.5px] leading-4 text-subtle">
        <span data-line>{label}</span>
        <span data-line className={`font-mono tabular-nums ${full ? "text-danger" : filling ? "text-accent" : "text-muted"}`}>{value === undefined ? "–" : `${value}%`}</span>
      </p>
      <div data-meter data-mark className="mt-0.5 h-[3px] overflow-hidden rounded-full bg-fg/10">
        <span className={`block h-full origin-left rounded-full transition-transform duration-700 ease-out motion-reduce:transition-none ${full ? "bg-danger" : busy ? "bg-accent" : "bg-fg/35"}`} style={{ transform: `scaleX(${(value ?? 0) / 100})` }} />
      </div>
    </div>
  );
}
