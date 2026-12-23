import { ChevronRight, Download } from "lucide-react";
import { useState } from "react";
import { formatUsd, type Statement } from "@/lib/billing-api";
import { csvName, monthName, nanos, productLabel, quantity, statementCsv } from "@/lib/billing-view";
import { Collapse } from "../agents/animated-height";
import { btn } from "../ui";
import { Card, Resource } from "./billing-month";
import { Connecting } from "../loading";
import { LoadFailed } from "../loading";

const STATE: Record<Statement["state"], string> = { open: "open", settled: "settled" };
const INVOICE: Record<string, string> = { pending: "invoice pending", sent: "invoiced", manual: "invoiced by roll" };

/** Save a statement as CSV, every amount as the API gave it. */
function download(s: Statement) {
  const url = URL.createObjectURL(new Blob([statementCsv(s)], { type: "text/csv;charset=utf-8" }));
  const a = Object.assign(document.createElement("a"), { href: url, download: csvName(s) });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/**
 * Past months, newest first: each a row with what was due, opening to its lines (product,
 * resource, quantity, amount) and its totals exactly as the API sums them: amounts are read to the
 * cent here, and the CSV keeps every nano-dollar.
 */
export function Statements({ statements, failed = 0, onRetry, names = new Map() }: { statements: Statement[] | null; failed?: number; onRetry?: () => void; names?: Map<string, string> }) {
  const [open, setOpen] = useState<string | null>(null);
  return (
    <Card id="statements" title="Statements" aside={statements?.length ? "past months" : undefined}>
      {statements === null ? (
        <div className="px-4 pb-4">
          <Connecting shape="lines" rows={2} label="Reading past months…" />
        </div>
      ) : failed > 0 && statements.length === 0 ? (
        <LoadFailed what="Past months" error={`${failed} of the last months couldn't be read.`} onRetry={onRetry} className="mx-4 mb-4" />
      ) : statements.length === 0 ? (
        <p className="px-4 pb-4 text-[12.5px] text-subtle">No past months yet. A month&apos;s statement is settled an hour after it ends.</p>
      ) : (
        <ul className="border-t border-line">
          {statements.map((s) => {
            const shown = open === s.period;
            return (
              <li key={s.period} className="border-b border-line last:border-b-0">
                <button
                  type="button"
                  aria-expanded={shown}
                  onClick={() => setOpen(shown ? null : s.period)}
                  className="flex w-full items-center gap-3 px-4 py-2.5 text-left transition-colors duration-150 hover:bg-fg/[0.03]"
                >
                  <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-200 motion-reduce:transition-none ${shown ? "rotate-90" : ""}`} strokeWidth={1.5} />
                  <span className="min-w-0 flex-1">
                    <span className="block text-[13px] font-medium">{monthName(s.period)}</span>
                    <span className="block truncate text-[11.5px] text-subtle">
                      {s.plan} · {STATE[s.state]}
                      {s.invoice ? ` · ${INVOICE[s.invoice.state] ?? s.invoice.state}` : ""}
                    </span>
                  </span>
                  <span className="text-right">
                    <span className="block font-mono text-[13px] font-medium tabular-nums">{formatUsd(s.total_due_usd)}</span>
                    <span className="block text-[11px] text-subtle">due</span>
                  </span>
                </button>
                <Collapse open={shown}>
                  <StatementDetail s={s} names={names} />
                </Collapse>
              </li>
            );
          })}
        </ul>
      )}
      {failed > 0 && !!statements?.length && (
        <p role="alert" className="flex items-center gap-3 border-t border-line px-4 py-2.5 text-[12.5px] text-muted">
          {failed === 1 ? "One month" : `${failed} months`} couldn&apos;t be read.
          <button type="button" onClick={onRetry} className="text-accent hover:underline">
            Try again
          </button>
        </p>
      )}
    </Card>
  );
}

/** One month's lines and totals. */
export function StatementDetail({ s, names = new Map() }: { s: Statement; names?: Map<string, string> }) {
  const applied = nanos(s.included_applied_usd);
  return (
    <div className="px-4 pb-4" data-statement={s.period}>
      <div className="overflow-hidden rounded-lg border border-line">
        <div className="scroll-fade-x overflow-x-auto">
          <table className="w-full min-w-[520px] text-[12px]">
            <thead>
              <tr className="border-b border-line text-left text-[11px] text-subtle">
                <th className="px-3 py-2 font-medium">Product</th>
                <th className="px-3 py-2 font-medium">Resource</th>
                <th className="px-3 py-2 text-right font-medium">Quantity</th>
                <th className="px-3 py-2 text-right font-medium">Amount</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {s.lines.map((l, i) => (
                <tr key={`${l.resource}-${i}`}>
                  <td className="px-3 py-1.5 text-muted">{productLabel(l.product)}</td>
                  <td className="px-3 py-1.5">
                    <Resource id={l.resource} name={names.get(l.resource)} />
                    <span className="block text-[11px] text-subtle">{l.description}</span>
                  </td>
                  <td className="px-3 py-1.5 text-right font-mono whitespace-nowrap text-muted tabular-nums">{quantity(l)}</td>
                  <td className="px-3 py-1.5 text-right font-mono tabular-nums" title={`$${l.amount_usd}`}>
                    {formatUsd(l.amount_usd)}
                  </td>
                </tr>
              ))}
              {s.lines.length === 0 && (
                <tr>
                  <td colSpan={4} className="px-3 py-2 text-subtle">
                    No usage this month.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </div>
      {nanos(s.asleep_free_usd) > 0n && (
        <p className="mt-2 text-[11.5px] text-subtle">
          Sleeping machines kept {formatUsd(s.asleep_free_usd)} of disk for free, already off these amounts. The plan covers {s.asleep_free_gb.toLocaleString("en-US")} GB.
        </p>
      )}
      <dl className="mt-3 ml-auto max-w-xs space-y-1 text-[12.5px]">
        <Total label="Usage" amount={s.usage_usd} />
        <Total label="Included usage" amount={applied > 0n ? `-${s.included_applied_usd}` : s.included_applied_usd} />
        <Total label="Overage" amount={s.overage_usd} hint={s.capped ? "held at the cap" : undefined} />
        <Total label="Overage due" amount={s.overage_due_usd} hint="whole cents" />
        <Total label={`Plan (${s.plan})`} amount={s.price_usd} />
        <div className="border-t border-line pt-1.5">
          <Total label="Total due" amount={s.total_due_usd} strong />
        </div>
      </dl>
      <div className="mt-3 flex justify-end">
        <button type="button" className={btn} onClick={() => download(s)}>
          <Download className="size-3.5" strokeWidth={1.5} /> Download CSV
        </button>
      </div>
    </div>
  );
}

function Total({ label, amount, hint, strong = false }: { label: string; amount: string; hint?: string; strong?: boolean }) {
  const neg = amount.startsWith("-");
  return (
    <div className="flex items-baseline justify-between gap-3">
      <dt className={strong ? "font-medium" : "text-muted"}>
        {label}
        {hint && <span className="ml-1.5 text-[11px] text-subtle">{hint}</span>}
      </dt>
      <dd className={`font-mono tabular-nums ${strong ? "text-[14px] font-semibold" : ""}`} title={`$${amount}`} data-total={label}>
        {neg ? `−${formatUsd(amount.slice(1))}` : formatUsd(amount)}
      </dd>
    </div>
  );
}
