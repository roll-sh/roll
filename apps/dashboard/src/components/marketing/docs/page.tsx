import { useNavigate } from "@tanstack/react-router";
import { ArrowLeft, ArrowRight, FileText, Menu, Pencil, Search, X } from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent } from "react";
import { Link } from "@/components/link";
import { copyPlain } from "@/lib/clipboard";
import { DOC_PAGES, DOCS, docPage } from "@/lib/docs";
import type { DocHtml, Heading } from "@/lib/docs-render";
import { textHref } from "@/lib/site-family";
import { MarketingFooter, MarketingHeader } from "../chrome";
import { WRAP } from "../layout";
import { GITHUB } from "../nav";
import { FOCUS } from "../nav-panels";
import { CopyButton, DOCS_ACTION } from "./copy";
import { FindButton, useFind } from "./find";
import "./docs.css";

const ROW = `block rounded-r-md py-1 text-[13.5px] leading-snug transition-colors duration-150 ${FOCUS}`;

/** Every page by section. The one that's open is brought into view once, without moving the page. */
function Sections({ path }: { path: string }) {
  const nav = useRef<HTMLElement>(null);
  useEffect(() => {
    const here = nav.current?.querySelector<HTMLElement>("[aria-current=page]");
    const box = nav.current?.closest<HTMLElement>("[data-docs-scroll]");
    if (!here || !box) return;
    const top = here.getBoundingClientRect().top - box.getBoundingClientRect().top;
    if (top < 0 || top > box.clientHeight - 40) box.scrollTop += top - box.clientHeight / 3;
  }, [path]);
  return (
    <nav ref={nav} aria-label="Docs" className="space-y-7">
      {DOCS.map((s) => (
        <div key={s.slug}>
          <p className="text-[13px] font-medium text-fg">{s.title}</p>
          <ul className="mt-1.5 border-l border-line">
            {s.pages.map((p) => (
              <li key={p.path}>
                <Link href={p.path} activeOptions={{ exact: true }} className={`${ROW} -ml-px border-l border-transparent pl-4 text-muted hover:text-fg aria-[current=page]:border-fg aria-[current=page]:text-fg`}>
                  {p.name}
                </Link>
              </li>
            ))}
          </ul>
        </div>
      ))}
    </nav>
  );
}

/** Which heading is being read: the last one that has passed under the header. */
function useReading(contents: Heading[]): string | undefined {
  const [id, setId] = useState<string>();
  useEffect(() => {
    let frame = 0;
    const look = () => {
      frame = 0;
      const end = window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 4;
      let now = contents[0]?.id;
      for (const h of contents) {
        const top = document.getElementById(h.id)?.getBoundingClientRect().top;
        if (top === undefined || (top > 140 && !(end && top < window.innerHeight))) break;
        now = h.id;
      }
      setId(now);
    };
    const on = () => (frame ||= requestAnimationFrame(look));
    look();
    window.addEventListener("scroll", on, { passive: true });
    window.addEventListener("resize", on);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("scroll", on);
      window.removeEventListener("resize", on);
    };
  }, [contents]);
  return id;
}

function OnThisPage({ contents }: { contents: Heading[] }) {
  const reading = useReading(contents);
  const list = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const box = list.current?.closest<HTMLElement>("[data-docs-scroll]");
    const here = list.current?.querySelector<HTMLElement>("[aria-current]");
    if (!box || !here) return;
    const top = here.getBoundingClientRect().top - box.getBoundingClientRect().top;
    if (top < 20 || top > box.clientHeight - 60) box.scrollTop += top - box.clientHeight / 2;
  }, [reading]);
  if (contents.length < 2) return null;
  return (
    <nav aria-label="On this page">
      <p className="text-[13px] font-medium text-fg">On this page</p>
      <ol ref={list} className="mt-2">
        {contents.map((h) => (
          <li key={h.id}>
            <a
              href={`#${h.id}`}
              aria-current={h.id === reading ? "true" : undefined}
              className={`${ROW} text-subtle hover:text-fg aria-[current]:text-fg ${h.level > 2 ? "pl-3" : ""} ${h.text.startsWith("roll ") ? "font-mono text-[11.5px]" : "text-[13px]"}`}
            >
              {h.text}
            </a>
          </li>
        ))}
      </ol>
    </nav>
  );
}

/** On a phone the sections are a sheet, opened from the bar that says where you are. */
function PhoneBar({ path, onFind }: { path: string; onFind: () => void }) {
  const sheet = useRef<HTMLDialogElement>(null);
  const page = docPage(path)!;
  useEffect(() => sheet.current?.close(), [path]);
  return (
    <div className="sticky top-16 z-40 border-b border-line bg-bg lg:hidden">
      <div className={`${WRAP} flex h-12 items-center gap-1`}>
        <button type="button" onClick={() => sheet.current?.showModal()} className={`-ml-2 flex h-10 min-w-0 flex-1 items-center gap-2.5 rounded-md px-2 text-left text-[13.5px] ${FOCUS}`}>
          <Menu className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
          <span className="shrink-0 text-subtle">{page.section}</span>
          <span className="truncate text-fg">{page.name}</span>
        </button>
        <button type="button" onClick={onFind} aria-label="Search the docs" className={`-mr-2 grid size-10 shrink-0 place-items-center rounded-md text-muted ${FOCUS}`}>
          <Search className="size-4" strokeWidth={1.5} />
        </button>
      </div>
      <dialog ref={sheet} aria-label="Docs" onClick={(e) => e.target === e.currentTarget && sheet.current?.close()} className="docs-sheet">
        <div data-docs-scroll className="h-full overflow-y-auto overscroll-contain px-5 pt-4 pb-16">
          <div className="mb-4 flex items-center justify-between">
            <Link href="/docs" className={`rounded-md text-[15px] font-semibold tracking-[-0.02em] ${FOCUS}`}>
              Documentation
            </Link>
            <button type="button" onClick={() => sheet.current?.close()} aria-label="Close" className={`-mr-2 grid size-10 place-items-center rounded-md text-muted ${FOCUS}`}>
              <X className="size-4" strokeWidth={1.5} />
            </button>
          </div>
          <Sections path={path} />
        </div>
      </dialog>
    </div>
  );
}

/** The page's own HTML: a click copies a code block, or goes to another page without loading it whole. */
function Article({ html }: { html: string }) {
  const navigate = useNavigate();
  const [said, say] = useState("");
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const target = e.target as Element;
    const copy = target.closest<HTMLButtonElement>("button.md-copy");
    if (copy) {
      void copyPlain(copy.parentElement?.querySelector("code")?.textContent?.trimEnd() ?? "", copy.parentElement).then(() => {
        copy.dataset.copied = "";
        say("Copied");
        setTimeout(() => {
          delete copy.dataset.copied;
          say("");
        }, 1500);
      }, () => {});
      return;
    }
    const href = target.closest("a")?.getAttribute("href");
    if (!href?.startsWith("/") || /\.\w+$/.test(href) || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    void navigate({ href });
  };
  return (
    <>
      {/* Written by lib/docs-render.ts from the Markdown in the repository, every word of it escaped. */}
      <div onClick={onClick} className="markdown docs" dangerouslySetInnerHTML={{ __html: html }} />
      <span className="sr-only" aria-live="polite">
        {said}
      </span>
    </>
  );
}

const textOf = async (path: string) => {
  const answer = await fetch(textHref(path));
  if (!answer.ok) throw new Error(`${answer.status}`);
  return answer.text();
};

/** A page of the docs: the sections at the left, the page, and what's on it at the right. */
export function DocsPage({ path, doc }: { path: string; doc: DocHtml }) {
  const { open, dialog } = useFind();
  const page = docPage(path)!;
  const at = DOC_PAGES.indexOf(page);
  const before = DOC_PAGES[at - 1];
  const after = DOC_PAGES[at + 1];
  const made = path.startsWith("/docs/cli/");
  return (
    <>
      <MarketingHeader />
      <PhoneBar path={path} onFind={open} />
      <main className="flex-1">
        <div className={`${WRAP} grid grid-cols-[minmax(0,1fr)] gap-x-14 lg:grid-cols-[14rem_minmax(0,1fr)] xl:grid-cols-[14rem_minmax(0,46rem)_minmax(12rem,1fr)] xl:gap-x-20`}>
          <div data-docs-scroll className="docs-rail max-lg:hidden">
            <FindButton onClick={open} className="mb-8 h-9 text-[13px]" />
            <Sections path={path} />
          </div>

          <article className="min-w-0 pt-10 pb-24 lg:pt-12">
            <header className="mb-10">
              <p className="text-[13px] text-subtle max-lg:hidden">{page.section}</p>
              <h1 className={`mt-2 text-[2rem] leading-[1.08] font-semibold tracking-[-0.045em] text-balance sm:text-[2.5rem]`}>{page.title}</h1>
              <p className="mt-4 max-w-2xl text-[16px] leading-relaxed text-pretty text-muted">{page.description}</p>
              <div className="mt-6 flex flex-wrap gap-2">
                <CopyButton text={() => textOf(path)} label="Copy page" done="Copied as Markdown" />
                <a href={textHref(path)} target="_blank" rel="noreferrer" className={DOCS_ACTION}>
                  <FileText className="size-3.5" strokeWidth={1.5} />
                  Open as Markdown
                </a>
              </div>
            </header>
            <Article key={path} html={doc.html} />
            <footer className="mt-16">
              <a href={made ? `${GITHUB}/blob/main/apps/dashboard/scripts/docs-cli.mjs` : `${GITHUB}/edit/main/${page.file}`} target="_blank" rel="noreferrer" className={`inline-flex items-center gap-1.5 rounded-sm text-[13px] text-subtle transition-colors duration-150 hover:text-fg ${FOCUS}`}>
                <Pencil className="size-3.5" strokeWidth={1.5} />
                {made ? "Made from the command line's help by this script" : "Edit this page on GitHub"}
              </a>
              <nav aria-label="Previous and next page" className="mt-6 grid gap-3 border-t border-line pt-6 sm:grid-cols-2">
                {before ? <Turn page={before} way="Previous" /> : <span className="max-sm:hidden" />}
                {after && <Turn page={after} way="Next" />}
              </nav>
            </footer>
          </article>

          <div data-docs-scroll className="docs-rail max-xl:hidden">
            <OnThisPage contents={doc.contents} />
          </div>
        </div>
      </main>
      <MarketingFooter />
      {dialog}
    </>
  );
}

function Turn({ page, way }: { page: { path: string; title: string }; way: "Previous" | "Next" }) {
  const next = way === "Next";
  const Arrow = next ? ArrowRight : ArrowLeft;
  return (
    <Link href={page.path} className={`group -mx-3 flex items-center gap-3 rounded-lg px-3 py-2.5 transition-colors duration-150 hover:bg-fg/[0.05] ${next ? "sm:justify-end sm:text-right" : "flex-row-reverse justify-end"} ${FOCUS}`}>
      <span className="min-w-0">
        <span className="block text-[12px] text-subtle">{way}</span>
        <span className="block truncate text-[14.5px] text-fg">{page.title}</span>
      </span>
      <Arrow className="size-4 shrink-0 text-subtle transition-colors duration-150 group-hover:text-fg" strokeWidth={1.5} />
    </Link>
  );
}
