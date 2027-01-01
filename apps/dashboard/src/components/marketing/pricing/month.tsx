import { useReducedMotion } from "@roll/brand";
import { Minus, Plus } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { CI_OPEN, FREE_SANDBOX_HOURS } from "@/lib/plans";
import { bills, cents, count, SIZES, VISIT_MB, webHours, type Bill, type Month, type SizeId } from "@/lib/pricing";
import { HOURS_A_MONTH, WORK_HOURS_A_MONTH } from "@/lib/sandbox-sizes";
import { useInView } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Scale } from "./scale";

const START: Month = { bots: 3, hours: WORK_HOURS_A_MONTH, size: "standard", visits: 10_000, ci: 3_000 };
const STEPS = {
  bots: [0, 1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 25, 50, 100, 150, 250, 500, 750],
  visits: [0, 1_000, 3_000, 10_000, 30_000, 100_000, 300_000, 1_000_000],
  ci: [0, 1_000, 2_000, 3_000, 5_000, 10_000, 20_000, 50_000, 100_000, 200_000],
};
const HOURS = [["20 hours", FREE_SANDBOX_HOURS], ["A work week", WORK_HOURS_A_MONTH], ["Day and night", HOURS_A_MONTH]] as const;

/** A number to type, or to change a step at a time. */
function Amount({ label, unit, value, steps, set }: { label: string; unit: string; value: number; steps: readonly number[]; set: (n: number) => void }) {
  const id = useId();
  const most = steps[steps.length - 1];
  const button = `ps-step ${FOCUS}`;
  return (
    <div className="ps-amount">
      <label htmlFor={id}>{label}</label>
      <div>
        <button type="button" aria-label={`Fewer: ${label}`} disabled={value <= 0} onClick={() => set(steps.findLast((s) => s < value) ?? 0)} className={button}><Minus aria-hidden className="size-4" strokeWidth={1.5} /></button>
        <input id={id} inputMode="numeric" value={count(value)} onChange={(e) => set(Math.min(most, Number(e.currentTarget.value.replace(/\D/g, ""))))} className={FOCUS} style={{ width: `${Math.max(2, count(value).length) + 0.6}ch` }} />
        <button type="button" aria-label={`More: ${label}`} disabled={value >= most} onClick={() => set(steps.find((s) => s > value) ?? most)} className={button}><Plus aria-hidden className="size-4" strokeWidth={1.5} /></button>
        <span>{unit}</span>
      </div>
    </div>
  );
}

function Pick<T extends string | number>({ label, of, value, set }: { label: string; of: readonly (readonly [string, T])[]; value: T; set: (v: T) => void }) {
  return (
    <div role="group" aria-label={label} className="ps-pick">
      {of.map(([name, v]) => <button key={name} type="button" aria-pressed={v === value} onClick={() => set(v)} className={FOCUS}>{name}</button>)}
    </div>
  );
}

/** Counts on while `moving`, for who's awake when: each thing is awake for its own share of the time. */
function useClock(moving: boolean) {
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!moving) return;
    const timer = setInterval(() => setTick((t) => t + 1), 1_500);
    return () => clearInterval(timer);
  }, [moving]);
  return (i: number, share: number) => (i * 0.382 + tick * 0.09) % 1 < share;
}

/** What the month uses, a line each; nothing for what isn't on the scale. */
function lines(m: Month, { uses, plan }: Bill): [what: string, small: string, usd: string][] {
  const s = SIZES.find((x) => x.id === m.size)!;
  const up = Math.round(webHours(m.visits));
  return [
    ...(m.bots ? [[m.bots === 1 ? "One bot at work" : `${count(m.bots)} bots at work`, `${s.vcpus} vCPUs and ${s.memory} GB, ${m.hours} hours each`, cents(uses.sandboxes)] as [string, string, string]] : []),
    ...(m.bots && m.hours < HOURS_A_MONTH ? [[m.bots === 1 ? "The bot asleep" : "The bots asleep", `${HOURS_A_MONTH - m.hours} hours each`, uses.asleep ? cents(uses.asleep) : "free"] as [string, string, string]] : []),
    ...(m.visits ? [["The website", `awake for ${up} of ${HOURS_A_MONTH} hours`, cents(uses.web)] as [string, string, string], ["What it sends", `${count((m.visits * VISIT_MB) / 1_000)} GB`, cents(uses.sent)] as [string, string, string]] : []),
    ...(m.ci ? [["CI", m.ci <= plan.ciMinutes ? "within the plan’s free minutes" : `${count(m.ci - plan.ciMinutes)} minutes past the free ones`, uses.ci ? cents(uses.ci) : "free"] as [string, string, string]] : []),
  ];
}

/** A month put together on a shop's scale: what it costs, and on which plan. */
export function YourMonth() {
  const section = useRef<HTMLElement>(null);
  const inView = useInView(section);
  const reduced = useReducedMotion();
  const up = useClock(inView && !reduced);
  const [m, setM] = useState(START);
  const change = (part: Partial<Month>) => setM((was) => ({ ...was, ...part }));
  const { all, best } = bills(m);
  // More than any plan has: the largest one's bill, which the words beside it take back.
  const shown = best ?? all[all.length - 1];
  const { plan, uses, over } = shown;
  const same = all.find((b) => b !== shown && !b.no && cents(b.usd) === cents(shown.usd));

  return (
    <section ref={section} id="month" className="relative mt-20 scroll-mt-16 overflow-hidden border-t border-line sm:mt-28">
      <div className={`${WRAP} ps-month`}>
        <div className="ps-put">
          <h2 className={H2}>Put your month on the scale.</h2>
          <div className="lg:mt-9">
            <Amount label="Bots, each in a sandbox" unit={m.bots === 1 ? "bot" : "bots"} value={m.bots} steps={STEPS.bots} set={(bots) => change({ bots })} />
            <div inert={!m.bots} className="ps-more-of">
              <Pick label="Hours each bot is awake a month" of={HOURS} value={m.hours} set={(hours) => change({ hours })} />
              <Pick label="Size of the sandboxes" of={SIZES.map((s) => [s.name, s.id] as const)} value={m.size} set={(size: SizeId) => change({ size })} />
            </div>
            <Amount label="Visits to your website" unit="a month" value={m.visits} steps={STEPS.visits} set={(visits) => change({ visits })} />
            <Amount label={CI_OPEN ? "CI minutes" : "CI minutes, not open to everyone yet"} unit="a month" value={m.ci} steps={STEPS.ci} set={(ci) => change({ ci })} />
          </div>
        </div>

        <Scale month={m} usd={shown.usd} used={uses.all} awake={(i) => up(i, m.hours / HOURS_A_MONTH)} web={up(1, webHours(m.visits) / HOURS_A_MONTH)} />

        <div className="ps-bill">
          <output className="ps-due" aria-live="polite">
            <b>{best ? cents(shown.usd) : "Write to us"}</b>
            <span>{best ? `a month on ${plan.name}` : "This is more than Scale has."}</span>
          </output>
          <table>
            <caption className="sr-only">What it uses, at list price</caption>
            <tbody>
              {lines(m, shown).map(([what, small, usd]) => (
                <tr key={what}><th scope="row">{what}<small>{small}</small></th><td>{usd}</td></tr>
              ))}
              <tr className="ps-sum"><th scope="row">What you use</th><td>{cents(uses.all)}</td></tr>
            </tbody>
          </table>
          {best && (
            <p className="ps-why">
              {!plan.usd
                ? "All of it fits in Free."
                : over
                  ? `The plan’s $${count(plan.usd)} pays for the first $${count(plan.usd)} of it. The other ${cents(over)} comes on top.${over > plan.cap ? ` That’s past the $${count(plan.cap)} spend cap you start with, so you’d raise it first.` : ""}${same ? ` ${same.plan.name} costs the same and has less in it.` : ""}`
                  : `The plan’s $${count(plan.usd)} pays for all of it, with ${cents(plan.usd - uses.all)} left to use.`}
            </p>
          )}
          <table className="ps-others">
            <caption>The same month on each plan</caption>
            <tbody>
              {all.map((b) => (
                <tr key={b.plan.id} data-best={b === best || undefined}>
                  <th scope="row">{b.plan.name}</th>
                  <td>{b.no ? <span>{b.plan.usd ? "up to" : "only"} {b.no.charAt(0).toLowerCase() + b.no.slice(1)}</span> : cents(b.usd)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p className="ps-note">
          At list prices, with every bot awake at the same time. The website is an app with half a vCPU and 512 MB that sends {VISIT_MB} MB a visit, with its visits spread over the whole month. That’s as much as they can cost: visitors who come at the same time keep it awake for less.
        </p>
      </div>
    </section>
  );
}
