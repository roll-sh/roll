import { useState } from "react";
import { counterpart, formatMonthly, sizeChoices, sizeLabel } from "@/lib/sandbox-sizes";
import { formatRate, type SandboxOffer } from "@/lib/sandboxes-api";
import { Collapse } from "./animated-height";
import { Segmented, Switch } from "./ui";

/**
 * Which sandbox to rent: one good default, shown with what it has and what it costs (an hour while
 * it works, and a month if it never slept). "Change" opens the two choices there are: its power,
 * and whether it's dedicated (its own virtual machine, for Docker). Never "shared" or "VM".
 */
export function SandboxSizePicker({ sizes, value, onChange }: { sizes: readonly SandboxOffer[]; value: string | null; onChange: (name: string) => void }) {
  const [open, setOpen] = useState(false);
  const chosen = sizes.find((s) => s.name === value) ?? sizes[0];
  if (!chosen) return null;
  const { plain, dedicated } = sizeChoices(sizes);
  const isDedicated = chosen.tier === "vm";
  const mode = isDedicated ? dedicated : plain;
  const running = chosen.hourly.running.price_usd;
  const asleep = chosen.hourly.stopped.price_usd;
  return (
    <div className="rounded-lg border border-line bg-bg/60 p-3" role="group" aria-label="Size">
      <div className="flex items-center gap-2">
        <span className="min-w-0 truncate text-[13.5px] font-[560]">{sizeLabel(sizes, chosen)} sandbox</span>
        {isDedicated && <span className="shrink-0 rounded border border-line-2 px-1.5 text-[10.5px] text-muted">Dedicated</span>}
        {sizes.length > 1 && (
          <button type="button" aria-expanded={open} onClick={() => setOpen((o) => !o)} className="ml-auto shrink-0 text-[12px] text-muted transition-colors hover:text-fg">
            {open ? "Done" : "Change"}
          </button>
        )}
      </div>
      <div className="mt-2 flex flex-wrap gap-1.5 font-mono text-[11px] text-muted">
        <span className="rounded-md border border-line px-1.5">{chosen.cpu} vCPU</span>
        <span className="rounded-md border border-line px-1.5">{chosen.memory_gb} GB memory</span>
        <span className="rounded-md border border-line px-1.5">{chosen.disk_gb} GB disk</span>
      </div>
      {running > 0 ? (
        <>
          <p className="mt-3 flex items-baseline gap-1.5">
            <span className="font-mono text-[20px] font-medium tracking-[-0.02em]">{formatRate(running)}</span>
            <span className="text-[12.5px] text-muted">an hour while it works</span>
          </p>
          <p className="mt-0.5 text-[11.5px] leading-relaxed text-subtle" aria-label="Price">
            {formatMonthly(running)} a month if it never sleeps. It sleeps when its agents are idle:{" "}
            {asleep > 0 ? `then ${formatRate(asleep)} an hour for its disk.` : "then nothing."}
          </p>
        </>
      ) : (
        <p className="mt-3 text-[12.5px] text-muted" aria-label="Price">
          Free: this server doesn&apos;t charge for its sandboxes.
        </p>
      )}
      <Collapse open={open}>
        <div className="mt-3 space-y-3 border-t border-line pt-3">
          {mode.length > 1 && (
            <div className="space-y-1.5">
              <span className="text-[12px] font-medium text-muted">Power</span>
              <Segmented
                label="Power"
                value={chosen.name}
                onChange={onChange}
                className="grid w-full auto-cols-fr grid-flow-col"
                options={mode.map((c) => ({
                  value: c.size.name,
                  label: (
                    <span className="block py-0.5 leading-tight">
                      <span className="block">{c.label}</span>
                      <span className="block font-mono text-[10.5px] text-subtle">
                        {c.size.cpu} vCPU · {c.size.memory_gb} GB
                      </span>
                    </span>
                  ),
                }))}
              />
            </div>
          )}
          {plain.length > 0 && dedicated.length > 0 && (
            <label className="flex cursor-pointer items-start gap-2.5">
              <Switch
                size="sm"
                className="mt-0.5"
                checked={isDedicated}
                onCheckedChange={(on) => {
                  const next = counterpart(sizes, chosen, on);
                  if (next) onChange(next.name);
                }}
              />
              <span className="min-w-0">
                <span className="block text-[12.5px] font-medium">Dedicated sandbox</span>
                <span className="block text-[11.5px] leading-relaxed text-subtle">
                  A machine of its own instead of sharing one: Docker runs inside it as on any computer, and nothing else runs next to it.
                </span>
              </span>
            </label>
          )}
        </div>
      </Collapse>
    </div>
  );
}
