import { useReducedMotion } from "@roll/brand";
import { ArrowUpRight, ChevronDown } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { APPS_FREE_USD, ASLEEP_FREE_GB, SANDBOX_RATE } from "@/lib/marketing";
import { formatMonthly, HOURS_A_MONTH, WORK_HOURS_A_MONTH } from "@/lib/sandbox-sizes";
import { BOTS } from "../bots";
import { useInView, useSeen } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { CHANGES, CI, CI_COUNTED, SANDBOXES, SANDBOX_HOUR, usd } from "./rates";

const PRESETS = [["Asleep", 0], ["40 h a week", WORK_HOURS_A_MONTH], ["24/7", HOURS_A_MONTH]] as const;
const [ROLL_CI] = CI;
const GITHUB = CI.find((p) => p.name === "GitHub")!;
/** A GB of disk for a month: what sleep costs past the plan's free disk. */
const diskGb = formatMonthly(SANDBOX_RATE.stopped.price_usd / 8);

/** A month in eight seconds: whether the bot is awake now, for its share of it. */
function useAwake(share: number, moving: boolean) {
  const [awake, setAwake] = useState(share >= 0.5);
  useEffect(() => {
    if (share <= 0 || share >= 1 || !moving) return setAwake(share >= 0.5);
    const timer = setTimeout(() => setAwake(!awake), Math.max(1, (awake ? share : 1 - share) * 8) * 1000);
    return () => clearTimeout(timer);
  }, [share, moving, awake]);
  return awake;
}

function Row({ what, small, children }: { what: ReactNode; small: ReactNode; children: ReactNode }) {
  return (
    <div className="hn-row">
      <dt>{what}<small>{small}</small></dt>
      <dd className="tabular-nums">{children}</dd>
    </div>
  );
}

/** A month of the lamp shop as a till receipt, with a bot on it that's awake as long as you say. */
export function Price() {
  const section = useRef<HTMLElement>(null);
  const inView = useInView(section);
  const seen = useSeen(section);
  const reduced = useReducedMotion();
  const [hours, setHours] = useState(WORK_HOURS_A_MONTH);
  const awake = useAwake(hours / HOURS_A_MONTH, inView && !reduced);
  const bot = hours * SANDBOX_HOUR;
  const total = bot + ROLL_CI.month;
  const elsewhere = hours * SANDBOXES[0].hourly + GITHUB.month;

  return (
    <section ref={section} id="pricing" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <div className={`${WRAP} grid grid-cols-[minmax(0,1fr)] items-center gap-14 pt-20 pb-12 sm:pt-24 lg:grid-cols-[minmax(0,1fr)_25rem] lg:gap-24`}>
        <div>
          <h2 className={`${H2} max-w-xl`}>Pay while they work. Not while they sleep.</h2>
          <p className="mt-5 max-w-lg text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            How long is a bot awake for your shop?
          </p>
          <label className="mt-8 block max-w-xl">
            <span className="flex justify-between text-[14px] tabular-nums">
              <span>{hours} hours awake</span>
              <span className="text-muted">{HOURS_A_MONTH - hours} hours asleep</span>
            </span>
            <input
              type="range" min={0} max={HOURS_A_MONTH} value={hours} aria-label="Hours awake a month" aria-valuetext={`${hours} hours awake, ${HOURS_A_MONTH - hours} hours asleep`}
              onChange={(e) => setHours(e.currentTarget.valueAsNumber)} className="mt-1 block h-8 w-full cursor-pointer accent-accent"
            />
          </label>
          <div role="group" aria-label="Hours awake a month" className="mt-3 grid max-w-xl grid-cols-3 gap-2 text-[13px] font-medium">
            {PRESETS.map(([label, h]) => (
              <button
                key={h} type="button" aria-pressed={hours === h} onClick={() => setHours(h)}
                className={`h-11 rounded-lg border border-line-2 bg-panel text-muted transition-colors hover:text-fg aria-pressed:border-fg aria-pressed:bg-fg aria-pressed:text-bg ${FOCUS}`}
              >
                {label}
              </button>
            ))}
          </div>
          <p className="mt-10 text-[16px] text-muted sm:text-[18px]">
            The same month on E2B and GitHub: <b className="font-medium text-fg tabular-nums">{usd(elsewhere)}</b>
          </p>
          <p className="mt-2 max-w-lg text-[14px] text-pretty text-muted">
            Databases and AI models aren’t in this.{hours === HOURS_A_MONTH && " Awake all month needs Pro, $20 a month with $20 of usage included."}
          </p>
        </div>

        <div className="hn-till" data-in={seen || reduced || undefined}>
          <div aria-hidden className="hn-sitter">
            <BotAvatar
              owner="roll" handle={BOTS.rex.seed} avatar={{ kind: "generated", seed: BOTS.rex.seed, color: BOTS.rex.color }} size={130}
              className="size-full" state={awake ? "working" : "done"} activity={awake ? "editing" : null} asleep={!awake} paused={!inView}
            />
            {!awake && [0, 1, 2].map((z) => <span key={z} className="crew-z font-mono text-muted" style={{ "--z": z } as CSSProperties}>z</span>)}
          </div>
          <div className="hn-receipt">
            <p className="hn-receipt-top"><b>The lamp shop</b><span>one month</span></p>
            <dl>
              <Row what="A bot in its sandbox" small={`${hours} h at $${SANDBOX_HOUR.toFixed(4)}`}>{usd(bot)}</Row>
              <Row what="The bot asleep" small={`${HOURS_A_MONTH - hours} h`}>free</Row>
              <Row what={`Testing ${CHANGES} changes`} small={`${Math.round(CI_COUNTED.needed)} minutes each`}>{usd(ROLL_CI.month)}</Row>
              <Row what="The shop itself" small={`up to $${APPS_FREE_USD} a month`}>free</Row>
              <div className="hn-total">
                <dt>Total</dt>
                <dd className="tabular-nums"><output aria-label="Estimated monthly cost">{usd(total)}</output></dd>
              </div>
            </dl>
          </div>
        </div>
      </div>
      <Counted hours={hours} />
    </section>
  );
}

function Prices({ title, of }: { title: string; of: { name: string; url?: string; cost: string }[] }) {
  return (
    <div>
      <h3 className="text-[14px] font-medium">{title}</h3>
      <dl className="mt-3 text-[14px]">
        {of.map(({ name, url, cost }) => (
          <div key={name} className="flex items-baseline justify-between gap-4 border-t border-line py-2">
            <dt>
              {url ? <a href={url} target="_blank" rel="noreferrer" className={`inline-flex items-center gap-1 rounded-sm text-muted hover:text-fg ${FOCUS}`}>{name} <ArrowUpRight aria-hidden className="size-3.5" strokeWidth={1.5} /></a> : <b className="font-medium">{name}</b>}
            </dt>
            <dd className={`tabular-nums ${url ? "text-muted" : "font-medium"}`}>{cost}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** Everybody's price, and how it was counted: the whole of both comparisons, folded. */
function Counted({ hours }: { hours: number }) {
  return (
    <details className={`hn-counted ${WRAP}`}>
      <summary className={FOCUS}>Everybody’s price, and how we counted <ChevronDown aria-hidden className="size-4" strokeWidth={1.5} /></summary>
      <div className="grid gap-x-20 gap-y-10 pt-6 lg:grid-cols-2">
        <Prices
          title={`A sandbox, ${hours} hours`}
          of={[{ name: "roll", cost: usd(hours * SANDBOX_HOUR) }, ...SANDBOXES.map(({ name, url, hourly }) => ({ name, url, cost: usd(hours * hourly) }))]}
        />
        <Prices title={`Tests for ${CHANGES} changes`} of={CI.map(({ name, url, month }) => ({ name, url, cost: usd(month) }))} />
        <div className="space-y-2 text-[13px] leading-relaxed text-pretty text-muted">
          <p>2 shared vCPUs, 4 GB of memory and 8 GB of disk on roll, billed by the millisecond. USD list prices on Dec 31, 2026, before credits or plan fees. The others show compute only, before disk. Daytona and Modal sell a physical core, which is 2 vCPUs. CPU sharing and isolation vary.</p>
          <p>
            Free sleep covers this much disk: {ASLEEP_FREE_GB.map(({ plan, gb }) => `${gb.toLocaleString("en-US")} GB on ${plan}`).join(", ")}. Past that, a sleeping disk costs {diskGb} per GB a month.
          </p>
          <p>Running 24/7 requires Pro at $20 a month with $20 of usage included. There’s no bill for apps yet: every account has ${APPS_FREE_USD} of them a month for free. Databases and models are separate.</p>
        </div>
        <p className="text-[13px] leading-relaxed text-pretty text-muted">{CI_COUNTED.how}</p>
      </div>
    </details>
  );
}
