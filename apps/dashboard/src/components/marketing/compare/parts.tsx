import { HorizonMark } from "@roll/brand";
import { ArrowRight, Check, Copy } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { copyPlain } from "@/lib/clipboard";
import { COMPANY } from "@/lib/company";
import { ALTERNATIVES, alternativesHref, COMPANIES, compareHref } from "@/lib/compare/pages";
import { apart, CHECKED_ON, type Source, type Step } from "@/lib/compare/records";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Actions } from "../plain/kit";
import { Mark } from "./marks";
import "./compare.css";

/** What the comparison pages share below their own first screen. */

export const H1 = "text-[clamp(2.75rem,8.4vw,7rem)] leading-[0.95] font-semibold tracking-[-0.06em]";
export const TEXT = "text-[16px] leading-[1.6] text-pretty sm:text-[18px]";
const INLINE = `rounded-sm text-fg underline decoration-line-2 underline-offset-4 transition-colors hover:decoration-fg ${FOCUS}`;

export function Section({ title, lede, children, className = "" }: { title: ReactNode; lede?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={`${WRAP} pt-24 sm:pt-36 ${className}`}>
      <h2 className={`${H2} max-w-[18em]`}>{title}</h2>
      {lede && <p className={`mt-5 max-w-[40rem] text-muted ${TEXT}`}>{lede}</p>}
      <div className="mt-10 sm:mt-14">{children}</div>
    </section>
  );
}

function Run({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const back = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(back.current), []);
  const copy = () =>
    void copyPlain(text).then(() => {
      setCopied(true);
      clearTimeout(back.current);
      back.current = setTimeout(() => setCopied(false), 2000);
    }, () => {});
  return (
    <div className="relative rounded-xl border border-line bg-panel">
      <pre tabIndex={0} className={`overflow-x-auto rounded-xl p-5 pr-14 font-mono text-[13px] leading-[1.75] ${FOCUS}`}>{text}</pre>
      <button type="button" onClick={copy} aria-label={copied ? "Copied" : "Copy"} className={`absolute top-3 right-3 grid size-9 place-items-center rounded-lg bg-panel text-muted transition-colors hover:text-fg ${FOCUS}`}>
        {copied ? <Check className="size-4 text-ok" strokeWidth={1.5} /> : <Copy className="size-4" strokeWidth={1.5} />}
      </button>
    </div>
  );
}

export function Steps({ steps }: { steps: Step[] }) {
  return (
    <ol>
      {steps.map((s, i) => (
        <li key={s.title} className="grid grid-cols-[2.25rem_minmax(0,1fr)] gap-y-5 border-t border-line py-7 sm:grid-cols-[3.5rem_minmax(0,1fr)] lg:grid-cols-[3.5rem_minmax(0,5fr)_minmax(0,7fr)] lg:gap-x-8">
          <span aria-hidden className="text-[1.25rem] leading-snug font-semibold tracking-[-0.03em] text-subtle tabular-nums">{i + 1}</span>
          <div>
            <h3 className="text-[1.25rem] leading-snug font-semibold tracking-[-0.03em]">{s.title}</h3>
            {s.body && <p className="mt-2 max-w-[26rem] text-[15px] leading-relaxed text-pretty text-muted">{s.body}</p>}
          </div>
          {s.run && <div className="col-span-full min-w-0 lg:col-span-1"><Run text={s.run} /></div>}
        </li>
      ))}
    </ol>
  );
}

/** `code` in an answer, which the same answer has as Markdown. */
const withCode = (text: string) => text.split("`").map((part, i) => (i % 2 ? <code key={i} className="font-mono text-[0.9em] text-fg">{part}</code> : part));

export function Questions({ questions }: { questions: { q: string; a: string }[] }) {
  return (
    <section className={`${WRAP} grid gap-x-16 gap-y-10 pt-24 sm:pt-36 lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)]`}>
      <h2 className={H2}>Questions</h2>
      <div className="grid gap-10">
        {questions.map(({ q, a }) => (
          <div key={q}>
            <h3 className="text-[1.375rem] leading-snug font-semibold tracking-[-0.03em] text-balance">{q}</h3>
            <p className={`mt-3 max-w-[40rem] text-muted ${TEXT}`}>{withCode(a)}</p>
          </div>
        ))}
      </div>
    </section>
  );
}

/** Where every line about somebody else was read, when, and that roll has nothing to do with them. */
export function Sources({ sources, whose, names }: { sources: Source[]; whose: string; names: string }) {
  return (
    <section className={`${WRAP} pt-24 sm:pt-36`}>
      <div className="grid gap-x-16 gap-y-6 border-t border-line pt-8 text-[14px] leading-relaxed text-muted lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)]">
        <h2 className="text-[1.25rem] font-semibold tracking-[-0.03em] text-fg">Where this comes from</h2>
        <div>
          <p className="max-w-[40rem] text-pretty">
            Everything here about {whose} was read on its own pages on <time dateTime="2027-01-01">{CHECKED_ON}</time>. Prices change, so look there before you decide. If something’s wrong, write to{" "}
            <a href={`mailto:${COMPANY.email}`} className={INLINE}>{COMPANY.email}</a> and it’s put right.
          </p>
          <ul className="mt-5 flex flex-wrap gap-x-6 gap-y-2">
            {sources.map((s) => <li key={s.url}><a href={s.url} target="_blank" rel="noreferrer" className={INLINE}>{s.name}</a></li>)}
          </ul>
          <p className="mt-5 max-w-[40rem] text-pretty">{apart(names)}</p>
        </div>
      </div>
    </section>
  );
}

/** The page's end: the ways in, and on to the other comparisons. */
export function Onward({ slug, title }: { slug?: string; title: string }) {
  const now = COMPANIES.find((c) => c.slug === slug);
  const order = [...COMPANIES].filter((c) => c !== now).sort((a, b) => Number(b.need === now?.need) - Number(a.need === now?.need));
  const other = ALTERNATIVES.find((a) => a.slug === slug);
  return (
    <section className="mt-24 border-t border-line py-24 sm:mt-36 sm:py-32">
      <div className={`${WRAP} text-center`}>
        <HorizonMark size={56} interactive className="mx-auto" label="" />
        <h2 className={`${H2} mx-auto mt-8 max-w-[14em]`}>{title}</h2>
        <p className={`mx-auto mt-5 max-w-[32rem] text-balance text-muted ${TEXT}`}>roll is in beta. Ask to join by signing in, and keep what you have until you’re sure.</p>
        <div className="mt-8"><Actions /></div>
        <nav aria-label="Other comparisons" className="mt-20">
          <ul className="flex flex-wrap justify-center gap-x-7 gap-y-4 text-[14px] font-medium text-muted">
            {order.map((c) => (
              <li key={c.slug}>
                <Link href={compareHref(c.slug)} className={`flex items-center gap-2 rounded-md transition-colors hover:text-fg ${FOCUS}`}><Mark name={c.mark} size={16} />roll vs {c.name}</Link>
              </li>
            ))}
          </ul>
          <p className="mt-8 flex flex-wrap justify-center gap-x-7 gap-y-3 text-[14px]">
            {other && <Link href={alternativesHref(other.slug)} className={INLINE}>Other alternatives to {now!.name}</Link>}
            <Link href="/compare" className={`inline-flex items-center gap-1.5 ${INLINE}`}>All of them side by side<ArrowRight className="size-3.5" strokeWidth={1.5} /></Link>
          </p>
        </nav>
      </div>
    </section>
  );
}
