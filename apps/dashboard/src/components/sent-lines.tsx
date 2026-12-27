import type { SentLine } from "@/lib/sent";

/** What a call sends (`lib/sent.ts`), a row a field: a value in mono, roll's own word for one ("hidden") in the page's type. */
export function SentLines({ lines, label = "What it sends", className = "" }: { lines: SentLine[]; label?: string; className?: string }) {
  if (!lines.length) return null;
  return (
    <dl aria-label={label} className={`grid grid-cols-[fit-content(38%)_minmax(0,1fr)] gap-x-4 gap-y-1 text-[12px] leading-relaxed ${className}`}>
      {lines.map((l, i) => (
        <div key={i} className="contents">
          <dt className="wrap-anywhere text-subtle">{l.name}</dt>
          <dd className={`min-w-0 wrap-anywhere ${l.said ? "text-muted" : "font-mono whitespace-pre-wrap text-fg/90"}`}>{l.value}</dd>
        </div>
      ))}
    </dl>
  );
}
