import { Moon } from "lucide-react";
import { useState } from "react";
import { billingApi, formatUsd, type BillingOwner, type BillingSummary, type Statement } from "@/lib/billing-api";
import { isInternal, monthName, monthView, nanos, productLabel, ratio, spendBy, usdOf, type MonthView } from "@/lib/billing-view";
import { useAction } from "../use-action";
import { btn, ErrorNote, input, primary } from "../ui";

/** A card on the billing page: flat, a hairline, a title row. */
export function Card({ id, title, aside, children, className = "" }: { id?: string; title: string; aside?: React.ReactNode; children: React.ReactNode; className?: string }) {
  return (
    <section id={id} className={`scroll-mt-20 min-w-0 rounded-xl border border-line bg-panel ${className}`}>
      <div className="flex min-h-11 items-center justify-between gap-3 px-4 pt-3 pb-1">
        <h2 className="text-[13px] font-semibold tracking-[-0.015em]">{title}</h2>
        {aside && <div className="text-[11.5px] text-subtle">{aside}</div>}
      </div>
      {children}
    </section>
  );
}

const dayOf = (ms: number) => new Date(ms).toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "UTC" });

/**
 * This month: what's used of the included usage and what's left, the overage so far, and where the
 * month is heading at the rate so far. The meter is the included usage, then the cap's room past it
 * (hatched); the projection is a tick on it.
 */
export function ThisMonth({ summary, now }: { summary: BillingSummary; now: number }) {
  const v = monthView(summary, now);
  const free = summary.plan === "free";
  if (isInternal(summary)) return <InternalMonth summary={summary} v={v} />;
  return (
    <Card id="month" title={monthName(summary.period)} aside={`${Math.round(v.through * 100)}% through · ends ${dayOf(v.ends)}`}>
      <div className="px-4 pb-4">
        <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
          <span className="font-mono text-[28px] leading-9 font-semibold tracking-[-0.05em] tabular-nums">{formatUsd(summary.usage_usd)}</span>
          <span className="text-[12.5px] text-muted">
            used of <span className="font-mono text-fg">{formatUsd(summary.included_usd)}</span> included
          </span>
        </div>
        <UsageMeter v={v} capped={summary.capped} />
        <dl className="mt-4 grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-4">
          <Figure label="Left of included" value={formatUsd(usdOf(v.left))} />
          <Figure label="Overage so far" value={formatUsd(summary.overage_usd)} hint={free ? "Free has none" : v.cap == null ? "No cap" : `cap ${formatUsd(usdOf(v.cap))}`} />
          <Figure label={`Projected by ${dayOf(v.ends)}`} value={`≈ ${formatUsd(usdOf(v.projected))}`} hint={v.held ? (v.cap === 0n ? "where it stops" : "held at the cap") : v.projectedOverage > 0n ? `${formatUsd(usdOf(v.projectedOverage))} past included` : "within included"} />
          <Figure
            label="At this rate"
            value={summary.capped ? "At the cap" : v.capAt ? `Cap on ${dayOf(v.capAt)}` : "Under the cap"}
            hint={summary.capped ? "machines asleep" : v.capAt ? "machines sleep there" : free ? "free stops at included" : "all month"}
          />
        </dl>
      </div>
    </Card>
  );
}

/** roll's own month: what it used at list price, and $0 due. No meter: there's nothing to fill. */
function InternalMonth({ summary, v }: { summary: BillingSummary; v: MonthView }) {
  return (
    <Card id="month" title={monthName(summary.period)} aside={`${Math.round(v.through * 100)}% through · ends ${dayOf(v.ends)}`}>
      <div className="px-4 pb-4">
        <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
          <span className="font-mono text-[28px] leading-9 font-semibold tracking-[-0.05em] tabular-nums">{formatUsd(summary.usage_usd)}</span>
          <span className="text-[12.5px] text-muted">used at list price, none of it charged</span>
        </div>
        <dl className="mt-4 grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-4">
          <Figure label="Due" value={formatUsd("0")} hint="never charged" />
          <Figure label={`Projected by ${dayOf(v.ends)}`} value={`≈ ${formatUsd(usdOf(v.projected))}`} hint="at list price" />
        </dl>
      </div>
    </Card>
  );
}

function Figure({ label, value, hint }: { label: string; value: string; hint?: string }) {
  return (
    <div className="min-w-0">
      <dt className="text-[11.5px] text-subtle">{label}</dt>
      <dd className="mt-0.5 truncate font-mono text-[14px] font-medium tracking-[-0.02em] tabular-nums">{value}</dd>
      {hint && <dd className="truncate text-[11px] text-subtle">{hint}</dd>}
    </div>
  );
}

/** Included usage (solid as it's used), then the cap's room (hatched), the projection a tick. */
export function UsageMeter({ v, capped }: { v: Pick<MonthView, "usage" | "included" | "cap" | "projected">; capped: boolean }) {
  const room = v.cap ?? 0n;
  const whole = v.included + room;
  const inc = whole > 0n ? ratio(v.included, whole) : 1;
  const used = Math.min(1, ratio(v.usage, whole));
  const proj = Math.min(1, ratio(v.projected, whole));
  const title = `${formatUsd(usdOf(v.usage))} used · ${formatUsd(usdOf(v.included))} included${v.cap != null ? ` · ${formatUsd(usdOf(room))} cap` : ""}`;
  return (
    <div className="mt-3" title={title}>
      <div className="relative h-2 overflow-hidden rounded-full bg-fg/[0.06]">
        {room > 0n && (
          <i
            aria-hidden
            className="absolute inset-y-0 right-0 bg-[repeating-linear-gradient(135deg,color-mix(in_srgb,var(--fg)_14%,transparent)_0_1.5px,transparent_1.5px_5px)]"
            style={{ left: `${inc * 100}%` }}
          />
        )}
        <i
          aria-hidden
          className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-500 ease-out motion-reduce:transition-none ${capped ? "bg-danger" : "bg-fg/80"}`}
          style={{ width: `${used * 100}%` }}
        />
        {room > 0n && <i aria-hidden className="absolute inset-y-0 w-px bg-bg" style={{ left: `${inc * 100}%` }} />}
        {proj > used && <i aria-hidden className="absolute inset-y-0 w-0.5 rounded-full bg-fg/35" style={{ left: `calc(${proj * 100}% - 1px)` }} />}
      </div>
      <div className="mt-1.5 flex justify-between text-[11px] text-subtle">
        <span>Included</span>
        {room > 0n ? <span>Cap +{formatUsd(usdOf(room))}</span> : <span>{v.cap == null ? "No cap" : "Stops here"}</span>}
      </div>
      <span role="meter" aria-label="Included usage used" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(ratio(v.usage, v.included || 1n) * 100)} className="sr-only">
        {title}
      </span>
    </div>
  );
}

/** Where this month's money went: by product, then each resource (machines first). */
export function SpendBreakdown({ statement, names }: { statement: Statement | null; names: Map<string, string> }) {
  if (!statement) return null;
  const { products, resources } = spendBy(statement.lines);
  const top = products[0]?.amount ?? 0n;
  return (
    <Card title="Spend" aside={statement.lines.length ? `${resources.length} ${resources.length === 1 ? "resource" : "resources"}` : undefined}>
      {statement.lines.length === 0 ? (
        <p className="px-4 pb-4 text-[12.5px] text-subtle">Nothing used yet this month. An idle machine that has scaled to zero costs nothing.</p>
      ) : (
        <>
          <ul className="space-y-2 px-4 pb-3">
            {products.map((p) => (
              <li key={p.key} className="flex items-center gap-3 text-[12.5px]">
                <span className="w-24 shrink-0 truncate text-muted">{productLabel(p.product)}</span>
                <span className="h-1.5 flex-1 overflow-hidden rounded-full bg-fg/[0.06]">
                  <i className="block h-full min-w-[3px] rounded-full bg-fg/60" style={{ width: `${ratio(p.amount, top) * 100}%` }} />
                </span>
                <span className="w-20 text-right font-mono text-[12px] tabular-nums">{formatUsd(usdOf(p.amount))}</span>
              </li>
            ))}
          </ul>
          <table className="w-full border-t border-line text-[12.5px]">
            <thead className="sr-only">
              <tr>
                <th>Resource</th>
                <th>What</th>
                <th>Amount</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {resources.map((r) => (
                <tr key={r.key}>
                  <td className="py-2 pl-4 align-top">
                    <Resource id={r.resource} name={r.resource ? names.get(r.resource) : undefined} />
                    <span className="block text-[11px] text-subtle">{productLabel(r.product)}</span>
                    {/* A phone has no room for the What column: what it was goes under it. */}
                    <span className="block text-[11px] text-muted sm:hidden">{r.description}</span>
                  </td>
                  <td className="py-2 pr-3 align-top text-muted max-sm:hidden">{r.description}</td>
                  <td className="py-2 pr-4 text-right align-top font-mono text-[12px] tabular-nums">{formatUsd(usdOf(r.amount))}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </Card>
  );
}

/** What happens at the cap, in plain words: the same sentence wherever the cap shows. */
/** A line's resource: its name, with its id under it, or the id alone when it has no name. */
export function Resource({ id, name }: { id: string | null; name: string | undefined }) {
  if (!name) return <span className="block font-mono text-[12px]">{id}</span>;
  return (
    <>
      <span className="block text-[13px] font-medium">{name}</span>
      <span className="block font-mono text-[11px] text-subtle">{id}</span>
    </>
  );
}

export function CapWords() {
  return (
    <p className="flex gap-2 text-[12px] leading-relaxed text-muted">
      <Moon className="mt-0.5 size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
      <span>
        At the cap, machines go to sleep and nothing new starts. Nothing is deleted: raise the cap, or wait for the month to turn, and they can wake again.
      </span>
    </p>
  );
}

/**
 * The spend cap: how much overage the month may run past the included usage. Owners and admins
 * set an amount or go back to the plan's default (twice its price); free has none to set.
 */
export function SpendCap({ owner, summary, manages, onChanged }: { owner: BillingOwner; summary: BillingSummary; manages: boolean; onChanged: (s: BillingSummary) => void }) {
  const [editing, setEditing] = useState(false);
  const [amount, setAmount] = useState("");
  const { busy, error, run } = useAction(async () => {});
  const free = summary.plan === "free";
  const valid = /^\d{1,7}(\.\d{1,2})?$/.test(amount.trim());
  const save = (cap: string | null) =>
    void run("cap", async () => {
      const s = await billingApi.setCap(owner, cap);
      onChanged(s);
      setEditing(false);
    });
  const current = free ? "None" : summary.cap_usd == null ? "No cap" : formatUsd(summary.cap_usd);
  return (
    <Card id="cap" title="Spend cap" aside={!free && summary.cap_usd != null ? (summary.cap_default ? "plan default" : "set by you") : undefined}>
      <div className="space-y-3 px-4 pb-4">
        <div className="flex items-baseline gap-2">
          <span className="font-mono text-[20px] font-semibold tracking-[-0.04em] tabular-nums">{current}</span>
          {!free && summary.cap_usd != null && <span className="text-[12px] text-muted">past the included {formatUsd(summary.included_usd)}</span>}
        </div>
        {free ? (
          <p className="text-[12px] leading-relaxed text-muted">Free stops at its included usage, so there&apos;s no cap to set. A paid plan lets usage go past it at list price, up to a cap you choose.</p>
        ) : (
          <CapWords />
        )}
        {manages && !free && !editing && (
          <button
            type="button"
            className={btn}
            onClick={() => {
              setAmount(summary.cap_usd ? (Number(nanos(summary.cap_usd) / 10_000_000n) / 100).toFixed(2) : "");
              setEditing(true);
            }}
          >
            Change the cap
          </button>
        )}
        {manages && !free && editing && (
          <form
            className="rise space-y-2"
            onSubmit={(e) => {
              e.preventDefault();
              if (valid) save(amount.trim());
            }}
          >
            <label className="block space-y-1">
              <span className="block text-[11px] text-subtle">Overage allowed each month, in US dollars</span>
              <span className="flex items-center gap-2">
                <span className="relative min-w-0 flex-1">
                  <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 font-mono text-[13px] text-subtle">$</span>
                  <input
                    autoFocus
                    inputMode="decimal"
                    aria-label="Spend cap in dollars"
                    className={`${input} h-8 w-full pl-6 font-mono`}
                    value={amount}
                    onChange={(e) => setAmount(e.target.value)}
                    placeholder="200.00"
                  />
                </span>
                <button type="submit" className={`${primary} h-8`} disabled={!valid || busy !== null}>
                  {busy ? "Saving…" : "Save"}
                </button>
              </span>
            </label>
            <div className="flex flex-wrap gap-2">
              {!summary.cap_default && (
                <button type="button" className={btn} disabled={busy !== null} onClick={() => save(null)}>
                  Use the plan&apos;s default
                </button>
              )}
              <button type="button" className={btn} onClick={() => setEditing(false)}>
                Cancel
              </button>
            </div>
          </form>
        )}
        {!manages && <p className="text-[11.5px] text-subtle">Owners and admins change the cap.</p>}
        <ErrorNote error={error} />
      </div>
    </Card>
  );
}
