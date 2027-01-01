import { Link } from "@/components/link";
import { DOCS, DOCS_LEDE } from "@/lib/docs";
import { AGENT_PROMPT } from "@/lib/marketing";
import { MarketingFooter, MarketingHeader } from "../chrome";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { CopyButton } from "./copy";
import { FindButton, useFind } from "./find";

/** `/docs`: a line for your agent, the search, and every page by section, as a book has its contents. */
export function DocsContents() {
  const { open, dialog } = useFind();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <div className={`${WRAP} pt-14 pb-24 sm:pt-20 sm:pb-32`}>
          <header className="grid grid-cols-[minmax(0,1fr)] gap-x-16 gap-y-8 lg:grid-cols-[minmax(0,1fr)_26rem] lg:items-end">
            <div>
              <h1 className="text-4xl leading-[1.02] font-semibold tracking-[-0.05em] sm:text-[3.4rem]">Documentation</h1>
              <p className="mt-5 max-w-xl text-[16px] leading-relaxed text-pretty text-muted">{DOCS_LEDE}</p>
            </div>
            <FindButton onClick={open} className="h-11 text-[14px]" />
          </header>

          <section aria-labelledby="for-your-agent" className="mt-14 flex flex-wrap items-center justify-between gap-x-10 gap-y-4 rounded-xl border border-line bg-panel px-5 py-4 sm:px-6">
            <div className="min-w-0">
              <h2 id="for-your-agent" className="text-[13px] text-muted">
                Your coding agent can do it all. Paste this into it:
              </h2>
              <p className="mt-1 font-mono text-[13px] leading-relaxed text-fg">{AGENT_PROMPT}</p>
            </div>
            <CopyButton text={() => AGENT_PROMPT} label="Copy" done="Copied" />
          </section>

          <div className="mt-16 border-t border-line">
            {DOCS.map((s) => (
              <section key={s.slug} aria-labelledby={`docs-${s.slug}`} className="grid grid-cols-[minmax(0,1fr)] gap-x-16 gap-y-3 border-b border-line py-8 lg:grid-cols-[16rem_minmax(0,1fr)]">
                <h2 id={`docs-${s.slug}`} className="pt-1 text-[21px] leading-tight font-semibold tracking-[-0.03em]">
                  {s.title}
                </h2>
                <ul className="-mx-3 grid gap-x-8 sm:grid-cols-2 xl:grid-cols-3">
                  {s.pages.map((p) => (
                    <li key={p.path}>
                      <Link href={p.path} className={`block rounded-lg px-3 py-2 text-[14.5px] leading-snug text-muted transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg ${FOCUS}`}>
                        {p.title}
                      </Link>
                    </li>
                  ))}
                </ul>
              </section>
            ))}
          </div>
        </div>
      </main>
      <MarketingFooter />
      {dialog}
    </>
  );
}
