import { HorizonMark } from "@roll/brand";
import { ArrowRight } from "lucide-react";
import type { CSSProperties } from "react";
import { Link } from "@/components/link";
import { ALTERNATIVES, alternativesHref, COMPANIES, compareHref } from "@/lib/compare/pages";
import { apart, CHECKED_ON, NEEDS, RECORDS } from "@/lib/compare/records";
import { productBySlug } from "@/lib/marketing";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Mark } from "./marks";
import { H1, Onward, TEXT } from "./parts";

/** All of them (`/compare`): start from what you use, or from what you need. */
export function CompareAll() {
  return (
    <div className="cp-page overflow-x-clip">
      <section className={`${WRAP} pt-10 sm:pt-16`}>
        <div className="grid items-end gap-x-16 gap-y-7 lg:grid-cols-[minmax(0,1fr)_minmax(0,27rem)]">
          <h1 className={`${H1} text-balance`}>What do you use today?</h1>
          <p className={`text-muted lg:pb-1.5 ${TEXT}`}>Pick it, and see it next to roll: prices, limits, and when you should stay where you are. roll is in beta, so sometimes that’s the answer.</p>
        </div>
        <nav aria-label="What you use today" className="cp-shelf mt-14 sm:mt-24">
          {NEEDS.map(({ need, product }) => (
            <div key={need} className="cp-group" style={{ "--cp-wide": COMPANIES.filter((c) => c.need === need).length } as CSSProperties}>
              <ul className="cp-marks">
                {COMPANIES.filter((c) => c.need === need).map((c) => (
                  <li key={c.slug}>
                    <Link href={compareHref(c.slug)} className={`cp-stand ${FOCUS}`}><Mark name={c.mark} size={48} />{c.name}</Link>
                  </li>
                ))}
              </ul>
              <p className="cp-under">{product === "agents" ? "Sandboxes" : productBySlug(product)!.name}</p>
            </div>
          ))}
        </nav>
        <p className="mt-8 flex items-center justify-center gap-2.5 text-[15px] font-medium text-muted"><HorizonMark size={18} interactive={false} label="" />What roll has in place of them</p>
      </section>

      <section className={`${WRAP} pt-28 sm:pt-44`}>
        <h2 className={H2}>Which one for what</h2>
        {NEEDS.map(({ need, title, product }) => (
          <div key={need} className="grid gap-x-12 gap-y-6 pt-14 sm:pt-20 lg:grid-cols-[minmax(0,3fr)_minmax(0,9fr)]">
            <div>
              <h3 className="text-[1.5rem] leading-[1.15] font-semibold tracking-[-0.04em] text-balance sm:text-[1.75rem]">{title}</h3>
              <Link href={`/products/${product}`} className={`mt-2.5 inline-flex items-center gap-1.5 rounded-sm text-[14px] font-medium text-accent ${FOCUS}`}>roll {productBySlug(product)!.name}<ArrowRight className="size-3.5" strokeWidth={1.5} /></Link>
            </div>
            <table className="cp-table">
              <thead className="sr-only"><tr><th scope="col">Company</th><th scope="col">What it’s for</th><th scope="col">What roll is for</th></tr></thead>
              <tbody>
                {COMPANIES.filter((c) => c.need === need).map((c) => {
                  const [theirs, ours] = RECORDS[c.slug]!.short.split(/(?<=\.) /);
                  return (
                    <tr key={c.slug}>
                      <th scope="row"><Link href={compareHref(c.slug)} className={`group flex items-center gap-3 rounded-md text-fg ${FOCUS}`}><Mark name={c.mark} size={24} className="shrink-0" />{c.name}<ArrowRight aria-hidden className="size-3.5 text-subtle transition-transform group-hover:translate-x-1" strokeWidth={1.5} /></Link></th>
                      <td>{theirs}</td>
                      <td>{ours}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ))}
      </section>

      <section className={`${WRAP} pt-24 sm:pt-36`}>
        <h2 className={H2}>Everything you could take instead</h2>
        <p className={`mt-5 max-w-[40rem] text-muted ${TEXT}`}>Not only roll: the other companies people move to, and who each one suits.</p>
        <ul className="mt-10 grid sm:grid-cols-2 sm:gap-x-12">
          {ALTERNATIVES.map((a) => {
            const c = COMPANIES.find((x) => x.slug === a.slug)!;
            return (
              <li key={a.slug}>
                <Link href={alternativesHref(a.slug)} className={`group flex items-center gap-4 border-t border-line py-5 text-[1.25rem] font-semibold tracking-[-0.03em] sm:text-[1.5rem] ${FOCUS}`}>
                  <Mark name={c.mark} size={26} className="shrink-0" />{c.name} alternatives
                  <ArrowRight aria-hidden className="ml-auto size-5 text-subtle transition-transform group-hover:translate-x-1" strokeWidth={1.5} />
                </Link>
              </li>
            );
          })}
        </ul>
        <p className="mt-16 max-w-[44rem] text-[14px] leading-relaxed text-pretty text-muted">Every fact about another company was read on its own pages on <time dateTime="2027-01-01">{CHECKED_ON}</time>, and each comparison names them. {apart("any of them")}</p>
      </section>
      <Onward title="Keep what you have, and try one thing here" />
    </div>
  );
}
