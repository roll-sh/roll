import { HorizonMark } from "@roll/brand";
import { AlertTriangle, ArrowUpRight, CreditCard, Moon } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { useSigninHref } from "@/lib/signin-href";
import { billingApi, formatUsd, type BillingOwner, type BillingSummary, type CheckoutPlan, type Plan, type PlansAndPrices, type Statement } from "@/lib/billing-api";
import { refreshBilling } from "@/lib/billing-summary";
import { ciMinutes, hasStatement, INTERNAL_WHY, isInternal, monthName, monthsBefore, orgSaid, planLabel, planRows } from "@/lib/billing-view";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { ApiError } from "@/lib/roll-api";
import { useAction } from "../code/shared";
import { Portrait } from "../repo/avatar";
import { LoadFailed } from "../loading";
import { btn, Connecting, EmptyPanel, ErrorNote, LoadError } from "../ui";
import { Card, SpendCap, ThisMonth } from "./billing-month";
import { SpendBreakdown, SpendByOrg, SpendDays } from "./billing-spend";
import { useMachineNames } from "./machine-names";
import { Statements } from "./billing-statements";
import { ComparePlans } from "./compare-plans";
import { useFollowScope } from "@/lib/org-scope";

/** How many past months the statements list reads. */
const PAST_MONTHS = 12;

/** Back from Checkout before Stripe's webhook: the summary read again this often, this many times. */
const CHECKOUT_EVERY_MS = 2000;
const CHECKOUT_READS = 15;

/** Where Checkout and the portal go: a module object, so tests watch it instead of leaving the page. */
export const leave = { to: (url: string) => window.location.assign(url) };

type Loaded =
  | { status: "loading" }
  | { status: "off" }
  | { status: "missing" }
  | { status: "error"; error: string }
  | { status: "ready"; plans: PlansAndPrices; summary: BillingSummary; org: Org | null; manages: boolean };

/**
 * An account's billing (docs/billing.md): an org's at `/dashboard/orgs/<org>/billing`, the signed-in
 * person's own at `/dashboard/settings/billing`. Everyone who reaches it reads the plan and this month;
 * owners and admins (and a person for their own) also see where the money went, the statements,
 * and change the plan and the cap. The API decides either way.
 */
export function BillingPage({ owner }: { owner: BillingOwner }) {
  const session = useSession();
  const signin = useSigninHref();
  const [state, setState] = useState<Loaded>({ status: "loading" });
  const key = owner === "me" ? "me" : owner.org;

  const load = useCallback(async () => {
    try {
      const org = owner === "me" ? null : await orgsApi.get(owner.org);
      const [plans, summary] = await Promise.all([billingApi.plans(), billingApi.summary(owner)]);
      setState({ status: "ready", plans, summary, org, manages: owner === "me" || managesOrg(org?.role) });
    } catch (e) {
      if (e instanceof ApiError && (e.code === "billing_off" || e.status === 503)) setState({ status: "off" });
      else if (e instanceof ApiError && e.status === 404) setState({ status: "missing" });
      else setState({ status: "error", error: e instanceof Error ? e.message : String(e) });
    }
    // `key` names the owner; the object itself is new on every render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  useEffect(() => {
    if (owner === "me" && session.status !== "signed_in") return;
    void load();
  }, [load, owner, session.status]);
  // Whose billing this is is the context: the sidebar's spend card and Home follow it here.
  useFollowScope(state.status !== "ready" ? null : owner === "me" ? "me" : (state.org?.id ?? null));

  if (owner === "me" && (session.status === "anonymous" || session.status === "offline")) {
    return (
      <Frame title="Billing" lead="Your own plan and usage.">
        <EmptyPanel>
          <Link href={signin} className="text-accent hover:underline">
            Sign in
          </Link>{" "}
          to see your billing.
        </EmptyPanel>
      </Frame>
    );
  }
  if (state.status === "loading") return <Frame title="Billing">{<Connecting shape="detail" label="Loading billing…" />}</Frame>;
  if (state.status === "off") return <Frame title="Billing">{<NotSetUp />}</Frame>;
  if (state.status === "missing") return <Frame title="Billing">{<LoadFailed what="Billing" error={owner === "me" ? "roll couldn't find your account's billing." : "roll couldn't find this org. It may be gone, or you're not in it any more."} onRetry={() => void load()} />}</Frame>;
  if (state.status === "error")
    return (
      <Frame title="Billing">
        <div className="rounded-xl border border-line bg-panel">
          <LoadError what="billing" error={state.error} onRetry={() => void load()} />
        </div>
      </Frame>
    );
  return <Ready owner={owner} {...state} onSummary={(summary) => setState({ ...state, summary })} />;
}

function Ready({
  owner,
  plans,
  summary,
  org,
  manages,
  onSummary,
}: {
  owner: BillingOwner;
  plans: PlansAndPrices;
  summary: BillingSummary;
  org: Org | null;
  manages: boolean;
  onSummary: (s: BillingSummary) => void;
}) {
  const [now] = useState(() => Date.now());
  // Its machines by name on its lines (they're its sandboxes), for the people who see the lines.
  const session = useSession();
  const names = useMachineNames(!manages ? null : owner === "me" ? (session.status === "signed_in" ? session.user.handle : null) : owner.org);
  const [current, setCurrent] = useState<Statement | null>(null);
  const [currentError, setCurrentError] = useState<string | null>(null);
  const [past, setPast] = useState<Statement[] | null>(null);
  /** Past months whose read failed: the list says so rather than reading as fewer months. */
  const [pastFailed, setPastFailed] = useState(0);
  const [reads, setReads] = useState(0);
  const { busy, error, run } = useAction(async () => {});
  // Back from Stripe's Checkout (`?checkout=done`): Stripe's webhook can land after the person
  // does, so until the plan says subscribed it's read again for a while. Said either way.
  const [paid] = useState(() => typeof window !== "undefined" && new URLSearchParams(window.location.search).get("checkout") === "done");
  useEffect(() => {
    if (!paid) return;
    window.history.replaceState(window.history.state, "", window.location.pathname);
  }, [paid]);
  useEffect(() => {
    if (!paid || summary.subscribed) return;
    let tries = 0;
    const t = setInterval(() => {
      if (++tries > CHECKOUT_READS) return clearInterval(t);
      billingApi.summary(owner).then((s) => s.subscribed && onSummary(s), () => {});
    }, CHECKOUT_EVERY_MS);
    return () => clearInterval(t);
    // `owner` is new each render; its key is the account.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paid, summary.subscribed]);

  useEffect(() => {
    if (!manages) return;
    let live = true;
    // A month with nothing in it is a 200 with no lines: an error is a read that failed, said as one.
    billingApi.statement(owner, summary.period).then(
      (s) => live && (setCurrent(s), setCurrentError(null)),
      (e) => live && (setCurrent(null), setCurrentError(e instanceof Error ? e.message : String(e))),
    );
    // Months the account has anything for: settled ones, or ones with lines.
    Promise.all(monthsBefore(summary.period, PAST_MONTHS).map((p) => billingApi.statement(owner, p).then((s): Statement | undefined => s, () => undefined))).then((all) => {
      if (!live) return;
      setPast(all.filter((s): s is Statement => !!s && hasStatement(s)));
      setPastFailed(all.filter((s) => !s).length);
    });
    return () => {
      live = false;
    };
    // A change of cap or plan reads the month again (`summary`).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [manages, summary, reads]);
  const readAgain = () => setReads((n) => n + 1);

  const plan = plans.plans.find((p) => p.id === summary.plan);
  const checkout = (p: CheckoutPlan) => void run(`checkout:${p}`, async () => leave.to((await billingApi.checkout(owner, p)).url));
  const portal = () => void run("portal", async () => leave.to((await billingApi.portal(owner)).url));
  const changed = (s: BillingSummary) => {
    onSummary(s);
    void refreshBilling();
  };
  const name = org ? org.display_name || org.name : "Your account";
  // roll's own: free, never charged, nothing to buy or cap. Its usage and statements still show.
  const internal = isInternal(summary);
  // Another org pays: nothing to buy, pay or cap here.
  const paidFor = summary.paid_for;

  return (
    <Frame
      title="Billing"
      lead={org ? `${name}'s plan, this month's usage and its statements.` : "Your own plan, this month's usage and your statements. Organisations are billed on their own."}
      who={org ? <Portrait name={org.name} size={36} org /> : null}
      aside={org && <Link href={`/${org.name}?tab=settings`} className="text-[12.5px] text-muted hover:text-fg">Organisation settings</Link>}
    >
      {paid && (
        <p role="status" className="rise mb-3 rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          {summary.subscribed ? `You're on ${summary.plan_name} now.` : "Payment taken. The plan changes here as soon as Stripe tells roll, usually within seconds."}
        </p>
      )}
      {!internal && !paidFor && <States summary={summary} now={now} manages={manages} onPortal={portal} />}
      <div className="grid items-start gap-x-16 gap-y-12 lg:grid-cols-12">
        <div className="flex min-w-0 flex-col gap-12 lg:col-span-8">
          <ThisMonth summary={summary} now={now} />
          <SpendByOrg summary={summary} />
          <SpendDays owner={owner} account={summary.account} />
          {manages ? (
            <>
              {currentError ? (
                <Card title="Where it went">
                  <LoadFailed what="This month's spend" error={currentError} onRetry={readAgain} />
                </Card>
              ) : (
                <SpendBreakdown statement={current} names={names} />
              )}
              <Statements statements={past} failed={pastFailed} onRetry={readAgain} names={names} />
            </>
          ) : (
            <p className="text-[13px] text-muted">
              {name}&apos;s owners and admins see where the money goes and its statements, and change its plan and cap.
            </p>
          )}
        </div>
        <div className="flex min-w-0 flex-col gap-12 lg:col-span-4">
          {paidFor ? (
            <PaidPlanCard name={name} summary={summary} manages={manages} org={org?.name} />
          ) : internal ? (
            <InternalPlanCard summary={summary} />
          ) : (
            <>
              <PlanCard plan={plan} summary={summary} manages={manages} busy={busy} onPortal={portal} />
              <SpendCap owner={owner} summary={summary} manages={manages} onChanged={changed} />
            </>
          )}
        </div>
      </div>
      <ErrorNote error={error} />
      {!internal && !paidFor && (
        <div className="mt-12">
          <ComparePlans plans={plans.plans} summary={summary} manages={manages} busy={busy} onCheckout={checkout} onPortal={portal} />
        </div>
      )}
    </Frame>
  );
}

/** The page's heading and column. */
function Frame({ title, lead, who, aside, children }: { title: string; lead?: string; who?: React.ReactNode; aside?: React.ReactNode; children: React.ReactNode }) {
  return (
    <div className="mx-auto w-full">
      <header className="mb-8 flex flex-wrap items-end gap-x-4 gap-y-2">
        <div className="flex min-w-0 flex-1 items-center gap-3">
          {who}
          <div className="min-w-0">
            <h1 className="text-[22px] leading-[1.3] font-semibold tracking-[-0.035em]">{title}</h1>
            {lead && <p className="mt-1 text-[13.5px] text-muted">{lead}</p>}
          </div>
        </div>
        {aside}
      </header>
      {children}
    </div>
  );
}

/** The plan as it stands: what it costs, what it includes, its main limits; the portal for a subscription. */
function PlanCard({ plan, summary, manages, busy, onPortal }: { plan: Plan | undefined; summary: BillingSummary; manages: boolean; busy: string | null; onPortal: () => void }) {
  const limits = plan ? planRows([plan]).filter((r) => ["Free while asleep", "Machines awake", "Machines", "Largest shared", "Largest VM", "Largest disk"].includes(r.label)) : [];
  return (
    <Card title="Plan" aside={summary.custom ? "terms set by roll" : summary.subscribed ? "via Stripe" : undefined}>
      <div>
        <div className="flex items-baseline justify-between gap-3">
          <span className="text-[20px] font-[560] tracking-[-0.035em]">{summary.plan_name}</span>
          <span className="text-[13.5px] text-muted tabular-nums">{summary.plan === "enterprise" ? "per contract" : `${formatUsd(summary.price_usd)} / mo`}</span>
        </div>
        <p className="mt-1 text-[12.5px] leading-relaxed text-muted">
          {summary.plan === "free"
            ? `Includes ${formatUsd(summary.included_usd)} of usage a month, about 20 awake hours of a small machine. It stops there.`
            : `Comes with ${formatUsd(summary.price_usd)} of usage on any product each month, then list price up to your spend cap. Plans run from the 1st: a month you join or change plans in comes with what you paid for it.`}
        </p>
        {limits.length > 0 && (
          <dl className="mt-4 space-y-2 border-t border-line pt-4 text-[13px]">
            <div className="flex justify-between gap-3">
              <dt className="text-muted">{summary.ci.free_minutes > 0 ? "Free CI minutes used" : "CI minutes used"}</dt>
              <dd className="tabular-nums">{ciMinutes(summary)}</dd>
            </div>
            {limits.map((r) => (
              <div key={r.label} className="flex justify-between gap-3">
                <dt className="text-muted">{r.label}</dt>
                <dd className="tabular-nums">{r.values[0]}</dd>
              </div>
            ))}
          </dl>
        )}
        {manages && (
          <div className="mt-4 flex flex-wrap gap-2">
            <a href="#plans" className={btn}>
              {summary.plan === "free" ? "Upgrade" : "Change plan"}
            </a>
            {summary.subscribed && (
              <button type="button" className={btn} disabled={busy !== null} onClick={onPortal}>
                <CreditCard className="size-3.5" strokeWidth={1.5} /> {busy === "portal" ? "Opening…" : "Payment and invoices"}
                <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
              </button>
            )}
          </div>
        )}
      </div>
    </Card>
  );
}

/** The plan of an org another one pays for (docs/orgs.md, "Affiliated organisations"): that one's. */
function PaidPlanCard({ name, summary, manages, org }: { name: string; summary: BillingSummary; manages: boolean; org?: string }) {
  const payer = summary.paid_by;
  const who = payer ? orgSaid(payer) : "another organisation";
  return (
    <Card title="Plan">
      <div>
        <div className="flex items-center gap-3">
          {payer?.name && <Portrait name={payer.name} size={28} org />}
          <span className="min-w-0 truncate text-[20px] font-[560] tracking-[-0.035em]">{payer ? `${who} pays` : "Paid for"}</span>
        </div>
        <p className="mt-2 text-[12.5px] leading-relaxed text-pretty text-muted">
          {name} is affiliated with {who} and on its {summary.plan_name} plan. The plan&apos;s limits, its included usage and its spend cap are shared by everything {payer ? who : "it"} pays for.
        </p>
        {summary.capped && <p className="mt-2 text-[12.5px] leading-relaxed text-danger">The spend cap is reached, so machines are asleep. Nothing is deleted. {payer ? `${who}'s owners and admins` : "Whoever pays"} can raise it.</p>}
        {manages && payer && org && (
          <Link href={`/${org}?tab=settings#affiliated`} className={`${btn} mt-4`}>
            How they&apos;re affiliated
          </Link>
        )}
      </div>
    </Card>
  );
}

/** roll's own plan: free, and why it's roll's own. Nothing to buy, pay or cap. */
function InternalPlanCard({ summary }: { summary: BillingSummary }) {
  return (
    <Card title="Plan" aside={summary.internal ? INTERNAL_WHY[summary.internal] : undefined}>
      <div>
        <div className="flex items-baseline justify-between gap-3">
          <span className="text-[20px] font-[560] tracking-[-0.035em]">{planLabel(summary)}</span>
          <span className="text-[13.5px] text-muted tabular-nums">{formatUsd("0")} / mo</span>
        </div>
        <p className="mt-1 text-[12.5px] leading-relaxed text-muted">
          roll&apos;s own: never charged, no spend cap and no plan limits. Usage is still counted at list price, so you can see what it would cost.
        </p>
      </div>
    </Card>
  );
}

/** What needs saying before anything else: a payment that failed, a plan that hasn't started, at the cap. */
function States({ summary, now, manages, onPortal }: { summary: BillingSummary; now: number; manages: boolean; onPortal: () => void }) {
  const notes: { key: string; tone: "danger" | "quiet"; icon: React.ReactNode; title: string; body: string; act?: React.ReactNode }[] = [];
  if (summary.past_due_since != null) {
    notes.push({
      key: "past_due",
      tone: "danger",
      icon: <AlertTriangle className="size-4" strokeWidth={1.5} />,
      title: "A payment failed: this account is on Free's limits",
      body: "An invoice isn't paid, so machines past Free's limits are asleep. Nothing is deleted. Pay it, and everything is back within seconds.",
      act: manages ? (
        <button type="button" onClick={onPortal} className={btn}>
          Pay in the portal <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
        </button>
      ) : undefined,
    });
  }
  if (summary.starts) {
    notes.push({
      key: "starts",
      tone: "quiet",
      icon: <CreditCard className="size-4" strokeWidth={1.5} />,
      title: `${summary.plan_name} starts on 1 ${monthName(summary.starts)}`,
      body: "Too little of this month was left to charge for, so the plan starts with the next one. Until then this account has Free's limits.",
    });
  }
  // (A payment that failed is why it's held, whatever it used.)
  if (summary.capped && summary.past_due_since == null && !summary.starts) {
    // Free has no cap to raise: it stops at its included usage, and a paid plan goes past it.
    const free = summary.plan === "free";
    notes.push({
      key: "capped",
      tone: "quiet",
      icon: <Moon className="size-4" strokeWidth={1.5} />,
      title: free ? "Free's included usage is used up: machines are asleep" : "At the spend cap: machines are asleep",
      body: free
        ? "This month's usage reached what free includes, so machines went to sleep and nothing new starts. Nothing was deleted. A paid plan goes past it at list price, up to a cap you choose; or they wake when the month turns."
        : "This month's usage reached the included amount plus the cap, so machines went to sleep and nothing new starts. Nothing was deleted. Raise the cap, or wait for the month to turn, and they can wake again.",
      act: manages ? (
        <a href={free ? "#plans" : "#cap"} className={btn}>
          {free ? "Upgrade" : "Raise the cap"}
        </a>
      ) : undefined,
    });
  }
  if (!notes.length) return null;
  return (
    // The list is the live region: a `status` role on an item would take its place as an item.
    <div role="status">
      <ul className="mb-3 space-y-2">
        {notes.map((n) => (
          <li key={n.key} className={`rise flex flex-wrap items-start gap-3 rounded-xl border px-4 py-3 ${n.tone === "danger" ? "border-danger/40 bg-danger/[0.06]" : "border-line-2 bg-panel"}`}>
            <span className={`mt-0.5 ${n.tone === "danger" ? "text-danger" : "text-muted"}`}>{n.icon}</span>
            {/* Room for the words before the action: on a phone the button goes under them. */}
            <span className="min-w-0 flex-1 basis-60">
              <span className="block text-[13px] font-medium">{n.title}</span>
              <span className="block text-[12.5px] leading-relaxed text-muted">{n.body}</span>
            </span>
            {n.act}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Billing isn't on here (503 `billing_off`): said calmly, with what turns it on for whoever runs roll. */
function NotSetUp() {
  return (
    <EmptyPanel>
      <HorizonMark state="sleep" size={36} />
      <h2 className="text-[15px] font-medium">Billing isn&apos;t set up on this server</h2>
      <p className="max-w-lg text-[13px] leading-relaxed text-muted">
        Everything here runs without a plan. Whoever runs this roll turns billing on with Stripe keys (<span className="font-mono text-[12px]">ROLL_STRIPE_SECRET_KEY</span> and{" "}
        <span className="font-mono text-[12px]">ROLL_STRIPE_WEBHOOK_SECRET</span>); docs/billing.md has the rest.
      </p>
    </EmptyPanel>
  );
}
