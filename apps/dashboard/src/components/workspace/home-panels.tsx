import { useRef, type CSSProperties } from "react";
import { ArrowRight, ArrowUpRight, Laptop } from "lucide-react";
import { Link } from "@/components/link";
import { inCents, kindOfProduct, productSaid, type Money } from "@/lib/home-money";
import { fleet, mapBox, tally, viewsOf, type Tally } from "@/lib/home-overview";
import { NOTHING, type Waiting } from "@/lib/home-waiting";
import type { Logo } from "@/lib/logos";
import type { ListedProject } from "@/lib/project-list";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import { RESOURCE_KINDS, type ResourceKind, type WorkspaceProject } from "@/lib/workspace-api";
import { CARD_H, CARD_W, KIND_LABEL, KIND_PRODUCT, missing, monthOf, resourceKey, type ResourceState, type ResourceView } from "@/lib/workspace-resources";
import type { WorkspaceState } from "@/lib/workspace-store";
import { formatUsd, type BillingSummary } from "@/lib/billing-api";
import type { ContextBilling } from "@/lib/billing-summary";
import { isInternal, monthView, planLabel } from "@/lib/billing-view";
import { UsageMeter } from "../billing/billing-month";
import { cardHref, openHref } from "../resource/address";
import { AllOf } from "../resource/all-of";
import { colourOf, Face } from "../resource/face";
import { opensPage } from "../resource/page";
import { money } from "../resource/spend";
import { Part, Section } from "./home-parts";
import { ProjectIcon } from "./project-icon";
import { ProjectState } from "./project-row";
import { few } from "./settings/words";
import { Skeleton } from "../loading";
import { useToFix } from "./to-fix";

const DOT: Record<keyof Omit<Tally, "total">, string> = { running: "bg-ok", asleep: "bg-subtle", failing: "bg-danger" };
const STATES = ["running", "asleep", "failing"] as const;

/** "● 4 running ● 1 asleep": a tally in words, each state with its dot. */
export function TallyWords({ t }: { t: Tally }) {
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-0.5">
      {STATES.filter((s) => t[s] > 0).map((s) => (
        <span key={s} className={`flex items-center gap-1.5 ${s === "failing" ? "text-danger" : ""}`}>
          <i aria-hidden className={`size-1.5 rounded-full ${DOT[s]}`} />
          {t[s]} {s}
        </span>
      ))}
    </span>
  );
}

// ── projects ──

/** How many different things a row shows. */
const MOST = 8;

const amount = (cents: number) => money(cents / 100);
/** Room for the longest of them, so what stands before a column of amounts is straight. A comma is half a digit. */
const asWide = (all: number[]) => ({ "--sum": `${Math.max(...all.map(amount).map((said) => said.length - (said.match(/[.,]/g)?.length ?? 0) / 2))}ch` }) as CSSProperties;

/** What a project's row says first: what's broken in it and what waits for the viewer's yes in its secrets, counted as its header does (a dot until all of it was asked), else what its row in the sidebar says. */
function Signs({ project, staged, waits }: { project: WorkspaceProject; staged: number; waits: Waiting }) {
  const { list: broken, counted } = useToFix()(project.id);
  if (broken.length)
    return (
      <>
        <i className="size-1.5 rounded-full bg-danger" title={counted ? undefined : "Something needs fixing"} />
        <span className={counted ? "text-danger" : "sr-only"}>{counted ? `${broken.length} to fix` : "Something needs fixing"}</span>
      </>
    );
  if (waits.asks.length)
    return (
      <>
        <i className="size-1.5 rounded-full bg-accent" />
        <span className="text-fg/80">{waits.asks.length} waiting</span>
      </>
    );
  return <ProjectState project={project} staged={staged} waits={waits} />;
}

/** Every project there is, in the sidebar's order: what's in it, how that is and what it cost this month. What cost something in none of them is the last row, so the rows are the month's total. */
export function ProjectsPanel({ listed, needs, ws, spent }: { listed: ListedProject[]; needs: ReadonlyMap<string, Waiting>; ws: WorkspaceState; spent: Money | null | undefined }) {
  const toFix = useToFix();
  if (!listed.length) return null;
  return (
    <Section title="Projects" order="-order-2" aside={spent?.month || spent?.late ? "This month so far" : undefined}>
      <ul style={asWide([...(spent?.projects.values() ?? []), spent?.outside.cents ?? 0])}>
        {listed.map(({ project: p, whose }) => {
          const t = tally(viewsOf(p, ws.inventory));
          const logos = [...new Map(p.resources.map((r) => [ws.inventory.get(resourceKey(r))?.logo ?? r.kind, { kind: r.kind, logo: ws.inventory.get(resourceKey(r))?.logo }] as [string, { kind: ResourceKind; logo?: Logo }])).values()];
          const cents = spent?.projects.get(p.id) ?? 0;
          return (
            <li key={p.id} className="border-t border-line">
              <Link href={`/dashboard/projects/${p.id}`} className="-mx-3 flex min-h-14 items-center gap-3 rounded-lg px-3 py-2 text-[13.5px] transition-colors duration-150 hover:bg-fg/[0.04]">
                <ProjectIcon project={p} className="size-7" />
                <span className="min-w-0 flex-1 leading-[19px] wrap-anywhere @2xl:w-40 @2xl:flex-none @3xl:w-52">
                  <span className="font-medium">{p.name}</span>
                  {whose && <span className="ml-1.5 text-[12.5px] text-subtle">{whose.label}</span>}
                </span>
                {/* Those there's no room for wrap out of sight. */}
                <span className="hidden h-4 min-w-0 flex-1 flex-wrap items-center gap-2.5 overflow-hidden @2xl:flex">
                  {logos.slice(0, MOST).map((l) => (
                    <span key={l.logo ?? l.kind} title={l.logo ? undefined : KIND_LABEL[l.kind]}>
                      <Face {...l} size={16} />
                    </span>
                  ))}
                  {logos.length > MOST && <span className="text-[12px] text-subtle">+{logos.length - MOST}</span>}
                </span>
                <span className="flex shrink-0 items-center gap-3 text-[12.5px] whitespace-nowrap text-muted">
                  <span className="flex items-center gap-1.5">
                    <Signs project={p} staged={(ws.staged[p.id] ?? []).length} waits={needs.get(p.id) ?? NOTHING} />
                  </span>
                  {p.resources.length === 0 ? <span className="text-subtle">Empty</span> : t.total > 0 && <span className="max-sm:hidden"><TallyWords t={toFix(p.id).list.length ? { ...t, failing: 0 } : t} /></span>}
                </span>
                <span className="w-[max(62px,var(--sum))] shrink-0 text-right tabular-nums">
                  {spent?.late?.projects.has(p.id) ? <Skeleton className="ml-auto h-3.5 w-12" /> : cents ? amount(cents) : spent?.unsure.has(p.id) && <span title="What it cost isn't known here" className="text-subtle">–</span>}
                </span>
              </Link>
            </li>
          );
        })}
        {!!spent?.outside.cents && (
          <li className="flex h-12 items-center gap-3 border-t border-line text-[13px] text-muted">
            <span className="min-w-0 flex-1 truncate">
              Not in a project <span className="ml-1.5 text-subtle">{few(spent.outside.products.map(productSaid))}</span>
            </span>
            <span className="w-[max(62px,var(--sum))] shrink-0 text-right tabular-nums">{amount(spent.outside.cents)}</span>
          </li>
        )}
      </ul>
    </Section>
  );
}

const MAP_FILL: Record<ResourceState, string> = { online: "fill-ok", idle: "fill-subtle", starting: "fill-accent", failed: "fill-danger", missing: "fill-subtle", off: "fill-subtle", closed: "fill-subtle" };

/**
 * A project's canvas, small: every card where it sits on the canvas (the same positions the
 * canvas draws), its logo and its state's dot. Staged cards are dashed, as on the canvas.
 * An empty one is the canvas's dots alone.
 */
export function MiniMap({ project, ws, className = "relative h-[108px] rounded-lg border border-line" }: { project: WorkspaceProject; ws: WorkspaceState; className?: string }) {
  const staged = ws.staged[project.id] ?? [];
  const admin = isViewerAdmin(useViewer());
  const cards = [
    ...project.resources.map((r) => ({ key: resourceKey(r), x: r.x, y: r.y, kind: r.kind, view: ws.inventory.get(resourceKey(r)) ?? missing(r, ws, undefined, admin) })),
    ...staged.map((s) => ({ key: s.id, x: s.x, y: s.y, kind: s.kind, view: null })),
  ];
  const box = mapBox(cards);
  return (
    <div className={`overflow-hidden bg-canvas bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:14px_14px] ${className}`}>
      {cards.length > 0 && (
        <svg viewBox={`${box.x} ${box.y} ${box.w} ${box.h}`} preserveAspectRatio="xMidYMid meet" aria-hidden className="absolute inset-0 size-full">
          {cards.map((c) => {
            return (
              <g key={c.key}>
                <title>{c.view ? `${c.view.name} · ${c.view.stateLabel}` : "Staged"}</title>
                <rect x={c.x} y={c.y} width={CARD_W} height={CARD_H} rx={24} strokeWidth={1} vectorEffect="non-scaling-stroke" strokeDasharray={c.view ? undefined : "3 3"} className="fill-raised stroke-line-3" />
                <g transform={`translate(${c.x + 26} ${c.y + (CARD_H - 44) / 2})`}>
                  <Face kind={c.kind} logo={c.view?.logo} size={44} />
                </g>
                <rect x={c.x + 86} y={c.y + CARD_H / 2 - 6} width={64} height={12} rx={6} className="fill-fg/15" />
                {c.view && <circle cx={c.x + CARD_W - 28} cy={c.y + CARD_H / 2} r={8} className={c.view.over ? "fill-danger" : MAP_FILL[c.view.state]} />}
              </g>
            );
          })}
        </svg>
      )}
    </div>
  );
}

// ── this month ──

/** The order they stand in while some of them are on their way. */
const PRODUCTS: string[] = [...RESOURCE_KINDS.map((k) => KIND_PRODUCT[k]), "machines"];

/** The days of the month as dots: gone, today, still to come. */
function MonthDots({ elapsed, days }: { elapsed: number; days: number }) {
  return (
    <div aria-hidden className="flex h-2 items-center justify-between">
      {Array.from({ length: days }, (_, i) => (
        <i key={i} className={`rounded-full ${i + 1 < elapsed ? "size-1.5 bg-fg/45" : i + 1 === elapsed ? "size-2 bg-accent" : "size-1.5 bg-fg/[0.12]"}`} />
      ))}
    </div>
  );
}

/**
 * The month's spend: so far and where it's heading, then where it goes by product, then what a plan
 * says to it. It's of the same figures as the projects beside it (`home-money.ts`), so either list adds
 * up to it. Not there while nothing was spent, nothing in a project has a bill (`bills`) and billing
 * needs nobody. Where each product says its own month, each stands there as soon as it does, and keeps
 * its place; the total waits for all of them. What's in it of a product that's only roll's admins' for
 * now (`closed`) isn't a failure, and is said on its own.
 */
export function MonthPanel({ spent, billing, personal, bills, closed }: { spent: Money | null | undefined; billing: ContextBilling; personal: boolean; bills: boolean; closed?: ReadonlySet<ResourceKind> }) {
  const shown = useRef<string[]>([]);
  const waited = useRef(false);
  if (spent === undefined || billing.status === "loading") return null;
  const plan = billing.status === "ready" ? billing.summary : null;
  const total = spent?.month ?? 0;
  const late = spent?.late;
  if (late) waited.current = true;
  if (!total && !bills && !plan?.capped && plan?.past_due_since == null) return null;
  const month = monthOf(new Date());
  const ends = (!late && spent?.ends) || 0;
  const most = spent?.products[0]?.cents ?? 0;
  const costs = new Map(spent?.products.map((p) => [p.product, p.cents]));
  const products = waited.current ? [...new Set([...shown.current, ...PRODUCTS.filter((p) => costs.has(p) || late?.products.includes(p)), ...costs.keys()])] : [...costs.keys()];
  shown.current = products;
  const shut = new Set([...(closed ?? [])].map((k) => KIND_LABEL[k]));
  const [failed, theirs] = [false, true].map((is) => (late ? [] : (spent?.unread ?? []).filter((name) => shut.has(name) === is)));
  return (
    <Section title={`${month.label} spend`} order="-order-1 @4xl:order-none" aside={`Day ${month.elapsed} of ${month.days}`}>
      <div className="flex flex-wrap items-baseline gap-x-3">
        <span aria-busy={!!late} className="text-[26px] leading-[34px] font-[530] tracking-[-0.04em] tabular-nums">
          {late ? <Skeleton className="my-1 h-[26px] w-24" /> : amount(total)}
        </span>
        {spent?.whose && <span className="self-center text-[12.5px] text-muted">{spent.whose}</span>}
        {ends > total && (
          <span className="flex items-center gap-1.5 self-center text-[12.5px] text-muted tabular-nums">
            <ArrowRight className="size-3.5" strokeWidth={1.5} /> about {amount(ends)} by the end of the month
          </span>
        )}
      </div>
      <div className="mt-3">
        <MonthDots elapsed={month.elapsed} days={month.days} />
      </div>
      {spent?.whose && (
        <p className="mt-3 flex flex-wrap gap-x-5 gap-y-1 text-[12.5px] text-muted tabular-nums">
          {spent.split.map((w) => (
            <span key={w.label}>
              {w.label} <b className="ml-1 text-[13px] font-[480] text-soft">{late ? <Skeleton className="inline-block h-3 w-10 align-[-1px]" /> : amount(w.cents)}</b>
            </span>
          ))}
        </p>
      )}
      {products.length > 0 && (
        <>
          <h3 className="sr-only">By product</h3>
          <ul className="mt-5 space-y-3" style={asWide([0, ...costs.values()])}>
            {products.map((product) => {
              const cents = costs.get(product) ?? 0;
              const kind = kindOfProduct(product);
              return (
                <li key={product} className="flex items-center gap-3 text-[13px]">
                  {kind ? <Face kind={kind} size={17} /> : <Laptop aria-hidden className="size-[17px] shrink-0 text-muted" strokeWidth={1.5} />}
                  <span className="w-[116px] shrink-0 truncate">{productSaid(product)}</span>
                  <Part part={late ? 0 : cents / (most || 1)} color={kind && colourOf(kind)} />
                  <span className="w-[max(52px,var(--sum))] shrink-0 text-right tabular-nums">{late?.products.includes(product) ? <Skeleton className="ml-auto h-3.5 w-10" /> : amount(cents)}</span>
                </li>
              );
            })}
          </ul>
        </>
      )}
      {failed.length > 0 && <p className="mt-4 text-[12.5px] leading-relaxed text-muted">Without {few(failed)}, which couldn&apos;t be read.</p>}
      {theirs.length > 0 && (
        <p className="mt-4 text-[12.5px] leading-relaxed text-muted">
          Without {few(theirs)}. Only the people who run this roll see what {theirs.length > 1 ? "they cost" : "it costs"}.
        </p>
      )}
      {billing.status === "ready" && <Plan summary={billing.summary} href={billing.href} spent={spent} personal={personal} />}
    </Section>
  );
}

/** What the account's plan says to the month: the meter, and its cap's room hatched past it. */
function Plan({ summary: s, href, spent, personal }: { summary: BillingSummary; href: string; spent: Money | null; personal: boolean }) {
  const [used, over, mine] = [inCents(Number(s.usage_usd)), inCents(Number(s.overage_usd)), spent?.accounts.get(s.account) ?? 0];
  const [internal, whose] = [isInternal(s), personal ? "Your" : "The"];
  const says = [
    // Not everything is billed yet, and the two are read a few minutes apart.
    !spent?.late && Math.abs(mine - used) > Math.max(1, mine / 100) && `${whose} plan has counted ${amount(used)} so far.`,
    internal ? "It's never charged." : over > 0 ? `${spent?.whose ? "Yours is" : "That's"} ${amount(over)} past the ${formatUsd(s.included_usd)} included.` : `${formatUsd(s.included_usd)} a month is included.`,
  ].filter(Boolean);
  return (
    <div className="mt-6 border-t border-line pt-3.5 text-[13px]">
      <Link href={href} className="group flex items-center gap-1 font-medium">
        {planLabel(s)} plan <ArrowUpRight className="size-3.5 text-subtle transition-colors duration-150 group-hover:text-fg" />
      </Link>
      {!internal && <UsageMeter v={monthView(s, Date.now())} capped={s.capped} />}
      <p className="mt-2.5 leading-relaxed text-muted tabular-nums">{says.join(" ")}</p>
      {s.capped && (
        <p className="mt-2.5 leading-relaxed text-muted">
          {s.plan === "free"
            ? "What Free includes is used up, so machines are asleep. Nothing is deleted. They wake on a paid plan, or when the next month starts."
            : "The spend cap is reached, so machines are asleep. Nothing is deleted. They wake once the cap is raised."}
        </p>
      )}
      {s.past_due_since != null && <p className="mt-2.5 leading-relaxed text-danger">The last payment failed. The billing page says how long the plan holds.</p>}
    </div>
  );
}

// ── every resource, by product ──

/** Every resource there is, by state and by product; a product's row opens the only one, or lists them all. */
export function FleetPanel({ ws, inventory, branches = 0 }: { ws: WorkspaceState; inventory: WorkspaceState["inventory"]; /** Of them, branches of a project's resource (previews' copies). */ branches?: number }) {
  const all = tally(inventory.values());
  const rows = fleet(inventory, ws.kinds).filter((r) => r.tally.total > 0);
  const only = (kind: ResourceKind) => {
    const [key, more] = [...inventory].flatMap(([key, v]) => (v.kind === kind ? [key] : []));
    return key && !more ? cardHref(ws.projects.find((p) => p.resources.some((r) => resourceKey(r) === key))?.id ?? "", key) : undefined;
  };
  return (
    <Section title="Resources" aside={<TallyWords t={all} />}>
      <ul className="grid grid-cols-1 gap-x-10 @xl:grid-cols-2">
        {rows.map(({ kind, tally: t }) => (
          <li key={kind} className="border-t border-line">
            <AllOf kind={kind} only={only(kind)} className="-mx-3 flex h-12 w-[calc(100%+24px)] items-center gap-3 rounded-lg px-3 text-left transition-colors duration-150 hover:bg-fg/[0.04]">
              <Face kind={kind} size={18} />
              <span title={KIND_LABEL[kind]} className="min-w-0 flex-1 truncate text-[13.5px]">
                {KIND_LABEL[kind]}
              </span>
              {/* One dot each, by how it is, while they fit. */}
              {t.total <= 12 && (
                <span aria-hidden className="flex gap-1">
                  {STATES.flatMap((s) => Array.from({ length: t[s] }, (_, i) => <i key={`${s}${i}`} className={`size-1.5 rounded-full ${DOT[s]}`} />))}
                </span>
              )}
              {t.failing > 0 && <span className="sr-only">{t.failing} failing</span>}
              <span className="min-w-4 text-right text-[13px] text-muted tabular-nums">{t.total}</span>
            </AllOf>
          </li>
        ))}
      </ul>
      {branches > 0 && (
        <p className="border-t border-line pt-3 text-[12.5px] text-subtle">
          {branches} of them {branches === 1 ? "is a copy" : "are copies"} made for previews and dev branches.
        </p>
      )}
    </Section>
  );
}

// ── not in a project ──

/** One resource no project holds: a link to its page, or plain where it has none. */
function LooseRow({ v }: { v: ResourceView }) {
  const href = opensPage(v.kind) ? openHref(resourceKey(v)) : v.href;
  const row = (
    <>
      <Face kind={v.kind} logo={v.logo} size={18} />
      <span className="min-w-0 flex-1 leading-[19px] wrap-anywhere">
        <span className="mr-2 font-medium">{v.name}</span>
        <span className="inline-block max-w-full truncate align-bottom text-[12.5px] text-subtle">{v.sub}</span>
      </span>
      <span className="shrink-0 text-[12.5px] text-muted">{KIND_LABEL[v.kind]}</span>
    </>
  );
  const frame = "-mx-3 flex min-h-12 items-center gap-3 rounded-lg px-3 py-2 text-[13.5px]";
  return href ? (
    <Link href={href} className={`${frame} transition-colors duration-150 hover:bg-fg/[0.04]`}>
      {row}
    </Link>
  ) : (
    <div className={frame}>{row}</div>
  );
}

/** Resources no project holds yet; a row opens the resource. */
export function LoosePanel({ loose }: { loose: ResourceView[] }) {
  return (
    <Section title="Not in a project" aside="Add puts one into a project">
      <ul>
        {loose.map((v) => (
          <li key={resourceKey(v)} className="border-t border-line">
            <LooseRow v={v} />
          </li>
        ))}
      </ul>
    </Section>
  );
}
