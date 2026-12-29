import { ArrowUpRight } from "lucide-react";
import { Fragment } from "react";
import type { BillingSummary, CheckoutPlan, Plan } from "@/lib/billing-api";
import { contract, planRows } from "@/lib/billing-view";
import { useNarrow } from "@/lib/use-narrow";
import { btn, primary } from "../ui";
import { Card } from "./billing-month";

/** What a plan's column offers the viewer: buy it, change to it in the portal, or nothing. */
export type PlanAction = { kind: "current" } | { kind: "checkout"; plan: CheckoutPlan } | { kind: "portal"; label: string } | { kind: "none"; label?: string };

/**
 * One plan's action for an account: Checkout while there's no subscription; once there is, every
 * change (up, down, cancelling to free) is the portal's. Enterprise is roll's to set up.
 */
export function planAction(p: Plan, s: Pick<BillingSummary, "plan" | "subscribed">, manages: boolean): PlanAction {
  if (p.id === s.plan) return { kind: "current" };
  if (contract(p)) return { kind: "none", label: "Talk to us" };
  if (!manages) return { kind: "none" };
  if (s.subscribed) return { kind: "portal", label: p.id === "free" ? "Cancel in portal" : "Switch in portal" };
  if (p.checkout) return { kind: "checkout", plan: p.id as CheckoutPlan };
  return { kind: "none" };
}

/**
 * Every plan side by side (`GET /v1/billing/plans`): its price, included usage, default cap and
 * its limits on machines. The current plan's column is marked; owners and admins act from the
 * row under it. On a phone each plan is a card of its own, one under another: beside the labels,
 * a phone showed a plan and a third, and Team and Scale were off the edge.
 */
export function ComparePlans({
  plans,
  summary,
  manages,
  busy,
  onCheckout,
  onPortal,
}: {
  plans: Plan[];
  summary: Pick<BillingSummary, "plan" | "subscribed">;
  manages: boolean;
  busy: string | null;
  onCheckout: (plan: CheckoutPlan) => void;
  onPortal: () => void;
}) {
  const rows = planRows(plans);
  const narrow = useNarrow();
  const current = (p: Plan) => p.id === summary.plan;
  const cell = (p: Plan) => (current(p) ? "bg-fg/[0.03]" : "");
  const name = (p: Plan) => (
    <span className="flex items-center gap-1.5 text-[13.5px] font-semibold tracking-[-0.02em]">
      {p.name}
      {current(p) && (
        <span className="flex items-center gap-1 text-[12px] font-medium text-accent">
          <i aria-hidden className="size-1.5 rounded-full bg-accent" />
          Current
        </span>
      )}
    </span>
  );
  const action = (p: Plan) => {
    const a = planAction(p, summary, manages);
    return a.kind === "current" ? (
      <span className="text-[12px] text-muted">Your plan</span>
    ) : a.kind === "checkout" ? (
      <button type="button" className={`${primary} h-8 text-[12.5px]`} disabled={busy !== null} onClick={() => onCheckout(a.plan)}>
        {busy === `checkout:${a.plan}` ? "Opening…" : `Choose ${p.name}`}
      </button>
    ) : a.kind === "portal" ? (
      <button type="button" className={`${btn} h-8`} disabled={busy !== null} onClick={onPortal}>
        {a.label} <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
      </button>
    ) : a.label ? (
      <span className="text-[12px] text-muted">{a.label}</span>
    ) : null;
  };
  return (
    <Card id="plans" title="Compare plans" aside="list prices, no discounts">
      {narrow ? (
        <ul className="divide-y divide-line border-t border-line">
          {plans.map((p, i) => (
            <li key={p.id} className={`px-4 py-3 ${cell(p)}`}>
              <div className="flex min-h-8 items-center justify-between gap-3">
                {name(p)}
                {action(p)}
              </div>
              <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-[12.5px]">
                {rows.map((r) => (
                  <Fragment key={r.label}>
                    <dt className="text-muted">{r.label}</dt>
                    <dd className={`text-right font-mono text-[12px] tabular-nums ${r.values[i] === "—" || r.values[i] === "Per contract" ? "text-subtle" : ""}`}>{r.values[i]}</dd>
                  </Fragment>
                ))}
              </dl>
            </li>
          ))}
        </ul>
      ) : (
        <div className="scroll-fade-x overflow-x-auto border-t border-line">
          <table className="w-full min-w-[720px] border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className="sticky left-0 z-10 w-44 bg-canvas py-3 pr-4 text-left align-bottom text-[12px] font-medium text-subtle">Plan</th>
                {plans.map((p) => (
                  <th key={p.id} scope="col" className={`px-3 py-3 text-left align-bottom ${cell(p)}`}>
                    {name(p)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.label} className="border-t border-line">
                  <th scope="row" className="sticky left-0 z-10 bg-canvas py-2 pr-4 text-left font-normal text-muted">
                    {r.label}
                  </th>
                  {r.values.map((v, i) => (
                    <td key={plans[i].id} className={`px-3 py-2 font-mono text-[12px] whitespace-nowrap tabular-nums ${cell(plans[i])} ${v === "—" || v === "Per contract" ? "text-subtle" : ""}`}>
                      {v}
                    </td>
                  ))}
                </tr>
              ))}
              <tr className="border-t border-line">
                <th scope="row" className="sticky left-0 z-10 bg-canvas py-3 pr-4" />
                {plans.map((p) => (
                  <td key={p.id} className={`px-3 py-3 ${cell(p)}`}>
                    {action(p)}
                  </td>
                ))}
              </tr>
            </tbody>
          </table>
        </div>
      )}
      <p className="max-w-3xl py-4 text-[12.5px] leading-relaxed text-subtle">
        A plan&apos;s price comes back as included usage on any roll product. Past it, usage is list price up to your spend cap. A machine
        that&apos;s asleep or stopped uses only its disk, and that&apos;s free up to the amount above. Past it, disk is list price. Paid plans start through Stripe Checkout; changing or
        cancelling one is in Stripe&apos;s billing portal. A machine&apos;s disk also depends on its memory: up to 64 GB with 4 GB of memory or less, 128 GB with 8 GB, and 256 GB with 16 GB or more.
      </p>
    </Card>
  );
}
