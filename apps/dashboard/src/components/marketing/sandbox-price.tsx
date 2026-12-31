import { ArrowUpRight } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState } from "react";
import { ASLEEP_FREE_GB, SANDBOX_RATE } from "@/lib/marketing";
import { formatMonthly, HOURS_A_MONTH, WORK_HOURS_A_MONTH } from "@/lib/sandbox-sizes";
import { BOTS } from "./bots";
import { Peek } from "./crew-sides";
import { useInView } from "./in-view";
import { H2, WRAP } from "./layout";
import { Halftone } from "./halftone";

// Published compute rates, 22 Dec 2026. A competitor's disk may cost extra.
const OTHERS = [
  { name: "E2B", hourly: (0.000028 + 0.000018) * 3600, url: "https://e2b.dev/pricing" },
  { name: "Daytona", hourly: 2 * 0.0504 + 4 * 0.0162, url: "https://www.daytona.io/pricing" },
];
const running = SANDBOX_RATE.running.price_usd;
/** A GB of disk for a month: what sleep costs past the plan's free disk. */
const diskGb = formatMonthly(SANDBOX_RATE.stopped.price_usd / 8);
const usd = (price: number) => `$${price.toFixed(2)}`;
/** A month that runs for `hours` and sleeps the rest, which is free: its 8 GB is within every plan's. */
const month = (hours: number) => hours * running;

const PRESETS = [["Asleep", 0], ["40 h a week", WORK_HOURS_A_MONTH], ["24/7", HOURS_A_MONTH]] as const;

/** A month in eight seconds: whether the sandbox is running now, for its share of it. */
function useAwake(share: number, moving: boolean) {
  const [awake, setAwake] = useState(share >= 0.5);
  useEffect(() => {
    if (share <= 0 || share >= 1 || !moving) return setAwake(share >= 0.5);
    const timer = setTimeout(() => setAwake(!awake), Math.max(1, (awake ? share : 1 - share) * 8) * 1000);
    return () => clearTimeout(timer);
  }, [share, moving, awake]);
  return awake;
}

export function SandboxPrice() {
  const section = useRef<HTMLElement>(null);
  const inView = useInView(section);
  const reduced = useReducedMotion();
  const [hours, setHours] = useState(WORK_HOURS_A_MONTH);
  const asleep = HOURS_A_MONTH - hours;
  const awake = useAwake(hours / HOURS_A_MONTH, inView && !reduced);
  const price = month(hours);
  const comparison = [
    { name: "roll", amount: price, url: null },
    ...OTHERS.map(({ name, hourly, url }) => ({ name, amount: hourly * hours, url })),
  ];
  // Asleep all month, every price is 0: the bars are empty.
  const highest = Math.max(...comparison.map((r) => r.amount)) || 1;

  return (
    <section ref={section} id="pricing" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <Peek bot={BOTS.rex} side="left" activity="editing" asleep={!awake} className="bottom-0" />
      <div className={`${WRAP} grid grid-cols-[minmax(0,1fr)] items-center gap-10 py-20 sm:py-28 lg:grid-cols-2 lg:gap-20`}>
        <div>
          <h2 className={`${H2} max-w-lg`}>Stop paying for idle compute.</h2>
          <p className="mt-5 max-w-lg text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            A sandbox costs ${running.toFixed(4)} per hour while it runs, billed by the millisecond.
            When it sleeps, it’s free.
          </p>
          <div className="mt-10 flex items-baseline gap-3">
            <output className="text-6xl font-semibold tracking-[-0.05em] tabular-nums sm:text-7xl" aria-label="Estimated monthly cost">{usd(price)}</output>
            <span className="text-[16px] text-muted">/ month on roll</span>
          </div>
          <label className="mt-7 block">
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
              className="mt-1 block h-7 w-full cursor-pointer accent-accent"
            />
          </label>
          <div role="group" aria-label="Hours running per month" className="mt-3 grid grid-cols-3 gap-2 text-[13px] font-medium">
            {PRESETS.map(([label, h]) => (
              <button
                key={h}
                type="button"
                aria-pressed={hours === h}
                onClick={() => setHours(h)}
                className="h-10 rounded-lg border border-line-2 bg-panel text-muted transition-colors hover:text-fg aria-pressed:border-fg aria-pressed:bg-fg aria-pressed:text-bg"
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        <div className="rounded-2xl border border-line bg-panel p-5 sm:p-9">
          <h3 className="text-[18px] font-medium tracking-tight">Monthly sandbox cost</h3>
          <p className="mt-1 text-[13px] text-muted">2 shared vCPUs · 4 GB memory · 8 GB disk on roll</p>
          <dl className="my-8 space-y-6">
            {comparison.map(({ name, amount, url }) => (
              <div key={name} className="grid grid-cols-[1fr_auto] items-center gap-y-2.5 text-[14px]">
                <dt className="font-medium">
                  {url ? (
                    <a href={url} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-muted hover:text-fg">
                      {name} <ArrowUpRight aria-hidden className="size-3.5" strokeWidth={1.5} />
                    </a>
                  ) : "roll"}
                </dt>
                <dd className="font-mono">{usd(amount)}</dd>
                <div aria-hidden className="col-span-2 h-6 overflow-hidden rounded-md bg-fg/[0.05]">
                  <div
                    className={`h-full overflow-hidden rounded-sm motion-safe:transition-[width] motion-safe:duration-200 ${url ? "text-muted" : "bg-accent/20 text-accent"}`}
                    style={{ width: `${100 * amount / highest}%` }}
                  >
                    <Halftone level={url ? 25 : 75} />
                  </div>
                </div>
              </div>
            ))}
          </dl>
          <div className="space-y-2 border-t border-line pt-5 text-[12.5px] leading-relaxed text-muted">
            <p>USD list prices on Dec 22, 2026, before credits or plan fees. E2B and Daytona show compute only, before disk. CPU sharing and isolation vary.</p>
            <p>
              Free sleep covers this much disk: {ASLEEP_FREE_GB.map(({ plan, gb }) => `${gb.toLocaleString("en-US")} GB on ${plan}`).join(", ")}. Past that, a sleeping disk costs {diskGb} per GB a month.
            </p>
            <p>Running 24/7 requires Pro at $20 a month with $20 of usage included. Apps, databases and models are separate.</p>
          </div>
        </div>
      </div>
    </section>
  );
}
