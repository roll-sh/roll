import { HorizonMark } from "@roll/brand";
import { useState } from "react";
import { Link } from "@/components/link";
import { OTHERS, type Other } from "@/lib/compare/others";
import { COMPANIES, compareHref } from "@/lib/compare/pages";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Mark } from "./marks";
import { H1, Onward, Questions, Section, Sources, TEXT } from "./parts";

const Logo = ({ of, size }: { of: Other; size: number }) => (of.mark ? <Mark name={of.mark} size={size} className="shrink-0" /> : <HorizonMark size={size} interactive={false} label="" />);
const list = (names: string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);

/** Everything somebody could take in place of a company (`/alternatives/…`), roll one of them: say what you need, and the others go under. */
export function Instead({ slug }: { slug: string }) {
  const a = OTHERS[slug]!;
  const { name, mark } = COMPANIES.find((c) => c.slug === slug)!;
  const [wanted, setWanted] = useState<string[]>([]);
  const fits = (o: Other) => wanted.every((w) => o.has.includes(w));
  const left = a.others.filter(fits).map((o) => o.name);
  const toggle = (key: string) => setWanted((w) => (w.includes(key) ? w.filter((k) => k !== key) : [...w, key]));
  return (
    <div className="cp-page overflow-x-clip">
      <section>
        <div className={`${WRAP} grid items-end gap-x-16 gap-y-7 pt-10 sm:pt-16 lg:grid-cols-[minmax(0,1fr)_minmax(0,34rem)]`}>
          <h1 className={H1}>{name} alternatives</h1>
          <p className={`lg:pb-1.5 ${TEXT}`}>{a.answer}</p>
        </div>
        <div className={`${WRAP} mt-12 sm:mt-20`}>
          <div role="group" aria-label="What you need" className="flex flex-wrap items-center gap-2">
            <span className="mr-2 text-[14px] font-medium">I need</span>
            {a.wants.map((w) => <button key={w.key} type="button" aria-pressed={wanted.includes(w.key)} onClick={() => toggle(w.key)} className={`cp-plan h-9! px-4! text-[13.5px]! ${FOCUS}`}>{w.label}</button>)}
          </div>
        </div>
        <ul className={`cp-row ${WRAP} max-w-none! sm:px-8`}>
          {a.others.map((o) => (
            <li key={o.name} className="cp-one" data-under={!fits(o) || undefined}><Logo of={o} size={80} />{o.name}</li>
          ))}
        </ul>
        <div className="cp-deep grid place-items-center">
          <p aria-live="polite" className={`relative px-6 text-center text-[15px] text-balance font-medium ${left.length && left.length < a.others.length ? "sr-only" : "text-muted"}`}>
            {!wanted.length ? "Pick what you need. Whoever hasn’t got it goes under." : left.length ? `${list(left)} ${left.length > 1 ? "have" : "has"} it.` : "None of them has all of that."}
          </p>
        </div>
      </section>

      <Section title={`In place of ${name}`} className="pt-10! sm:pt-16!">
        <table className="cp-table">
          <thead><tr><th scope="col"><span className="sr-only">Company</span></th><th scope="col">Who it suits</th><th scope="col">What it costs</th></tr></thead>
          <tbody>
            {a.others.map((o) => (
              <tr key={o.name}>
                <th scope="row">
                  <span className="flex items-center gap-3 text-[1.0625rem] font-semibold tracking-[-0.02em] text-fg"><Logo of={o} size={22} />{o.name}</span>
                  {o.compared && o.mark && <Link href={compareHref(o.compared)} className={`mt-1.5 ml-[2.125rem] inline-block rounded-sm text-[13.5px] font-normal text-accent ${FOCUS}`}>roll vs {o.name}</Link>}
                  {!o.mark && <Link href={compareHref(slug)} className={`mt-1.5 ml-[2.125rem] inline-block rounded-sm text-[13.5px] font-normal text-accent ${FOCUS}`}>roll vs {name}</Link>}
                </th>
                <td>{o.suits}</td>
                <td>{o.price}.</td>
              </tr>
            ))}
          </tbody>
        </table>
        <div className="mt-16 flex items-start gap-5 rounded-2xl bg-panel p-7 sm:mt-24 sm:gap-7 sm:p-10">
          <Mark name={mark} size={40} className="mt-1 shrink-0" />
          <div>
            <h2 className="text-[1.5rem] leading-tight font-semibold tracking-[-0.04em] sm:text-[2rem]">When to stay with {name}</h2>
            <p className={`mt-3 max-w-[42rem] text-muted ${TEXT}`}>{a.stay}</p>
          </div>
        </div>
      </Section>

      <Questions questions={a.questions} />
      <Sources sources={a.others.flatMap((o) => (o.source ? [{ name: o.name, url: o.source }] : []))} whose="each company" names="any of them" />
      <Onward slug={slug} title="Try one thing here, and see" />
    </div>
  );
}
