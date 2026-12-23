import { useId, useState, type PointerEvent } from "react";
import { Link } from "@/components/link";
import { duration } from "@/lib/bot-state";
import { colorVars, useBotColor } from "@/lib/bot-color";
import { botAppHref } from "@/lib/bots-panel";
import { axis, dollarAxis, METRICS, SPAN, sum, valueOf, weekChange, type BotDays, type Metric, type Numbers, type Spend } from "@/lib/home-numbers";
import { NOTHING, type Waiting } from "@/lib/home-waiting";
import { tally, viewsOf } from "@/lib/home-overview";
import { dayLabel, kindColor, percent, plural, tokens } from "@/lib/profile";
import type { ListedProject } from "@/lib/project-list";
import { usd } from "@/lib/workspace-resources";
import { spendOf, type WorkspaceState } from "@/lib/workspace-store";
import { RosterHead } from "../bots/sidebar-bots";
import { DayLines, Ring, RowLine, slicesOf, stepAt, type Line, type Slice } from "./charts";
import { cents, NUMBERS_FRAME as FRAME, NumbersSkeleton, Panel, TallyWords } from "./home-panels";
import { ProjectIcon } from "./project-icon";
import { ProjectState } from "./project-row";

/** One of the numbers: a tab's figure and its chart. */
interface Figure {
  key: Metric | "spend";
  label: string;
  /** A day each, `SPAN` of them, today the last. */
  values: number[];
  /** The whole, or what it's made of. */
  lines: Line[];
  total: string;
  ticks: number[];
  format: (n: number) => string;
  tick?: (n: number) => string;
  /** What a day held, in words. */
  words: (n: number) => string;
  note?: string;
}

const WORDS: Record<Metric, (n: number) => string> = {
  runs: (n) => (n ? plural(n, "agent run") : "No agent runs"),
  tokens: (n) => (n ? `${tokens(n)} tokens` : "No agent runs"),
  landed: (n) => (n ? `${plural(n, "change")} landed` : "Nothing landed"),
};

function countFigure(n: Numbers, key: Metric, label: string): Figure {
  const values = n.days.map((d) => valueOf(d, key));
  const format = key === "tokens" ? tokens : (v: number) => v.toLocaleString("en-US");
  const lines =
    key === "landed" && n.days.some((d) => d.byAgents > 0)
      ? [
          { key: "landed", label: "You", color: "var(--accent)", values: n.days.map((d) => d.landed) },
          { key: "byAgents", label: "Your agents", color: kindColor("agents"), values: n.days.map((d) => d.byAgents) },
        ]
      : [{ key, label, color: "var(--accent)", values }];
  return { key, label, values, lines, total: format(sum(values)), ticks: axis(Math.max(...values)), format, words: WORDS[key] };
}

/** Dollars a day, a layer for each account that paid; the smallest past four are one. */
function spendFigure({ payers, partial }: Spend): Figure {
  const values = Array.from({ length: SPAN }, (_, i) => sum(payers.map((p) => p.days[i])));
  const lines = slicesOf(payers.map((p) => ({ key: p.key, label: p.label, value: sum(p.days) }))).map((s, at) => {
    const own = payers.find((p) => p.key === s.key);
    return { ...s, values: own ? own.days : values.map((_, i) => sum(payers.slice(at).map((p) => p.days[i]))) };
  });
  const ticks = dollarAxis(Math.max(...values));
  return {
    key: "spend",
    label: "Spend",
    values,
    lines,
    total: `${partial ? "≥ " : ""}${usd(sum(values))}`,
    ticks,
    format: usd,
    tick: ticks.every(Number.isInteger) ? (n) => `$${n.toLocaleString("en-US")}` : usd,
    words: (n) => (cents(n) ? `${usd(n)} spent` : n ? "Under $0.01 spent" : "Nothing spent"),
    note: "At list price, before what a plan includes",
  };
}

/**
 * Home's numbers: the last 30 days in a few figures, money first, each with how the week compares,
 * and the one picked a day at a time under them. A figure with nothing in it isn't there.
 */
export function NumbersPanel({ numbers: n, spend }: { numbers: Numbers | null | undefined; spend: Spend | null | undefined }) {
  const [picked, setPicked] = useState<Figure["key"] | null>(null);
  const id = useId();
  // Together, so no tab comes in before the one being read.
  if (n === undefined || spend === undefined) return <NumbersSkeleton />;
  const figures = [...(spend ? [spendFigure(spend)].filter((f) => cents(sum(f.values)) > 0) : []), ...(n ? METRICS.map((m) => countFigure(n, m.key, m.label)).filter((f) => sum(f.values) > 0) : [])];
  if (!figures.length)
    return (
      <div className={`${FRAME} grid h-[180px] place-content-center gap-1 px-6 text-center`}>
        <p className="text-[13.5px] font-medium">{n ? "A quiet month" : "The numbers couldn't be read"}</p>
        <p className="max-w-[44ch] text-[12.5px] text-pretty text-muted">{n ? "What your bots and agents get done shows here, day by day." : "They read again the next time you open Home."}</p>
      </div>
    );
  const on = figures.find((f) => f.key === picked) ?? figures[0];
  return (
    <section aria-label="Last 30 days" className={`${FRAME} flex h-full flex-col`}>
      <div className="overflow-hidden rounded-t-xl border-b border-line">
        <div role="tablist" aria-label="Last 30 days" className="scroll-fade-x flex overflow-x-auto [scrollbar-width:none]">
          {figures.map((f) => {
            const change = weekChange(f.values);
            const is = f.key === on.key;
            return (
              <button
                key={f.key}
                type="button"
                role="tab"
                id={`${id}-${f.key}`}
                aria-selected={is}
                aria-controls={`${id}-chart`}
                onClick={() => setPicked(f.key)}
                className={`relative min-w-[132px] shrink-0 border-r border-line px-4 pt-3 pb-3.5 text-left outline-none transition-colors duration-150 first:rounded-tl-xl focus-visible:bg-fg/[0.05] ${is ? "bg-fg/[0.03]" : "hover:bg-fg/[0.02]"}`}
              >
                <span className={`block text-[12px] ${is ? "text-fg" : "text-muted"}`}>{f.label}</span>
                <span className="mt-1.5 flex items-baseline gap-2">
                  <span className="text-[24px] leading-none font-semibold tracking-[-0.045em] tabular-nums">{f.total}</span>
                  {change !== null && change !== 0 && (
                    <span title="The last 7 full days against the 7 before" className="text-[11.5px] text-subtle tabular-nums">
                      {change > 0 ? "+" : "−"}
                      {Math.min(999, Math.abs(change))}%<span className="sr-only"> on the week before</span>
                    </span>
                  )}
                </span>
                <i aria-hidden className={`absolute inset-x-0 bottom-0 h-0.5 bg-fg transition-opacity duration-150 ${is ? "opacity-100" : "opacity-0"}`} />
              </button>
            );
          })}
          <span className="ml-auto self-start px-4 pt-3 text-[11.5px] whitespace-nowrap text-subtle">Last {SPAN} days</span>
        </div>
      </div>
      <div role="tabpanel" id={`${id}-chart`} aria-labelledby={`${id}-${on.key}`} className="flex flex-1 flex-col px-4 pt-4 pb-3">
        <DayChart figure={on} />
      </div>
    </section>
  );
}

/** The picked figure a day at a time, in layers when it's made of several. */
function DayChart({ figure: f }: { figure: Figure }) {
  const today = Math.floor(Date.now() / 86_400_000);
  const day = (i: number) => today - SPAN + 1 + i;
  const split = f.lines.length > 1;
  return (
    <>
      <DayLines
        label={f.label}
        lines={f.lines}
        ticks={f.ticks}
        format={f.format}
        tick={f.tick}
        dayAt={(i) => (i === SPAN - 1 ? "Today" : dayLabel(day(i), false))}
        headline={(i) => f.words(f.values[i])}
      />
      {(split || f.note) && (
        <p className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-[11.5px] text-muted">
          {split &&
            f.lines.map((l) => (
              <span key={l.key} className="flex items-center gap-1.5">
                <i aria-hidden className="h-0.5 w-3 rounded-full" style={{ background: l.color }} />
                {l.label}
              </span>
            ))}
          {f.note && <span className="ml-auto text-subtle">{f.note}</span>}
        </p>
      )}
      <table className="sr-only">
        <caption>{f.label} a day</caption>
        <tbody>
          {f.values.map((v, i) => (
            <tr key={i}>
              <th scope="row">{dayLabel(day(i))}</th>
              <td>
                {f.words(v)}
                {split && `: ${f.lines.map((l) => `${l.label} ${f.format(l.values[i])}`).join(", ")}`}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );
}

/**
 * What each bot did over the last 30 days: a curve each in its colour, all on one scale. Pointing
 * at a day reads it for every bot at once; a row opens the bot.
 */
export function BotsPanel({ bots }: { bots: BotDays[] }) {
  const [on, setOn] = useState<number | null>(null);
  if (!bots.length) return null;
  const top = Math.max(...bots.flatMap((b) => b.turns));
  const today = Math.floor(Date.now() / 86_400_000);
  const of = (v: number[]) => (on === null ? sum(v) : v[on]);
  const move = (e: PointerEvent<HTMLElement>) => {
    const box = e.currentTarget.querySelector("[data-line]")!.getBoundingClientRect();
    setOn(e.clientX < box.left - 8 || e.clientX > box.right + 8 ? null : stepAt(e.clientX, box, SPAN));
  };
  return (
    <Panel title="Your bots" aside={`${plural(sum(bots.map((b) => of(b.turns))), "task")}, ${on === null ? `last ${SPAN} days` : on === SPAN - 1 ? "today" : dayLabel(today - SPAN + 1 + on, false)}`}>
      <ul onPointerMove={move} onPointerLeave={() => setOn(null)} className="border-t border-line p-1.5">
        {bots.map((b) => (
          <BotRow key={b.row.bot.id} b={b} top={top} on={on} turns={of(b.turns)} minutes={of(b.minutes)} />
        ))}
      </ul>
    </Panel>
  );
}

function BotRow({ b: { row: r, turns: days }, top, on, turns, minutes }: { b: BotDays; top: number; on: number | null; turns: number; minutes: number }) {
  const color = useBotColor(r.bot.owner, r.bot.handle, r.bot.avatar);
  return (
    <li>
      <Link
        href={botAppHref(r.bot.owner, r.bot.handle)}
        aria-label={`${r.bot.display_name}: ${plural(sum(days), "task")} in the last ${SPAN} days`}
        className="grid h-11 grid-cols-[26px_minmax(0,84px)_minmax(0,1fr)_52px_28px] items-center gap-2.5 rounded-lg px-2 text-[12.5px] transition-colors duration-150 hover:bg-fg/[0.04]"
      >
        <RosterHead row={r} size={22} />
        <span className="truncate font-medium">{r.bot.display_name}</span>
        <RowLine values={days} top={top} color={colorVars(color).fill} on={on} />
        <span className="text-right text-[11.5px] whitespace-nowrap text-subtle tabular-nums">{minutes > 0 && duration(minutes * 60)}</span>
        <span className="text-right tabular-nums">{turns || ""}</span>
      </Link>
    </li>
  );
}

function Swatch({ slice, on }: { slice: Slice | undefined; on: string | null }) {
  return <i aria-hidden className={`size-2 shrink-0 rounded-[2.5px] transition-opacity duration-150 ${on && on !== slice?.key ? "opacity-30" : ""}`} style={{ background: slice?.color }} />;
}

/** The models the tokens went to, as parts of them all. Alone beside the chart, the ring stands over the list. */
export function ModelsPanel({ models }: { models: Numbers["models"] }) {
  const [on, setOn] = useState<string | null>(null);
  if (!models.length) return null;
  const slices = slicesOf(models.map((m) => ({ key: m.model, label: m.model, value: m.tokens })));
  const all = sum(slices.map((s) => s.value));
  const read = slices.find((s) => s.key === on);
  return (
    <Panel title="Models" aside={`last ${SPAN} days`} className="group/models flex flex-col">
      <div className="flex flex-1 items-center gap-4 border-t border-line px-3.5 py-4 @4xl:group-only/models:flex-col @4xl:group-only/models:justify-evenly">
        <Ring slices={slices} size={116} on={on} onOn={setOn}>
          {/* A model's tokens are what went in and out; the figure above counts cached ones too, so no total here. */}
          <span className="text-[17px] leading-none font-semibold tracking-[-0.04em] tabular-nums">{read ? tokens(read.value) : models.length}</span>
          <span className="mt-1 text-[10.5px] text-subtle">{read ? "in and out" : models.length === 1 ? "model" : "models"}</span>
        </Ring>
        <ul className="min-w-0 flex-1 @4xl:group-only/models:w-full @4xl:group-only/models:flex-none">
          {slices.map((s) => (
            <li key={s.key} onPointerEnter={() => setOn(s.key)} onPointerLeave={() => setOn(null)} className="flex h-6 items-center gap-2 text-[12px]">
              <Swatch slice={s} on={on} />
              <span title={s.label} className="min-w-0 flex-1 truncate">
                {s.label}
              </span>
              <span className="text-muted tabular-nums">{percent(s.value, all)}%</span>
            </li>
          ))}
        </ul>
      </div>
    </Panel>
  );
}

/**
 * What each project runs and costs this month, the dearest first, and beside them what each is of
 * the whole. A project with nothing in it has no numbers: it's in the sidebar, as they all are.
 */
export function ProjectsPanel({ listed, needs, ws }: { listed: ListedProject[]; needs: ReadonlyMap<string, Waiting>; ws: WorkspaceState }) {
  const [on, setOn] = useState<string | null>(null);
  const rows = listed
    .filter((r) => r.project.resources.length > 0)
    .map((r) => ({ ...r, spend: spendOf(ws, r.project.resources), tally: tally(viewsOf(r.project, ws.inventory)) }))
    .sort((a, b) => cents(b.spend.usd) - cents(a.spend.usd));
  if (!rows.length) return null;
  const priced = rows.filter((r) => cents(r.spend.usd) > 0);
  const slices = slicesOf(priced.map((r) => ({ key: r.project.id, label: r.project.name, value: cents(r.spend.usd) })));
  // One project is the whole: a ring would say nothing.
  const ring = priced.length > 1;
  const sliceOf = (id: string) => slices.find((s) => s.key === id) ?? slices.find((s) => s.key === "rest");
  const read = slices.find((s) => s.key === on);
  const atLeast = rows.some((r) => r.spend.unread) ? "≥ " : "";
  return (
    <Panel title="Projects" aside="this month">
      <div className="@container border-t border-line">
        <div className="flex flex-col @lg:flex-row @lg:items-center">
          {ring && (
            <div className="grid shrink-0 place-items-center pt-4 @lg:py-4 @lg:pl-4">
              <Ring slices={slices} size={136} on={on} onOn={setOn}>
                <span className="text-[18px] leading-none font-semibold tracking-[-0.04em] tabular-nums">
                  {!read && atLeast}
                  {usd((read?.value ?? sum(slices.map((s) => s.value))) / 100)}
                </span>
                <span className="mx-auto mt-1 max-w-[84px] truncate text-[10.5px] text-subtle">{read?.label ?? "all projects"}</span>
              </Ring>
            </div>
          )}
          <ul className="min-w-0 flex-1 p-1.5">
            {rows.map(({ project: p, whose, spend: s, tally: t }) => {
              const slice = ring && cents(s.usd) > 0 ? sliceOf(p.id) : undefined;
              return (
                <li key={p.id} onPointerEnter={() => setOn(slice?.key ?? null)} onPointerLeave={() => setOn(null)}>
                  <Link href={`/dashboard/projects/${p.id}`} className="flex h-9 items-center gap-2.5 rounded-lg px-2 text-[12.5px] transition-colors duration-150 hover:bg-fg/[0.04]">
                    <ProjectIcon project={p} className="size-[22px]" />
                    <span className="min-w-0 flex-1 truncate">
                      <span className="font-medium">{p.name}</span>
                      {whose && <span className="ml-1.5 text-[11.5px] text-subtle">{whose.label}</span>}
                    </span>
                    <span className="flex shrink-0 items-center gap-3 text-[11.5px] whitespace-nowrap text-muted">
                      <ProjectState project={p} staged={(ws.staged[p.id] ?? []).length} waits={needs.get(p.id) ?? NOTHING} />
                      {/* What runs in it; beside a ring there's room for what's up alone. */}
                      {!ring && <span className="max-sm:hidden">{t.total > 0 ? <TallyWords t={t} short /> : <span className="text-subtle">{plural(p.resources.length, "resource")}</span>}</span>}
                    </span>
                    <span title={s.unread ? "Some of its resources' spend couldn't be read: at least this" : undefined} className="flex w-[68px] shrink-0 items-center justify-end gap-2 tabular-nums">
                      {cents(s.usd) > 0 && `${s.unread ? "≥ " : ""}${usd(s.usd)}`}
                      {slice && <Swatch slice={slice} on={on} />}
                    </span>
                  </Link>
                </li>
              );
            })}
          </ul>
        </div>
      </div>
    </Panel>
  );
}
