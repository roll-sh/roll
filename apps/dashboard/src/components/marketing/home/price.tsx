import { useReducedMotion } from "@roll/brand";
import { ChevronDown } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import { APPS_FREE_USD, ASLEEP_FREE_GB, SANDBOX_RATE } from "@/lib/marketing";
import { formatMonthly, HOURS_A_MONTH, WORK_HOURS_A_MONTH } from "@/lib/sandbox-sizes";
import { BOTS } from "../bots";
import { useInView, useSeen } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { OTHER_SANDBOXES, timesOurs } from "../other-sandboxes";

const PRESETS = [["Asleep", 0], ["40 h a week", WORK_HOURS_A_MONTH], ["24/7", HOURS_A_MONTH]] as const;
const SANDBOX_HOUR = SANDBOX_RATE.running.price_usd;
const [E2B, , MODAL] = OTHER_SANDBOXES;
const usd = (n: number) => `$${n.toFixed(2)}`;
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

  return (
    <section ref={section} id="pricing" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <div className={`${WRAP} grid grid-cols-[minmax(0,1fr)] items-center gap-14 pt-20 pb-12 sm:pt-24 lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)] lg:gap-20`}>
        <div>
          <h2 className={`${H2} max-w-xl`}>Pay while they work. Not while they sleep.</h2>
          <p className="mt-5 max-w-lg text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
            How long is a bot awake for your shop?
          </p>
          <label className="mt-8 block">
            <span className="flex justify-between text-[14px] tabular-nums">
              <span>{hours} hours awake</span>
              <span className="text-muted">{HOURS_A_MONTH - hours} hours asleep</span>
            </span>
            <input
              type="range" min={0} max={HOURS_A_MONTH} value={hours} aria-label="Hours awake a month" aria-valuetext={`${hours} hours awake, ${HOURS_A_MONTH - hours} hours asleep`}
              onChange={(e) => setHours(e.currentTarget.valueAsNumber)} className="mt-1 block h-8 w-full cursor-pointer accent-accent"
            />
          </label>
          <div role="group" aria-label="Hours awake a month" className="mt-3 grid grid-cols-3 gap-2 text-[13px] font-medium">
            {PRESETS.map(([label, h]) => (
              <button
                key={h} type="button" aria-pressed={hours === h} onClick={() => setHours(h)}
                className={`h-11 rounded-lg border border-line-2 bg-panel text-muted transition-colors hover:text-fg aria-pressed:border-fg aria-pressed:bg-fg aria-pressed:text-bg ${FOCUS}`}
              >
                {label}
              </button>
            ))}
          </div>
          <p className="mt-10 max-w-lg text-[16px] text-pretty sm:text-[18px]">
            E2B and Daytona charge {timesOurs(E2B.hourly)} times as much for the same size. Modal charges {timesOurs(MODAL.hourly)} times as much.
          </p>
          <p className="mt-3 max-w-lg text-[14px] text-pretty text-muted">
            <Link href="/pricing" className={`rounded-sm text-fg underline underline-offset-4 ${FOCUS}`}>See every price</Link>. Databases and AI models aren’t in this.{hours === HOURS_A_MONTH && " Awake all month needs Pro, $20 a month with $20 of usage included."}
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
              <Row what="A bot in its sandbox" small={`2 vCPU, 4 GB RAM, awake ${hours} hours`}>{usd(bot)}</Row>
              <Row what="The bot asleep" small={`${HOURS_A_MONTH - hours} hours`}>free</Row>
              <Row what="The shop itself" small={`up to $${APPS_FREE_USD} a month`}>free</Row>
              <div className="hn-total">
                <dt>Total</dt>
                <dd className="tabular-nums"><output aria-label="Estimated monthly cost">{usd(bot)}</output></dd>
              </div>
            </dl>
          </div>
        </div>
      </div>
      <Counted />
    </section>
  );
}

/** How the prices were counted, folded. */
function Counted() {
  return (
    <details className={`hn-counted ${WRAP}`}>
      <summary className={FOCUS}>How we counted <ChevronDown aria-hidden className="size-4" strokeWidth={1.5} /></summary>
      <div className="max-w-3xl space-y-2 pt-4 text-[13px] leading-relaxed text-pretty text-muted">
        <p>
          2 shared vCPUs, 4 GB of memory and 8 GB of disk on roll, billed by the millisecond. Compared with the list prices of{" "}
          {OTHER_SANDBOXES.map(({ name, url }, i) => (
            <span key={name}>
              {i > 0 && (i === OTHER_SANDBOXES.length - 1 ? " and " : ", ")}
              <a href={url} target="_blank" rel="noreferrer" className={`rounded-sm underline underline-offset-2 hover:text-fg ${FOCUS}`}>{name}</a>
            </span>
          ))}{" "}
          on Dec 31, 2026, before credits or plan fees, and theirs before disk. Daytona and Modal sell a physical core, which is 2 vCPUs. CPU sharing and isolation vary.
        </p>
        <p>
          Free sleep covers this much disk: {ASLEEP_FREE_GB.map(({ plan, gb }) => `${gb.toLocaleString("en-US")} GB on ${plan}`).join(", ")}. Past that, a sleeping disk costs {diskGb} per GB a month.
        </p>
        <p>Running 24/7 requires Pro at $20 a month with $20 of usage included. There’s no bill for apps yet: every account has ${APPS_FREE_USD} of them a month for free. Databases and models are separate.</p>
      </div>
    </details>
  );
}
