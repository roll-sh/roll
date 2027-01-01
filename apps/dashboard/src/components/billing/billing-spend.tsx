import { CirclePlay, Laptop, Package } from "lucide-react";
import { useMemo, useState } from "react";
import { billingApi, billingPage, formatUsd, type BillingOwner, type BillingSummary, type Statement } from "@/lib/billing-api";
import { Link } from "../link";
import { Portrait } from "../repo/avatar";
import { nameOf, nanos, orgSaid, ratio, spendBy, usdOf, type SpendRow } from "@/lib/billing-view";
import { kindOfProduct, productSaid } from "@/lib/home-money";
import { useKnown } from "@/lib/known";
import { Chart, type Reading } from "../resource/chart";
import { colourOf, Face } from "../resource/face";
import type { Series } from "../resource/numbers";
import { money } from "../resource/spend";
import { Part } from "../workspace/home-parts";
import { Card } from "./billing-month";

const DAY = 86_400;
const SPEND: Reading[] = [{ key: "spend", name: "Spend", read: (v) => [money(v)], axis: (v) => money(v), whole: true }];

/** What was used a day at list price, over the last 30. Not there while there was nothing. */
export function SpendDays({ owner, account }: { owner: BillingOwner; account: string }) {
  const heard = useKnown(`/v1/billing/${account}/days`, { read: () => billingApi.days(owner) });
  const { value: got, error, at, again } = heard;
  const series = useMemo((): Series | undefined => {
    if (!got) return;
    const spend = got.usd.map(Number);
    const from = got.start * DAY;
    return { range: "30d", step_s: DAY, from, to: from + spend.length * DAY, awake: spend.map(() => 1), series: { spend }, totals: { spend: spend.reduce((a, b) => a + b, 0) } };
  }, [got]);
  // Less than a cent is no spend yet.
  if (series && (series.totals?.spend ?? 0) < 0.005) return null;
  return (
    <Card title="Last 30 days" aside="at list price">
      <div className="[container:rb/inline-size] [--kind:var(--accent)] [&_.rc-chart]:min-h-0! @max-[675px]:[&_.rc-chart]:grid-rows-[auto_180px]! @min-[676px]:[&_.rc-chart]:h-[220px]">
        <Chart of={{ value: series, error: series ? undefined : error, at, again }} readings={SPEND} pick={() => {}} />
      </div>
    </Card>
  );
}

const ICON = { ci: CirclePlay, packages: Package } as Record<string, typeof Laptop | undefined>;
/** The product's logo in its colour, as on Home. */
function Mark({ product }: { product: string }) {
  const kind = kindOfProduct(product);
  const Icon = ICON[product] ?? Laptop;
  return kind ? <Face kind={kind} size={17} /> : <Icon aria-hidden className="size-[17px] shrink-0 text-muted" strokeWidth={1.5} />;
}

/** What each org on its bill used this month (docs/orgs.md, "Affiliated organisations"): its own, then the ones it pays for. */
export function SpendByOrg({ summary }: { summary: BillingSummary }) {
  const { orgs } = summary;
  if (!orgs.length) return null;
  const most = orgs.reduce((m, o) => (nanos(o.usage_usd) > m ? nanos(o.usage_usd) : m), 0n);
  const row = "-mx-2 flex items-center gap-3 rounded-lg px-2 py-2 text-[13.5px]";
  return (
    <Card title="By organisation" aside="this month">
      <ul className="space-y-0.5">
        {orgs.map((o) => {
          const inside = (
            <>
              {o.name ? <Portrait name={o.name} size={20} org /> : <span aria-hidden className="size-5 shrink-0 rounded-[24%] bg-fg/[0.07]" />}
              <span className="w-[150px] shrink-0 truncate font-medium max-sm:w-[104px]">{orgSaid(o)}</span>
              <Part part={ratio(nanos(o.usage_usd), most)} color="var(--accent)" />
              <span className="w-20 shrink-0 text-right font-medium tabular-nums">{formatUsd(o.usage_usd)}</span>
            </>
          );
          return (
            <li key={o.account ?? "others"}>
              {o.name && o.account !== summary.account ? (
                <Link href={billingPage({ org: o.name })} className={`${row} outline-none transition-colors duration-150 hover:bg-fg/[0.03] focus-visible:ring-2 focus-visible:ring-accent/60`}>
                  {inside}
                </Link>
              ) : (
                <div className={row}>{inside}</div>
              )}
            </li>
          );
        })}
      </ul>
    </Card>
  );
}

/** How many of a product's own lines show before "Show all". */
const FEW = 5;

/** Where this month's money went: each product, the dearest first, and what it was spent on by name. */
export function SpendBreakdown({ statement, names }: { statement: Statement | null; names: Map<string, string> }) {
  if (!statement) return null;
  const { products, resources } = spendBy(statement.lines);
  const top = products[0]?.amount ?? 0n;
  return (
    <Card title="Where it went">
      {statement.lines.length === 0 ? (
        <p className="text-[13px] text-muted">Nothing used yet this month. A machine costs nothing while it sleeps.</p>
      ) : (
        <ul className="space-y-5">
          {products.map((p) => {
            const kind = kindOfProduct(p.product);
            return (
              <li key={p.key}>
                <div className="flex items-center gap-3 text-[13.5px]">
                  <Mark product={p.product} />
                  <span className="w-[136px] shrink-0 truncate font-medium">{productSaid(p.product)}</span>
                  <Part part={ratio(p.amount, top)} color={kind && colourOf(kind)} />
                  <span className="w-20 shrink-0 text-right font-medium tabular-nums">{formatUsd(usdOf(p.amount))}</span>
                </div>
                <Lines of={resources.filter((r) => r.product === p.product)} names={names} />
              </li>
            );
          })}
        </ul>
      )}
    </Card>
  );
}

/** What a product was spent on. The ones nobody has a name for any more are one line. */
function Lines({ of, names }: { of: SpendRow[]; names: Map<string, string> }) {
  const [all, setAll] = useState(false);
  const named = of.flatMap((r) => {
    const name = nameOf(r, names);
    return name ? [{ ...r, name }] : [];
  });
  const rest = of.filter((r) => !nameOf(r, names));
  // Nothing in it is told apart (SQLite's databases, an owner's packages, only computers that are gone): the product's own line said it.
  if (!named.length || (named.length === 1 && !rest.length && ["sqlite", "mysql", "packages"].includes(named[0].product))) return null;
  const shown = all || named.length <= FEW + 1 ? named : named.slice(0, FEW);
  return (
    <ul className="mt-2 space-y-1.5 pl-[29px] text-[13px] text-muted">
      {shown.map((r) => (
        <li key={r.key} className="flex items-baseline gap-3">
          <span className="min-w-0 truncate text-soft">{r.name}</span>
          {r.product === "machines" && <span className="min-w-0 truncate text-[12.5px] text-subtle max-sm:hidden">{r.description}</span>}
          <span className="ml-auto shrink-0 tabular-nums">{formatUsd(usdOf(r.amount))}</span>
        </li>
      ))}
      {shown.length < named.length && (
        <li>
          <button type="button" onClick={() => setAll(true)} className="rounded text-muted outline-none hover:text-fg focus-visible:text-fg focus-visible:underline">
            Show all {named.length}
          </button>
        </li>
      )}
      {rest.length > 0 && (
        <li className="flex items-baseline gap-3">
          <span className="min-w-0 truncate">{rest.length === 1 ? "1 that isn't in your list" : `${rest.length} that aren't in your list`}</span>
          <span className="ml-auto shrink-0 tabular-nums">{formatUsd(usdOf(rest.reduce((sum, r) => sum + r.amount, 0n)))}</span>
        </li>
      )}
    </ul>
  );
}
