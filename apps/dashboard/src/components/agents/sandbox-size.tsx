import { useId, type ReactNode } from "react";
import { counterpart, formatMonthly, sizeRows } from "@/lib/sandbox-sizes";
import { formatRate, type SandboxOffer } from "@/lib/sandboxes-api";
import { Switch } from "./ui";

/**
 * Which sandbox to rent: one card a power (Standard, Large, X-large), each with what it has and
 * its price an hour, the first picked; under them one switch, Dedicated sandbox (its own virtual
 * machine, for Docker), which keeps the power. Never "shared" or "VM". `aside` sits on the
 * heading's right (how many are in use).
 */
export function SandboxSizePicker({ sizes, value, onChange, aside }: { sizes: readonly SandboxOffer[]; value: string | null; onChange: (name: string) => void; aside?: ReactNode }) {
  const heading = useId();
  const chosen = sizes.find((s) => s.name === value) ?? sizes[0];
  if (!chosen) return null;
  const rows = sizeRows(sizes);
  const dedicated = chosen.tier === "vm";
  const both = rows.some((r) => r.plain) && rows.some((r) => r.dedicated);
  return (
    <div className="space-y-2">
      <div className="flex items-baseline justify-between gap-2">
        <span id={heading} className="text-[12px] font-[510] text-muted">
          Size
        </span>
        {aside}
      </div>
      <div role="radiogroup" aria-labelledby={heading} className="grid grid-cols-[repeat(auto-fit,minmax(9rem,1fr))] gap-2">
        {rows.map((r) => {
          const size = dedicated ? r.dedicated : r.plain;
          const shape = size ?? r.plain ?? r.dedicated!;
          const on = size?.name === chosen.name;
          const running = size?.hourly.running.price_usd ?? 0;
          return (
            <button
              key={r.label}
              type="button"
              role="radio"
              aria-checked={on}
              disabled={!size}
              onClick={() => size && onChange(size.name)}
              className={`group relative flex min-w-0 flex-col items-start gap-0.5 rounded-xl border px-3 pt-2.5 pb-2.5 text-left transition-[border-color,background-color,box-shadow,scale] duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 active:scale-[0.985] disabled:cursor-not-allowed disabled:opacity-45 disabled:active:scale-100 motion-reduce:transition-none ${
                on ? "border-accent/70 bg-accent/[0.07] shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-accent)_14%,transparent)]" : "border-line-2 bg-fg/[0.02] hover:border-fg/20 hover:bg-fg/[0.04]"
              }`}
            >
              <span
                aria-hidden
                className={`absolute top-2.5 right-2.5 grid size-3.5 place-items-center rounded-full border transition-colors duration-150 ${on ? "border-accent bg-accent" : "border-line-2 group-hover:border-fg/30"}`}
              >
                <span className={`size-1.5 rounded-full bg-white transition-transform duration-150 ${on ? "scale-100" : "scale-0"}`} />
              </span>
              <span className="text-[13px] font-[560] tracking-[-0.01em]">{r.label}</span>
              <span className="font-mono text-[11px] text-subtle">
                {shape.cpu} vCPU · {shape.memory_gb} GB
              </span>
              <span key={size?.name ?? "none"} className={`fade-in mt-1.5 font-mono text-[12px] ${on ? "text-fg" : "text-muted"}`}>
                {!size ? "Not dedicated" : running > 0 ? `${formatRate(running)}/h` : "Free"}
              </span>
            </button>
          );
        })}
      </div>
      {both && (
        <label className="flex cursor-pointer items-center gap-3 rounded-xl border border-line-2 bg-fg/[0.02] px-3 py-2.5 transition-colors duration-150 hover:bg-fg/[0.04]">
          <span className="min-w-0 flex-1">
            <span className="block text-[13px] font-[510]">Dedicated sandbox</span>
            <span className="block text-[11.5px] leading-snug text-subtle">A machine of its own: Docker runs inside, and nothing else runs next to it.</span>
          </span>
          <Switch
            checked={dedicated}
            onCheckedChange={(next) => {
              const to = counterpart(sizes, chosen, next);
              if (to) onChange(to.name);
            }}
          />
        </label>
      )}
    </div>
  );
}

/**
 * What the chosen sandbox costs, with the button that rents it: an hour while it works, a month if
 * it never slept, and asleep: free up to the plan's disk (`freeGb`), else only its disk.
 * `aria-label="Price"` holds the sentence.
 */
export function SandboxCheckout({ size, freeGb, children }: { size: SandboxOffer; freeGb?: number | null; children: ReactNode }) {
  const running = size.hourly.running.price_usd;
  const asleep = size.hourly.stopped.price_usd;
  return (
    <div className="flex items-center gap-3 rounded-xl border border-line-2 bg-panel-2 py-2.5 pr-2.5 pl-3.5 inset-shadow-highlight">
      <div className="min-w-0 flex-1" aria-label="Price">
        {running > 0 ? (
          <>
            <p key={size.name} className="fade-in flex items-baseline gap-1.5">
              <span className="font-mono text-[17px] font-medium tracking-[-0.02em]">{formatRate(running)}</span>
              <span className="text-[12px] text-muted">an hour while it works</span>
            </p>
            <p className="text-[11.5px] text-pretty text-subtle">
              {formatMonthly(running)} a month if it never sleeps · asleep {asleep > 0 && !freeGb ? `${formatRate(asleep)} an hour` : "free"}
              {asleep > 0 && freeGb ? `, up to ${freeGb.toLocaleString("en-US")} GB of disk on your plan` : ""}
            </p>
          </>
        ) : (
          <p className="text-[12.5px] text-muted">Free: this server doesn&apos;t charge for its sandboxes.</p>
        )}
      </div>
      {children}
    </div>
  );
}
