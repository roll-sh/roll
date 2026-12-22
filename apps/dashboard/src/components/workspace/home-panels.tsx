import { ArrowUpRight, Check, Plus } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { KIND_HOME, fleet, mapBox, spendByKind, tally, viewsOf, type Step, type Tally } from "@/lib/home-overview";
import type { Waiting } from "@/lib/home-waiting";
import type { Whose } from "@/lib/org-scope";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { CARD_H, CARD_W, KIND_LABEL, missing, monthOf, projectMonth, resourceKey, usd, type ResourceState, type ResourceView } from "@/lib/workspace-resources";
import { spendOf, type WorkspaceState } from "@/lib/workspace-store";
import { formatUsd, type BillingSummary } from "@/lib/billing-api";
import type { ContextBilling } from "@/lib/billing-summary";
import { isInternal, monthView, planLabel, usdOf } from "@/lib/billing-view";
import { UsageMeter } from "../billing/billing-month";
import { Skeleton } from "../loading";
import { KIND_ICON, KindTile } from "./kind";
import { openNewProject } from "./new-project-open";
import { OwnerMark } from "./owner-mark";
import { ProjectIcon } from "./project-icon";
import { ProjectState } from "./project-row";

/** A panel on Home: the sheet's frame, a title row, then whatever it holds. */
export function Panel({ id, title, aside, children, className = "" }: { id?: string; title: string; aside?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section id={id} className={`scroll-mt-16 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight ${className}`}>
      <div className="flex h-10 items-center gap-2 px-3.5">
        <h2 className="text-[12.5px] font-semibold tracking-[-0.015em]">{title}</h2>
        <span className="ml-auto flex min-w-0 items-center gap-2 font-mono text-[10.5px] text-subtle">{aside}</span>
      </div>
      {children}
    </section>
  );
}

const DOT: Record<keyof Omit<Tally, "total">, string> = { running: "bg-ok", asleep: "bg-subtle", failing: "bg-danger" };
const STATE_WORD: Record<keyof Omit<Tally, "total">, string> = { running: "running", asleep: "scaled to zero", failing: "failing" };
const STATES = ["running", "asleep", "failing"] as const;

/** "● 4 running ● 1 scaled to zero": a tally in words, each state with its dot. */
export function TallyWords({ t, short = false }: { t: Tally; short?: boolean }) {
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-0.5">
      {STATES.filter((s) => t[s] > 0).map((s) => (
        <span key={s} className={`flex items-center gap-1.5 ${s === "failing" ? "text-danger" : ""}`}>
          <i aria-hidden className={`size-1.5 rounded-full ${DOT[s]}`} />
          {t[s]} {short && s === "asleep" ? "asleep" : STATE_WORD[s]}
        </span>
      ))}
    </span>
  );
}

// ── projects ──

const MAP_FILL: Record<ResourceState, string> = { online: "fill-ok", idle: "fill-subtle", starting: "fill-accent", failed: "fill-danger", missing: "fill-danger" };

/**
 * A project's canvas, small: every card where it sits on the canvas (the same positions the
 * canvas draws), its kind's icon and its state's dot. Staged cards are dashed, as on the canvas.
 * An empty one is the canvas's dots alone.
 */
export function MiniMap({ project, ws, className = "relative h-[108px] rounded-lg border border-line" }: { project: WorkspaceProject; ws: WorkspaceState; className?: string }) {
  const staged = ws.staged[project.id] ?? [];
  const cards = [
    ...project.resources.map((r) => ({ key: resourceKey(r), x: r.x, y: r.y, kind: r.kind, view: ws.inventory.get(resourceKey(r)) ?? missing(r, ws.refused, ws.unread) })),
    ...staged.map((s) => ({ key: s.id, x: s.x, y: s.y, kind: s.kind, view: null })),
  ];
  const box = mapBox(cards);
  return (
    <div className={`overflow-hidden bg-canvas bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:14px_14px] ${className}`}>
      {cards.length > 0 && (
        <svg viewBox={`${box.x} ${box.y} ${box.w} ${box.h}`} preserveAspectRatio="xMidYMid meet" aria-hidden className="absolute inset-0 size-full">
          {cards.map((c) => {
            const Icon = KIND_ICON[c.kind];
            return (
              <g key={c.key}>
                <title>{c.view ? `${c.view.name} · ${c.view.stateLabel}` : "Staged"}</title>
                <rect x={c.x} y={c.y} width={CARD_W} height={CARD_H} rx={24} strokeWidth={1} vectorEffect="non-scaling-stroke" strokeDasharray={c.view ? undefined : "3 3"} className="fill-raised stroke-line-3" />
                <Icon x={c.x + 26} y={c.y + (CARD_H - 44) / 2} width={44} height={44} className="text-muted" />
                <rect x={c.x + 86} y={c.y + CARD_H / 2 - 6} width={64} height={12} rx={6} className="fill-fg/15" />
                {c.view && <circle cx={c.x + CARD_W - 28} cy={c.y + CARD_H / 2} r={8} className={MAP_FILL[c.view.state]} />}
              </g>
            );
          })}
        </svg>
      )}
    </div>
  );
}

/** The project cards' grid: as many across as the page has room for, beside a bot's panel too. */
export const PROJECT_GRID = "grid gap-2.5 @xl:grid-cols-2 @5xl:grid-cols-3";
const PROJECT_CARD = "h-[112px] rounded-xl border border-line-2";

/**
 * A project on Home: who it is and whose, how it's doing, and its canvas small behind the right
 * side of the card. A figure shows only when there is one.
 */
export function ProjectCard({ project: p, whose, waits, ws }: { project: WorkspaceProject; whose: Whose | null; waits: Waiting; ws: WorkspaceState }) {
  const s = spendOf(ws, p.resources);
  const views = viewsOf(p, ws.inventory);
  const t = tally(views);
  // Services with changes waiting for a redeploy (Railway's staged changes).
  const changes = views.reduce((n, v) => n + (v.toDeploy?.length ?? 0), 0);
  const line = whose?.label || p.description;
  return (
    <Link
      href={`/dashboard/projects/${p.id}`}
      className={`${PROJECT_CARD} group relative flex overflow-hidden bg-sheet shadow-card inset-shadow-highlight transition-[border-color,box-shadow] duration-150 hover:border-line-3 hover:shadow-card-hover ${ws.fresh?.has(p.id) ? "rise" : ""}`}
    >
      <MiniMap
        project={p}
        ws={ws}
        className="absolute inset-y-0 right-0 w-[56%] opacity-80 transition-opacity duration-200 [mask-image:linear-gradient(to_right,transparent,black_45%)] group-hover:opacity-100"
      />
      <div className="relative flex min-w-0 flex-1 flex-col p-3.5">
        <div className="flex max-w-[72%] items-center gap-3">
          <span className="relative shrink-0">
            <ProjectIcon project={p} className="size-8" />
            {whose && (
              <span className={`absolute -right-1 -bottom-1 bg-sheet ring-2 ring-sheet ${whose.kind === "org" ? "rounded-[24%]" : "rounded-full"}`}>
                <OwnerMark whose={whose} size={15} />
              </span>
            )}
          </span>
          <span className="min-w-0 leading-tight">
            <span title={p.name} className="block truncate text-[13.5px] font-semibold tracking-[-0.02em]">{p.name}</span>
            {line && <span title={line} className="mt-0.5 block truncate text-[11.5px] text-subtle">{line}</span>}
          </span>
        </div>
        <div className="mt-auto flex items-center gap-3 text-[11.5px] text-muted">
          {t.total ? <TallyWords t={t} short /> : <span className="text-subtle">{p.resources.length ? `${p.resources.length} ${p.resources.length === 1 ? "resource" : "resources"}` : "Empty"}</span>}
          {changes > 0 && (
            <span className="flex items-center gap-1.5 text-accent">
              <i aria-hidden className="size-1.5 rounded-full bg-accent" />
              {changes} to deploy
            </span>
          )}
          <span className="flex items-center gap-1.5 empty:hidden">
            <ProjectState project={p} staged={(ws.staged[p.id] ?? []).length} waits={waits} />
          </span>
          {cents(s.usd) > 0 && (
            <span title={s.unread ? "This month. Some of its resources' spend couldn't be read: at least this" : "This month"} className="rounded-md bg-sheet/80 px-1 font-mono text-[11px]">
              {s.unread ? "≥ " : ""}
              {usd(s.usd)}
            </span>
          )}
        </div>
      </div>
    </Link>
  );
}

/** The cards' places while the workspace loads. */
export function ProjectCardsSkeleton() {
  return (
    <div aria-hidden className={PROJECT_GRID}>
      {[46, 34, 40].map((w) => (
        <div key={w} className={`${PROJECT_CARD} flex items-start gap-3 bg-sheet p-3.5`}>
          <Skeleton className="size-8 rounded-lg" />
          <Skeleton className="mt-2.5 h-2.5" style={{ width: `${w}%` }} />
        </div>
      ))}
    </div>
  );
}

/** The place after the last project: make another (or the first). */
export function NewProjectCard({ first }: { first: boolean }) {
  return (
    <button onClick={openNewProject} className={`${PROJECT_CARD} group flex items-center gap-3 border-dashed p-3.5 text-left text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg`}>
      <span className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-raised text-fg inset-shadow-highlight">
        <Plus className="size-4" />
      </span>
      <span className="min-w-0 leading-tight">
        <b className="block text-[13px] font-medium">{first ? "Make your first project" : "New project"}</b>
        {first && <span className="mt-1 block text-[11.5px] text-pretty text-subtle">A canvas for one app: its services, databases, caches and buckets.</span>}
      </span>
    </button>
  );
}

// ── this month ──

/** The days of the month as ticks: gone, today, still to come. */
function MonthTicks({ elapsed, days }: { elapsed: number; days: number }) {
  return (
    <div aria-hidden className="flex h-3.5 items-stretch gap-[3px]">
      {Array.from({ length: days }, (_, i) => (
        <i key={i} className={`flex-1 rounded-[2px] ${i + 1 < elapsed ? "bg-fg/30" : i + 1 === elapsed ? "bg-accent" : "bg-fg/[0.08]"}`} />
      ))}
    </div>
  );
}

/** An amount as its figure reads, in cents: a bar is drawn from this, so "$0.00" never has one. */
const cents = (v: number) => Math.round(v * 100);

/**
 * The month's spend: so far and where it's heading, how far through the month it is, then where
 * the money goes by product. Each project's own figure is on its card beside this, so it isn't
 * listed again here.
 * Nothing until something was spent or billing needs someone, nor while the figures aren't known
 * (`known`: the workspace loaded): never "$0.00".
 */
export function MonthPanel({ ws, projects, billing, known }: { ws: WorkspaceState; projects: WorkspaceProject[]; billing: ContextBilling; known: boolean }) {
  if (billing.status === "loading") return null;
  if (billing.status === "ready") {
    const b = billing.summary;
    return Number(b.usage_usd) > 0 || b.capped || b.past_due_since != null ? <BilledMonthPanel summary={b} href={billing.href} /> : null;
  }
  if (!known) return null;
  const total = spendOf(ws, projects.flatMap((p) => p.resources));
  return cents(total.usd) > 0 ? <EstimatedMonthPanel ws={ws} projects={projects} /> : null;
}

/**
 * The context's month as billing has it: used against the plan's included usage (the meter, its
 * cap's room hatched past it), the overage so far, and where the month is heading. Opens billing.
 */
function BilledMonthPanel({ summary, href }: { summary: BillingSummary; href: string }) {
  const now = Date.now();
  const v = monthView(summary, now);
  const month = monthOf(new Date(now));
  // roll's own: its usage at list price, none of it charged.
  const internal = isInternal(summary);
  return (
    <Panel
      id="usage"
      title={month.label}
      aside={
        <Link href={href} className="flex items-center gap-1 font-sans text-[11.5px] text-muted transition-colors hover:text-fg">
          {planLabel(summary)} · billing <ArrowUpRight className="size-3.5" />
        </Link>
      }
    >
      <div className="px-3.5 pb-3.5">
        <div className="flex h-8 items-baseline gap-2.5 font-mono">
          <span className="text-[24px] leading-8 font-semibold tracking-[-0.05em]">{formatUsd(summary.usage_usd)}</span>
          <span className="font-sans text-[11.5px] text-subtle">{internal ? "used, never charged" : `of ${formatUsd(summary.included_usd)} included`}</span>
        </div>
        {!internal && <UsageMeter v={v} capped={summary.capped} />}
        <dl className="mt-3 grid grid-cols-2 gap-2 text-[11.5px]">
          <div>
            <dt className="text-subtle">{internal ? "Due" : "Overage so far"}</dt>
            <dd className="font-mono text-[12.5px] text-fg tabular-nums">{formatUsd(internal ? "0" : summary.overage_usd)}</dd>
          </div>
          <div>
            <dt className="text-subtle">By {month.end}</dt>
            <dd className="font-mono text-[12.5px] text-fg tabular-nums">≈ {formatUsd(usdOf(v.projected))}</dd>
          </div>
        </dl>
        {summary.capped && (
          <p className="mt-3 text-[11.5px] leading-relaxed text-muted">
            {summary.plan === "free"
              ? "Free's included usage is used up: machines are asleep and nothing is deleted. A paid plan, on the billing page, lets them wake; or the month turning does."
              : "At the spend cap: machines are asleep and nothing is deleted. Raise the cap on the billing page and they can wake."}
          </p>
        )}
        {summary.past_due_since != null && <p className="mt-3 text-[11.5px] leading-relaxed text-danger">The last payment failed. Billing says how long the plan holds.</p>}
      </div>
    </Panel>
  );
}

/** Where billing isn't on: the workspace's own estimate of the context's projects. */
function EstimatedMonthPanel({ ws, projects }: { ws: WorkspaceState; projects: WorkspaceProject[] }) {
  const month = monthOf(new Date());
  const total = spendOf(ws, projects.flatMap((p) => p.resources));
  const kinds = spendByKind(projects, ws.spend).filter((k) => cents(k.usd) > 0);
  const most = Math.max(0, ...kinds.map((k) => cents(k.usd)));

  return (
    <Panel id="usage" title={month.label} aside={`day ${month.elapsed} of ${month.days}`}>
      <div className="px-3.5 pb-3.5">
        <div className="flex h-8 items-baseline gap-2.5 font-mono">
          <span className="text-[24px] leading-8 font-semibold tracking-[-0.05em]">{total.unread ? "≥ " : ""}{usd(total.usd)}</span>
          <span className="text-[11.5px] text-subtle">
            ≈ {usd(projectMonth(total.usd, month))} by {month.end}
          </span>
        </div>
        <div className="mt-3">
          <MonthTicks elapsed={month.elapsed} days={month.days} />
        </div>

        {kinds.length > 0 && (
          <>
            <h3 className="mt-5 text-[11px] font-medium text-subtle">By product</h3>
            <ul className="mt-2 space-y-1.5">
              {kinds.map((k) => (
                <li key={k.kind} className="flex items-center gap-2.5 text-[12px]">
                  <span title={KIND_LABEL[k.kind]} className="w-[72px] shrink-0 truncate text-muted">{KIND_LABEL[k.kind]}</span>
                  <span className="h-1.5 flex-1 overflow-hidden rounded-full bg-fg/[0.06]">
                    <i className="block h-full min-w-[3px] rounded-full bg-fg/60" style={{ width: `${(cents(k.usd) / most) * 100}%` }} />
                  </span>
                  <span className="w-[52px] text-right font-mono text-[11.5px]">{usd(k.usd)}</span>
                </li>
              ))}
            </ul>
          </>
        )}

        {total.unread && <p className="mt-4 text-[11.5px] leading-relaxed text-subtle">Some resources' spend couldn&apos;t be read just now: the figure is what was. It reads again in a few minutes.</p>}
      </div>
    </Panel>
  );
}

// ── every resource, by product ──

/** Every resource there is, by state and by product; a product's row opens its own page. */
export function FleetPanel({ ws, inventory, branches = 0 }: { ws: WorkspaceState; inventory: WorkspaceState["inventory"]; /** Of them, branches of a project's resource (previews' copies). */ branches?: number }) {
  const all = tally(inventory.values());
  const rows = fleet(inventory, ws.kinds).filter((r) => r.tally.total > 0);
  return (
    <Panel title="Resources" aside={all.total}>
      <div className="px-3.5">
        <div className="flex h-1.5 gap-0.5 overflow-hidden rounded-full bg-fg/[0.06]">
          {STATES.filter((s) => all[s] > 0).map((s) => (
            <i key={s} title={`${all[s]} ${STATE_WORD[s]}`} className={`h-full min-w-[3px] ${DOT[s]} ${s === "asleep" ? "opacity-50" : ""}`} style={{ width: `${(all[s] / all.total) * 100}%` }} />
          ))}
        </div>
        <div className="mt-2 min-h-[18px] text-[11.5px] text-muted"><TallyWords t={all} /></div>
        {branches > 0 && (
          <p className="mt-0.5 text-[11.5px] text-subtle">
            {branches} of them {branches === 1 ? "is a branch" : "are branches"} of your projects&apos; resources: previews&apos; copies and dev branches
          </p>
        )}
      </div>
      <ul className="mt-2.5 grid grid-cols-2 gap-px border-t border-line p-1.5">
        {rows.map(({ kind, tally: t }) => (
          <li key={kind}>
            <Link href={KIND_HOME[kind]} className="group flex items-center gap-2.5 rounded-lg px-2 py-1.5 transition-colors duration-150 hover:bg-fg/[0.04]">
              <KindTile kind={kind} />
              <span title={KIND_LABEL[kind]} className="min-w-0 flex-1 truncate text-[12.5px]">{KIND_LABEL[kind]}</span>
              {t.failing > 0 && <i aria-label={`${t.failing} failing`} className="size-1.5 rounded-full bg-danger" />}
              <span className="font-mono text-[11.5px] text-muted tabular-nums">{t.total}</span>
            </Link>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

// ── not in a project ──

/** One resource no project holds: a link to it in its product, or plain where it has no page. */
function LooseRow({ v }: { v: ResourceView }) {
  const row = (
    <>
      <KindTile kind={v.kind} />
      <span className="min-w-0 flex-1 leading-tight">
        <span title={v.name} className="block truncate text-[12.5px] font-medium">{v.name}</span>
        <span title={v.sub} className="block truncate font-mono text-[10.5px] text-subtle">{v.sub}</span>
      </span>
      <span className="shrink-0 text-[11px] text-muted">{KIND_LABEL[v.kind]}</span>
    </>
  );
  return v.href ? (
    <Link href={v.href} className="flex items-center gap-2.5 rounded-lg px-2 py-1.5 transition-colors duration-150 hover:bg-fg/[0.04]">
      {row}
    </Link>
  ) : (
    <div className="flex items-center gap-2.5 px-2 py-1.5">{row}</div>
  );
}

/** Resources no project holds yet; a row opens the resource in its product (where it has a page). */
export function LoosePanel({ loose }: { loose: ResourceView[] }) {
  return (
    <Panel title="Not in a project" aside={loose.length}>
      <p className="-mt-1 px-3.5 pb-2 text-[11.5px] text-subtle">Add one to a project from its canvas: Add, then pick it.</p>
      <ul className="border-t border-line p-1.5">
        {loose.map((v) => (
          <li key={resourceKey(v)}>
            <LooseRow v={v} />
          </li>
        ))}
      </ul>
    </Panel>
  );
}

// ── what to do next ──

/** The first things a workspace does, in one row, ticked from what exists; the first one not done is the one to do. */
export function NextSteps({ steps, act }: { steps: Step[]; act: Record<Step["key"], { label: string; href?: string; run?: () => void }> }) {
  const next = steps.find((s) => !s.done)?.key;
  return (
    <section aria-label="Get set up">
      <ol className="grid gap-px overflow-hidden rounded-xl border border-line-2 bg-sheet p-1 inset-shadow-highlight @xl:grid-cols-2 @4xl:grid-cols-4">
        {steps.map((s) => {
          const a = act[s.key];
          const frame = "flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[12.5px]";
          const body = (
            <>
              <span aria-hidden className={`grid size-[18px] shrink-0 place-items-center rounded-full border ${s.done ? "border-transparent text-subtle" : s.key === next ? "border-accent" : "border-line-3"}`}>
                {s.done && <Check className="size-3.5" strokeWidth={2} />}
              </span>
              <span className={`min-w-0 truncate ${s.done ? "text-subtle" : s.key === next ? "font-medium text-fg" : "text-muted"}`}>{s.title}</span>
              {s.done && <span className="sr-only">, done</span>}
            </>
          );
          const live = `${frame} transition-colors duration-150 hover:bg-fg/[0.04]`;
          return (
            <li key={s.key} title={s.done ? undefined : `${s.detail} ${a.label}.`}>
              {s.done ? (
                <div className={frame}>{body}</div>
              ) : a.href ? (
                <Link href={a.href} className={live}>
                  {body}
                </Link>
              ) : (
                <button onClick={a.run} className={live}>
                  {body}
                </button>
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}
