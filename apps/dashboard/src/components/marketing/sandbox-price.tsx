import { ArrowUpRight, X } from "lucide-react";
import { useId, useRef, useState, type ReactNode } from "react";
import { SANDBOX_RATE } from "@/lib/marketing";
import { formatMonthly, HOURS_A_MONTH, WORK_HOURS_A_MONTH } from "@/lib/sandbox-sizes";
import { FOCUS } from "./nav-panels";

// Published compute rates, 22 Dec 2026. A competitor's disk may cost extra.
const OTHERS = [
  { name: "E2B", hourly: (0.000028 + 0.000018) * 3600, url: "https://e2b.dev/pricing" },
  { name: "Daytona", hourly: 2 * 0.0504 + 4 * 0.0162, url: "https://www.daytona.io/pricing" },
];
const running = SANDBOX_RATE.running.price_usd;
const sleeping = SANDBOX_RATE.stopped.price_usd;
const usd = (price: number) => `$${price.toFixed(2)}`;
/** A month that runs for `hours` and sleeps the rest. */
const month = (hours: number) => hours * running + (HOURS_A_MONTH - hours) * sleeping;

/** What one sandbox costs for a whole month, here and elsewhere, as one line of numbers. */
export function PriceRow({ className = "" }: { className?: string }) {
  return (
    <div className={className}>
      <h2 className="text-[15px] font-medium sm:text-[17px]">2 vCPU, 4 GB memory sandbox, running 24/7</h2>
      <dl className="mx-auto mt-7 grid max-w-3xl grid-cols-3 divide-x divide-line">
        {[{ name: "roll", hourly: running }, ...OTHERS].map(({ name, hourly }, i) => (
          <div key={name} className="flex flex-col-reverse gap-1 px-2">
            <dt className="text-[13px] text-muted sm:text-[14px]">{name}</dt>
            <dd className={`text-[1.6rem] leading-none font-semibold tracking-[-0.05em] tabular-nums sm:text-[2.75rem] ${i ? "text-subtle" : ""}`}>
              {usd(hourly * HOURS_A_MONTH)}
            </dd>
          </div>
        ))}
      </dl>
      <p className="mt-6 text-[14px] text-balance sm:text-[15px]">At 40 hours a week, you pay {usd(month(WORK_HOURS_A_MONTH))} on roll. It sleeps the rest of the time.</p>
      <p className="mt-3 mx-auto max-w-xl text-[13px] text-balance text-muted">
        List prices on Dec 22, 2026. roll’s vCPUs are shared and 8 GB of disk is included. E2B and Daytona are before disk.
        Running 24/7 takes roll’s Pro plan: $20 a month, with $20 of usage included.
      </p>
    </div>
  );
}

/** A button that opens the monthly calculator. */
export function SandboxPrice({ onOpenChange, className, children }: { onOpenChange: (open: boolean) => void; className: string; children: ReactNode }) {
  const box = useRef<HTMLDialogElement>(null);
  const title = useId();
  const [hours, setHours] = useState(HOURS_A_MONTH);
  const asleep = HOURS_A_MONTH - hours;
  const price = month(hours);
  const highest = Math.max(price, ...OTHERS.map((r) => r.hourly * hours));

  return (
    <>
      <button
        type="button"
        aria-haspopup="dialog"
        onClick={() => {
          box.current?.showModal();
          onOpenChange(true);
        }}
        className={className}
      >
        {children}
      </button>
      <dialog
        ref={box}
        aria-labelledby={title}
        className="pop pop-in m-auto max-h-[90svh] w-[min(28rem,calc(100%-1.5rem))] overflow-auto rounded-2xl p-0 text-left text-fg backdrop:bg-bg/70"
        onClose={() => onOpenChange(false)}
        onClick={(event) => {
          if (event.target === event.currentTarget) box.current?.close();
        }}
      >
        <div className="p-5 sm:p-6">
          <div className="flex items-center justify-between gap-2">
            <h2 id={title} className="text-[17px] font-semibold tracking-[-0.03em]">Monthly sandbox cost</h2>
            <button type="button" className={`-mr-1 grid size-8 place-items-center rounded-lg text-muted hover:bg-fg/[0.06] hover:text-fg ${FOCUS}`} aria-label="Close prices" onClick={() => box.current?.close()}>
              <X strokeWidth={1.5} className="size-4" />
            </button>
          </div>
          <p className="text-[13px] text-muted">2 shared vCPUs · 4 GB memory · 8 GB disk</p>
          <div className="mt-5 flex items-baseline gap-2">
            <output className="font-mono text-4xl font-medium tracking-[-0.06em]" aria-label="Estimated monthly cost">{usd(price)}</output>
            <span className="text-sm text-muted">/ month on roll</span>
          </div>
          <p className="mt-1 text-[13px] text-muted">${running.toFixed(4)}/hour running · {formatMonthly(sleeping)}/month asleep</p>
          <label className="mt-5 block">
            <span className="flex justify-between font-mono text-[12px]">
              <span>{hours}h running</span>
              <span className="text-muted">{asleep}h asleep</span>
            </span>
            <input
              type="range"
              min={0}
              max={HOURS_A_MONTH}
              value={hours}
              aria-label="Hours running per month"
              aria-valuetext={`${hours} hours running, ${asleep} hours asleep`}
              onChange={(e) => setHours(e.currentTarget.valueAsNumber)}
              className={`mt-1 block h-6 w-full cursor-pointer accent-accent ${FOCUS}`}
            />
          </label>
          <div role="group" aria-label="Hours running per month" className="mt-2 grid grid-cols-3 gap-1.5 text-[12px] font-medium">
            {([["Asleep", 0], ["40 h a week", WORK_HOURS_A_MONTH], ["24/7", HOURS_A_MONTH]] as const).map(([label, h]) => (
              <button
                key={h}
                type="button"
                aria-pressed={hours === h}
                onClick={() => setHours(h)}
                className={`h-8 rounded-md border border-line-2 text-muted hover:text-fg aria-pressed:border-fg aria-pressed:bg-fg aria-pressed:text-bg ${FOCUS}`}
              >
                {label}
              </button>
            ))}
          </div>
          <dl className="my-5 space-y-3">
            {[{ name: "roll", hourly: running, url: null }, ...OTHERS].map(({ name, hourly, url }) => {
              const amount = url ? hours * hourly : price;
              return (
                <div key={name} className="grid grid-cols-[1fr_auto] items-center gap-y-1.5 text-[13px]">
                  <dt className="font-medium">
                    {url ? (
                      <a href={url} target="_blank" rel="noreferrer" className={`inline-flex items-center gap-1 rounded-sm text-muted hover:text-fg ${FOCUS}`}>
                        {name} <ArrowUpRight aria-hidden className="size-3.5" />
                      </a>
                    ) : "roll"}
                  </dt>
                  <dd className="font-mono">{usd(amount)}</dd>
                  <div aria-hidden className="col-span-2 h-1.5 overflow-hidden rounded-full bg-fg/[0.06]">
                    <div className={`h-full rounded-full ${url ? "bg-subtle" : "bg-accent"}`} style={{ width: `${100 * amount / highest}%` }} />
                  </div>
                </div>
              );
            })}
          </dl>
          <div className="space-y-2 border-t border-line-2 pt-4 text-[12px] leading-relaxed text-muted">
            <p>One sandbox for {HOURS_A_MONTH} hours. roll bills by the millisecond and charges only for disk while asleep. Apps, databases and model usage are separate.</p>
            <p>USD list prices on Dec 22, 2026, before credits, discounts or plan fees. E2B and Daytona show 2 vCPUs and 4 GiB of memory only. CPU sharing, isolation and disk allowances vary.</p>
          </div>
        </div>
      </dialog>
    </>
  );
}
