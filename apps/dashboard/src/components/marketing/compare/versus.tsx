import { HorizonMark } from "@roll/brand";
import type { CSSProperties } from "react";
import type { Company } from "@/lib/compare/pages";
import { RECORDS, rowsOf, type Line } from "@/lib/compare/records";
import { H2, WRAP } from "../layout";
import { Horizon } from "./horizon";
import { colourOf, Mark } from "./marks";
import { H1, Onward, Questions, Section, Sources, Steps, TEXT } from "./parts";

/** roll and one other company (`/compare/roll-vs-…`), all of it from that company's record. */
export function Versus({ company }: { company: Company }) {
  const { name, slug, mark } = company;
  const r = RECORDS[slug]!;
  return (
    <div className="cp-page overflow-x-clip">
      <section>
        <div className={`${WRAP} grid items-end gap-x-16 gap-y-7 pt-10 sm:pt-16 lg:grid-cols-[auto_minmax(0,34rem)] lg:justify-between`}>
          <h1 className={`${H1} text-balance`}>roll vs <span className="whitespace-nowrap">{name}</span></h1>
          <p className={`lg:pb-1.5 ${TEXT}`}>{r.answer}</p>
        </div>
        {/* Another company's page starts its picture again. */}
        <Horizon key={slug} company={company} scene={r.scene} />
      </section>

      <Section title={`${name} and roll, side by side`}>
        <table className="cp-table">
          <thead>
            <tr>
              <th scope="col"><span className="sr-only">What’s compared</span></th>
              <th scope="col"><span><Mark name={mark} size={22} />{name}</span></th>
              <th scope="col"><span><HorizonMark size={22} interactive={false} label="" />roll</span></th>
            </tr>
          </thead>
          <tbody>
            {rowsOf(company).map((row) => (
              <tr key={row.label}>
                <th scope="row">{row.label}</th>
                <td>{row.theirs}</td>
                <td>{row.roll}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </Section>

      <section className="pt-28 sm:pt-44" style={{ "--cp-ink": colourOf(mark) ?? "var(--fg)" } as CSSProperties}>
        <div className={WRAP}>
          <h2 className={H2}>When {name} is the better choice</h2>
          <Reasons lines={r.theirs} />
          <p className="mt-16 mb-4 text-[14px] text-muted sm:mt-24">{name} has these, and roll doesn’t yet:</p>
          <ul className="cp-words">{r.has.map((h) => <li key={h}>{h}</li>)}</ul>
        </div>
        <div className="cp-rule" />
        <div className={`${WRAP} pt-16 sm:pt-24`}>
          <h2 className={H2}>When roll is the better choice</h2>
          <Reasons lines={r.ours} />
        </div>
      </section>

      <Section title={`How to move from ${name} to roll`} lede={r.move.lede}>
        <p className={`-mt-4 mb-10 max-w-[44rem] sm:-mt-6 sm:mb-12 ${TEXT}`}><b className="font-semibold">Before you start.</b> {r.move.mind}</p>
        <Steps steps={r.move.steps} />
      </Section>

      <Questions questions={r.questions} />
      <Sources sources={r.sources} whose={name} names={name} />
      <Onward slug={slug} title="Try one app, and see" />
    </div>
  );
}

const Reasons = ({ lines }: { lines: Line[] }) => (
  <ul className="mt-10 grid gap-x-12 gap-y-8 md:grid-cols-3">
    {lines.map((l) => (
      <li key={l.title}>
        <h3 className="text-[1.25rem] leading-snug font-semibold tracking-[-0.03em] text-balance">{l.title}</h3>
        <p className="mt-2 max-w-[26rem] text-[15px] leading-relaxed text-pretty text-muted">{l.body}</p>
      </li>
    ))}
  </ul>
);
