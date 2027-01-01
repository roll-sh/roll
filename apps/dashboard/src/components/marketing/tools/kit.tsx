import { Check, Copy as CopyIcon } from "lucide-react";
import { useEffect, useId, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { Link } from "@/components/link";
import { copyPlain, copySecret } from "@/lib/clipboard";
import { toolHref, TOOLS, type ToolSlug } from "@/lib/tools/tools";
import { READ, type Table, type Words } from "@/lib/tools/words/type";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import "./tools.css";

/** What the tools' pages are put together from. Each page brings its own thing to work with, and orders the rest its own way. */

/** The page's root and its first lines: short, so the tool is on the first screen. */
export function ToolPage({ slug, words, hue, children }: { slug: ToolSlug; words: Words; hue: string; children: ReactNode }) {
  return (
    <div className="tl" style={{ "--tl": hue } as CSSProperties}>
      <header className={`${WRAP} pt-6 sm:pt-9`}>
        <nav aria-label="Where you are" className="text-[13px] text-subtle">
          <Link href="/tools" className={`rounded transition-colors hover:text-fg ${FOCUS}`}>Free tools</Link>
          <span aria-hidden className="mx-2">/</span>
          <span aria-current="page" className="text-muted">{TOOLS.find((t) => t.slug === slug)!.name}</span>
        </nav>
        <div className="mt-3 grid items-end gap-x-12 gap-y-3 sm:mt-4 lg:grid-cols-[1.25fr_1fr]">
          <h1 className="text-[clamp(2.1rem,8.4vw,3.4rem)] leading-[1.02] font-semibold tracking-[-0.05em] text-balance">{words.h1}</h1>
          <p className="max-w-[36rem] text-[15px] leading-relaxed text-pretty text-muted sm:text-[16px] lg:pb-1.5">{words.lead}</p>
        </div>
      </header>
      {children}
      <More but={slug} />
    </div>
  );
}

/** Copies a text, or a secret, which leaves the clipboard again after a while. */
export function Copy({ text, label = "Copy", secret, className = "" }: { text: string | (() => string); label?: string; secret?: boolean; className?: string }) {
  const [done, setDone] = useState(false);
  const back = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(back.current), []);
  const copy = () => {
    void (secret ? copySecret : copyPlain)(typeof text === "string" ? text : text()).then(() => {
      setDone(true);
      clearTimeout(back.current);
      back.current = setTimeout(() => setDone(false), 1800);
    }, () => {});
  };
  return (
    <button type="button" onClick={copy} className={`tl-button ${FOCUS} ${className}`}>
      {done ? <Check size={14} strokeWidth={1.75} className="text-ok" /> : <CopyIcon size={14} strokeWidth={1.5} />}
      <span aria-live="polite">{done ? "Copied" : label}</span>
    </button>
  );
}

/** A few choices in a row, one of them on. */
export function Pick<T extends string>({ label, of, at, pick, className = "" }: { label: string; of: readonly (readonly [T, ReactNode])[]; at: T; pick: (v: T) => void; className?: string }) {
  return (
    <div role="group" aria-label={label} className={`tl-pick ${className}`}>
      {of.map(([v, name]) => (
        <button key={v} type="button" aria-pressed={v === at} onClick={() => pick(v)} className={FOCUS}>{name}</button>
      ))}
    </div>
  );
}

export function Switch({ on, set, children }: { on: boolean; set: (on: boolean) => void; children: ReactNode }) {
  return (
    <label className="tl-switch">
      <input type="checkbox" role="switch" checked={on} onChange={(e) => set(e.target.checked)} />
      <span aria-hidden />
      {children}
    </label>
  );
}

/** A number somebody drags or types. `log`: each step is a share of the number, for what runs from ten to a million. */
export function Slide({ label, value, min, max, step = 1, log, unit, set }: { label: string; value: number; min: number; max: number; step?: number; log?: boolean; unit?: string; set: (n: number) => void }) {
  const id = useId();
  const round = (n: number) => {
    const at = log && n >= 100 ? 10 ** (Math.floor(Math.log10(n)) - 1) : step;
    return Number((Math.round(n / at) * at).toFixed(6));
  };
  const to = (n: number) => (log ? Math.log(n / min) / Math.log(max / min) : (n - min) / (max - min)) * 1000;
  const from = (x: number) => round(log ? min * (max / min) ** (x / 1000) : min + ((max - min) * x) / 1000);
  const [typed, setTyped] = useState<string | null>(null);
  const clamp = (n: number) => Math.min(max, Math.max(min, n));
  return (
    <div className="tl-slide">
      <label htmlFor={id}>{label}</label>
      <span className="tl-number">
        <input
          id={id}
          inputMode="decimal"
          value={typed ?? value.toLocaleString("en-US", { maximumFractionDigits: 6 })}
          onFocus={(e) => e.target.select()}
          onChange={(e) => {
            setTyped(e.target.value);
            const n = Number(e.target.value.replace(/[,\s]/g, ""));
            if (e.target.value.trim() && Number.isFinite(n) && n >= min) set(clamp(n));
          }}
          onBlur={() => setTyped(null)}
          style={{ width: `${Math.max(3, (typed ?? value.toLocaleString("en-US", { maximumFractionDigits: 6 })).length + 1)}ch` }}
        />
        {unit}
      </span>
      <input type="range" aria-label={label} aria-valuetext={`${value.toLocaleString("en-US")}${unit ? ` ${unit}` : ""}`} min={0} max={1000} value={to(clamp(value))} onChange={(e) => set(clamp(from(Number(e.target.value))))} style={{ "--at": `${to(clamp(value)) / 10}%` } as CSSProperties} />
    </div>
  );
}

/** One line to type in. */
export function Line({ label, value, set, hint, mono, className = "" }: { label: string; value: string; set: (v: string) => void; hint?: string; mono?: boolean; className?: string }) {
  return (
    <label className={`tl-line ${className}`}>
      <span>{label}</span>
      <input value={value} placeholder={hint} onChange={(e) => set(e.target.value)} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoComplete="off" className={mono ? "font-mono" : ""} />
    </label>
  );
}

/**
 * Text to paste into, drawn twice: what's typed, and under it the same text with its lines or words
 * marked. It grows with its text. `paint` gives a line's look, or the parts of it.
 */
export function Editor({ label, value, set, paint, wrap, numbers, hint, least = 1, className = "" }: { label: string; value: string; set: (v: string) => void; paint?: (line: string, n: number) => ReactNode; wrap?: boolean; numbers?: (n: number) => string | undefined; hint?: string; least?: number; className?: string }) {
  const lines = value.split("\n");
  return (
    <div className={`tl-editor ${wrap ? "tl-wraps" : ""} ${className}`}>
      {numbers && (
        <ol aria-hidden className="tl-gutter">
          {Array.from({ length: Math.max(lines.length, least) }, (_, i) => <li key={i} data-mark={numbers(i + 1)}>{i + 1}</li>)}
        </ol>
      )}
      <div className="tl-sheet" style={{ minHeight: `calc(${least} * 1.65em + 2rem)` }}>
        <pre aria-hidden>{lines.map((l, i) => <span key={i} data-mark={numbers?.(i + 1)}>{paint ? paint(l, i + 1) : l}{"\n"}</span>)}</pre>
        <textarea aria-label={label} value={value} placeholder={hint} onChange={(e) => set(e.target.value)} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoComplete="off" />
      </div>
    </div>
  );
}

// Under the tool

export function Facts({ table }: { table: Table }) {
  return (
    <div className="tl-facts" role="region" aria-label={table.caption} tabIndex={0}>
      <table>
        <caption>{table.caption}</caption>
        <thead>
          <tr>{table.head.map((h) => <th key={h} scope="col">{h}</th>)}</tr>
        </thead>
        <tbody>
          {table.rows.map((r, i) => <tr key={i}>{r.map((c, j) => (j ? <td key={j}>{c}</td> : <th key={j} scope="row">{c}</th>))}</tr>)}
        </tbody>
      </table>
    </div>
  );
}

const H2 = "text-[clamp(1.7rem,5.4vw,2.5rem)] leading-[1.06] font-semibold tracking-[-0.045em] text-balance";
const BODY = "text-[15px] leading-relaxed text-pretty text-muted sm:text-[16px]";

/** How to read the result, with its table beside it, on the other side, or under it over the whole width. */
export function Read({ words: { read }, look = "left" }: { words: Words; look?: "left" | "right" | "under" }) {
  const text = (
    <div className={look === "under" ? "grid gap-x-12 gap-y-4 lg:grid-cols-[1fr_1.4fr]" : ""}>
      <h2 className={H2}>{read.title}</h2>
      <div className={look === "under" ? "space-y-4" : "mt-4 space-y-4"}>{read.text.map((t) => <p key={t} className={BODY}>{t}</p>)}</div>
    </div>
  );
  const table = read.table && <Facts table={read.table} />;
  if (look === "under") return <section className={`${WRAP} space-y-8 py-10 sm:py-14`}>{text}{table}</section>;
  return (
    <section className={`${WRAP} grid grid-cols-1 items-start gap-x-16 gap-y-8 py-10 sm:py-14 ${look === "left" ? "lg:grid-cols-[1fr_1.25fr]" : "lg:grid-cols-[1.25fr_1fr]"}`}>
      {text}
      <div className={`min-w-0 ${look === "right" ? "lg:order-first" : ""}`}>{table}</div>
    </section>
  );
}

/** The mistakes: a line each across the page, side by side under a coloured edge, or as running text. */
export function Mistakes({ words: { mistakes }, look = "rows" }: { words: Words; look?: "rows" | "side" | "text" }) {
  return (
    <section className={`${WRAP} py-10 sm:py-14`}>
      <h2 className={H2}>{mistakes.title}</h2>
      {look === "rows" && (
        <dl className="mt-7 border-t border-line-2">
          {mistakes.list.map((m) => (
            <div key={m.title} className="grid gap-x-12 gap-y-1.5 border-b border-line py-5 sm:grid-cols-[1fr_1.7fr] sm:py-6">
              <dt className="text-[18px] leading-snug font-medium tracking-[-0.02em] sm:text-[20px]">{m.title}</dt>
              <dd className={BODY}>{m.text}</dd>
            </div>
          ))}
        </dl>
      )}
      {look === "side" && (
        <dl className="mt-9 grid gap-x-8 gap-y-9 sm:grid-cols-2 lg:grid-cols-4">
          {mistakes.list.map((m) => (
            <div key={m.title} className="tl-edge pt-4">
              <dt className="text-[17px] leading-snug font-medium tracking-[-0.02em]">{m.title}</dt>
              <dd className="mt-2 text-[14.5px] leading-relaxed text-pretty text-muted">{m.text}</dd>
            </div>
          ))}
        </dl>
      )}
      {look === "text" && (
        <div className="mt-6 gap-x-16 space-y-5 lg:columns-2">
          {mistakes.list.map((m) => (
            <p key={m.title} className={`${BODY} break-inside-avoid`}><strong className="font-medium text-fg">{m.title}.</strong> {m.text}</p>
          ))}
        </div>
      )}
    </section>
  );
}

/** What people ask, answered in full: nothing is folded away. Then where the facts are from, and roll's one line. */
export function Asked({ words: { questions, sources, roll }, look = "beside" }: { words: Words; look?: "beside" | "pairs" }) {
  return (
    <section className={`${WRAP} py-10 sm:py-14`}>
      <div className={look === "beside" ? "grid gap-x-16 gap-y-7 lg:grid-cols-[1fr_1.7fr]" : ""}>
        <h2 className={H2}>Questions</h2>
        <div className={look === "beside" ? "space-y-8" : "mt-8 grid gap-x-16 gap-y-9 lg:grid-cols-2"}>
          {questions.map(({ q, a }) => (
            <div key={q}>
              <h3 className="text-[17px] leading-snug font-medium tracking-[-0.015em] sm:text-[18px]">{q}</h3>
              <p className={`${BODY} mt-2`}>{a}</p>
            </div>
          ))}
        </div>
      </div>
      <div className="mt-12 grid gap-x-16 gap-y-4 border-t border-line pt-5 text-[13px] leading-relaxed text-subtle lg:grid-cols-[1fr_1.7fr]">
        {roll ? <p className="max-w-[30rem] text-muted">{roll.text} <Link href={roll.href} className={`rounded whitespace-nowrap text-accent hover:underline ${FOCUS}`}>{roll.link}</Link></p> : <span className="max-lg:hidden" />}
        <p>
          Read on {READ}:{" "}
          {sources.map((s, i) => (
            <span key={s.url + s.name}>{i > 0 && ", "}<a href={s.url} target="_blank" rel="noreferrer" className={`rounded underline decoration-line-2 underline-offset-3 transition-colors hover:text-fg ${FOCUS}`}>{s.name}</a></span>
          ))}
          .
        </p>
      </div>
    </section>
  );
}

function More({ but }: { but: ToolSlug }) {
  return (
    <nav aria-label="More tools" className="border-t border-line">
      <ul className={`${WRAP} flex flex-wrap gap-x-6 gap-y-3 py-8 text-[15px] text-muted`}>
        {TOOLS.filter((t) => t.slug !== but).map((t) => <li key={t.slug}><Link href={toolHref(t.slug)} className={`rounded transition-colors hover:text-fg ${FOCUS}`}>{t.name}</Link></li>)}
      </ul>
    </nav>
  );
}
