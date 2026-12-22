import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { EYEBROW, WRAP } from "@/components/marketing/layout";
import { FOCUS } from "@/components/marketing/nav-panels";
import { COMPANY, LEGAL, legalHref } from "@/lib/company";

/** A section of a legal page: its anchor, its heading and its words. */
export type Section = { id: string; title: string; body: ReactNode };

const LINK = `rounded-sm text-fg underline decoration-line-3 underline-offset-[3px] transition-colors duration-150 hover:decoration-fg ${FOCUS}`;

/** A link in running text: inside roll, or out (a mail address, a regulator). */
export function A({ href, children }: { href: string; children: ReactNode }) {
  return href.startsWith("/") ? (
    <Link href={href} className={LINK}>
      {children}
    </Link>
  ) : (
    <a href={href} className={LINK} {...(href.startsWith("http") ? { target: "_blank", rel: "noreferrer" } : {})}>
      {children}
    </a>
  );
}

/** The address every legal page gives. */
export function Mail() {
  return <A href={`mailto:${COMPANY.email}`}>{COMPANY.email}</A>;
}

/** Points in a list, each with an optional name in front. */
export function List({ items }: { items: (ReactNode | [string, ReactNode])[] }) {
  return (
    <ul className="space-y-2.5">
      {items.map((item, i) => (
        <li key={i} className="relative pl-5 before:absolute before:top-[0.7em] before:left-0 before:h-px before:w-2.5 before:bg-line-3">
          {Array.isArray(item) ? (
            <>
              <strong className="font-medium text-fg">{item[0]}</strong> {item[1]}
            </>
          ) : (
            item
          )}
        </li>
      ))}
    </ul>
  );
}

/** Rows of facts, under headings where a row has more than a name and a value; on a phone each row stacks under its first cell. */
export function Facts({ head, rows }: { head?: string[]; rows: ReactNode[][] }) {
  return (
    <table className="block w-full text-left text-[13.5px] leading-relaxed sm:table">
      {head && (
        <thead className="sr-only sm:not-sr-only sm:table-header-group">
          <tr className="border-b border-line-2">
            {head.map((h) => (
              <th key={h} scope="col" className="py-2.5 pr-6 text-[12.5px] font-medium text-subtle">
                {h}
              </th>
            ))}
          </tr>
        </thead>
      )}
      <tbody className="block sm:table-row-group">
        {rows.map((row, i) => (
          <tr key={i} className="block border-b border-line py-3 sm:table-row sm:py-0">
            {row.map((cell, j) => (
              <td key={j} className={`block align-top sm:table-cell sm:py-3 sm:pr-6 ${j === 0 ? "text-fg sm:w-[30%]" : ""}`}>
                {cell}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/** A legal page: its name and date, its contents pinned beside it, and one readable column. */
export function LegalPage({ slug, title, lede, updated, sections }: { slug?: string; title: string; lede: ReactNode; updated?: string; sections: Section[] }) {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <div className={`${WRAP} pt-16 pb-24 sm:pt-24 sm:pb-32`}>
          <header className="max-w-3xl">
            <nav aria-label="Legal pages" className="flex flex-wrap gap-x-5 gap-y-2 text-[13px]">
              {[{ slug: undefined, short: "Company", href: "/legal" }, ...LEGAL.map((l) => ({ slug: l.slug, short: l.short, href: legalHref(l.slug) }))].map((l) => (
                <Link
                  key={l.href}
                  href={l.href}
                  activeOptions={{ exact: true }}
                  className={`rounded-sm py-1 text-subtle transition-colors duration-150 hover:text-fg aria-[current=page]:text-fg ${FOCUS}`}
                >
                  {l.short}
                </Link>
              ))}
            </nav>
            <h1 className="mt-8 text-4xl leading-[1.02] font-semibold tracking-[-0.05em] text-balance sm:text-[3.4rem]">{title}</h1>
            <p className="mt-5 max-w-2xl text-[16px] leading-relaxed text-muted text-pretty">{lede}</p>
            {updated && <p className="mt-5 text-[13px] text-subtle">Last updated {updated}</p>}
          </header>

          <div className="mt-14 grid grid-cols-[minmax(0,1fr)] gap-x-20 border-t border-line pt-12 lg:grid-cols-[14rem_minmax(0,42rem)]">
            <nav aria-label="On this page" className="hidden lg:block">
              <div className="sticky top-24">
                <p className={EYEBROW}>On this page</p>
                <ol className="mt-4 space-y-0.5">
                  {sections.map((s) => (
                    <li key={s.id}>
                      <a href={`#${s.id}`} className={`block rounded-sm py-1 text-[13px] text-muted transition-colors duration-150 hover:text-fg ${FOCUS}`}>
                        {s.title}
                      </a>
                    </li>
                  ))}
                </ol>
              </div>
            </nav>
            <div className="space-y-14">
              {sections.map((s) => (
                <section key={s.id} id={s.id} aria-labelledby={`${s.id}-title`} className="scroll-mt-24">
                  <h2 id={`${s.id}-title`} className="text-[21px] font-semibold tracking-[-0.03em]">
                    {s.title}
                  </h2>
                  <div className="mt-4 space-y-4 text-[15px] leading-[1.7] text-muted [&_h3]:pt-2 [&_h3]:text-[15px] [&_h3]:font-medium [&_h3]:text-fg">{s.body}</div>
                </section>
              ))}
            </div>
          </div>
        </div>
      </main>
      <MarketingFooter />
    </>
  );
}
