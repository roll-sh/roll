import { QUESTIONS, WHAT_IS_ROLL } from "@/lib/questions";
import { H2, WRAP } from "../layout";

/** What roll is, and what people ask about it, all of it there to read. The words are in lib/questions.ts. */
export function Questions() {
  return (
    <section id="questions" className="relative scroll-mt-16 border-t border-line">
      <div className={`${WRAP} pt-20 pb-20 sm:pt-24 sm:pb-24`}>
        <div className="grid items-start gap-5 lg:grid-cols-3 lg:gap-12">
          <h2 className={H2}>What is roll?</h2>
          <p className="text-[18px] leading-relaxed text-pretty sm:text-[22px] lg:col-span-2">{WHAT_IS_ROLL}</p>
        </div>
        <dl className="mt-14 grid gap-x-12 gap-y-9 border-t border-line pt-10 sm:mt-16 sm:grid-cols-2 sm:gap-y-12 lg:grid-cols-3">
          {QUESTIONS.map(({ q, a }) => (
            <div key={q}>
              <dt className="text-[17px] font-semibold tracking-[-0.025em]">{q}</dt>
              <dd className="mt-2.5 text-[15px] leading-relaxed text-pretty text-muted">{a}</dd>
            </div>
          ))}
        </dl>
      </div>
    </section>
  );
}
