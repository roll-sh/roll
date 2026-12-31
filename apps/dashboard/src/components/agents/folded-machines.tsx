/**
 * The sandboxes with nothing on them as one card of the canvas (`foldMachines` in
 * lib/agents-graph.ts): how many, and how many are up. Hovering its summary lists them, each a
 * click from its own page; the card itself opens Machines, where every one has a card.
 */

import { CornerDownRight } from "lucide-react";
import { useState } from "react";
import { machineState, type Machine } from "@/lib/agents-api";
import { setAgentsView } from "@/lib/agents-surface";
import { useCanvasFolds } from "./canvas-folds";
import { MachineIcon } from "./identity";
import { Card } from "./nodes";
import { Popover, PopoverPopup, PopoverTrigger } from "./ui";
import { useAgents } from "./use-agents";

const GROUPS = ["online", "starting", "asleep", "stopped", "offline"] as const;
const groupOf = (m: Machine): (typeof GROUPS)[number] => {
  const s = machineState(m);
  return s === "booting" || s === "waking" || s === "connecting" ? "starting" : s;
};

export function FoldedMachines() {
  const { client } = useAgents();
  const { machines: ids = [] } = useCanvasFolds();
  const [open, setOpen] = useState(false);
  const machines = ids
    .flatMap((id) => client.data.machines.get(id)?.value ?? [])
    .sort((a, b) => GROUPS.indexOf(groupOf(a)) - GROUPS.indexOf(groupOf(b)) || a.name.localeCompare(b.name, undefined, { numeric: true }));
  if (!machines.length) return null;
  const summary = GROUPS.flatMap((g) => {
    const n = machines.filter((m) => groupOf(m) === g).length;
    return n ? `${n} ${g}` : [];
  }).join(" · ");
  const label = `${machines.length} more sandboxes`;
  return (
    <div className="relative">
      <span aria-hidden className="absolute inset-x-5 -bottom-3 h-6 rounded-b-xl border border-t-0 border-line-2 bg-panel" />
      <span aria-hidden className="absolute inset-x-2.5 -bottom-1.5 h-6 rounded-b-xl border border-t-0 border-line-2 bg-panel" />
      <Card width={272} onClick={() => setAgentsView({ kind: "machines" })} label={`${label}: open Machines`}>
        <div className="px-3.5 pt-3 pb-2.5">
          <div className="flex items-center gap-2">
            <p data-title className="min-w-0 flex-1 truncate text-[13.5px] font-medium tracking-[-0.01em]">{label}</p>
            <CornerDownRight className="size-4 shrink-0 text-subtle" />
          </div>
          <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger
              openOnHover
              delay={250}
              closeDelay={180}
              render={
                <button
                  type="button"
                  data-nodrag
                  onClick={(e) => e.stopPropagation()}
                  aria-label={`List the ${machines.length} sandboxes with nothing on them`}
                  className="-mx-1 mt-1 flex w-[calc(100%+0.5rem)] rounded-md px-1 py-0.5 text-left text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.04] hover:text-fg data-popup-open:bg-fg/[0.06] data-popup-open:text-fg"
                />
              }
            >
              <span className="min-w-0 truncate tabular-nums">{summary}</span>
            </PopoverTrigger>
            <PopoverPopup side="right" align="start" sideOffset={10} aria-label="Sandboxes with nothing on them" onClick={(e) => e.stopPropagation()} className="w-[280px] flex-col p-1 text-[12.5px]">
              <p className="px-2 pt-1 pb-1.5 text-[11px] font-medium text-subtle">No project or bot on them</p>
              <ul className="max-h-[min(60vh,420px)] overflow-y-auto">
                {machines.map((m) => (
                  <li key={m.id}>
                    <button
                      type="button"
                      onClick={() => (setOpen(false), setAgentsView({ kind: "machines", machine: m.id }))}
                      className="flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors duration-100 hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06] focus-visible:outline-none"
                    >
                      <MachineIcon machine={m} tile className={`size-5 shrink-0 ${m.online ? "" : "opacity-45"}`} />
                      <span className="min-w-0 flex-1 truncate text-fg">{m.name}</span>
                      <span className="shrink-0 text-[11px] text-subtle">{machineState(m)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            </PopoverPopup>
          </Popover>
        </div>
      </Card>
    </div>
  );
}
