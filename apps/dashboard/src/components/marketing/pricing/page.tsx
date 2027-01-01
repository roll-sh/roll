import { PLAN } from "@/lib/plans";
import { money, QUESTIONS, TODAY } from "@/lib/pricing";
import { Link } from "@/components/link";
import { AgentSetup } from "../agent-setup";
import { H2, WRAP } from "../layout";
import { MAIN, QUIET } from "../plain/kit";
import { Cap } from "./cap";
import { YourMonth } from "./month";
import { Plans } from "./plans";
import { Prices } from "./prices";
import "./pricing.css";

function Start() {
  return (
    <div className="flex flex-wrap gap-2.5">
      <Link href="/dashboard" className={MAIN}>Start for free</Link>
      <AgentSetup className={`${QUIET} gap-0! pr-4! pl-2.5!`} />
    </div>
  );
}

/** What roll costs: the plans, a month on a scale, every price, the spend cap and what people ask. All of its words and numbers are lib/pricing.ts. */
export function PricingPage() {
  return (
    <div className="ps-page">
      <section className={`${WRAP} pt-10 sm:pt-16`}>
        <div className="grid items-end gap-x-16 gap-y-8 lg:grid-cols-[minmax(0,1fr)_26rem]">
          <div>
            <h1 className="max-w-[14ch] text-[clamp(2.75rem,11vw,5.25rem)] leading-[0.98] font-semibold tracking-[-0.055em]">Your plan’s price is yours to spend.</h1>
            <p className="mt-6 max-w-[38rem] text-[17px] leading-relaxed text-pretty text-muted sm:text-[19px]">
              Start for free. Pro is {money(PLAN.pro.usd)} a month, and the first {money(PLAN.pro.usd)} of what you use is paid with it. You pay while things run, and very little while they sleep.
            </p>
          </div>
          <div className="lg:pb-1.5">
            <Start />
            {TODAY && <p className="mt-5 text-[14px] leading-relaxed text-pretty text-muted">{TODAY}</p>}
          </div>
        </div>
        <Plans />
      </section>
      <YourMonth />
      <Prices />
      <Cap />
      <section id="questions" className="scroll-mt-16 border-t border-line">
        <div className={`${WRAP} grid gap-x-16 gap-y-10 py-20 sm:py-28 lg:grid-cols-[minmax(0,24rem)_minmax(0,1fr)]`}>
          <div className="lg:sticky lg:top-24 lg:self-start">
            <h2 className={H2}>Before you pay.</h2>
            <p className="mt-5 mb-8 text-[16px] leading-relaxed text-pretty text-muted">
              The long version is in the <Link href="/legal/terms#paying" className="text-fg underline underline-offset-4">terms</Link>.
            </p>
            <Start />
          </div>
          <div className="ps-asked">
            {QUESTIONS.map(({ q, a }) => (
              <div key={q}>
                <h3>{q}</h3>
                <p>{a}</p>
              </div>
            ))}
          </div>
        </div>
      </section>
    </div>
  );
}
