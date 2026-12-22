import { useId, useState } from "react";
import { Link } from "@/components/link";
import { Tips, tip } from "@/components/hover";
import { botColor } from "@/lib/bot-color";
import { duration } from "@/lib/bot-state";
import { botAppHref } from "@/lib/bots-panel";
import { axis, METRICS, SPAN, totalOf, valueOf, weekChange, type BotMonth, type Metric, type Numbers, type NumbersDay } from "@/lib/home-numbers";
import { dayLabel, kindColor, percent, plural, tokens } from "@/lib/profile";
import { RosterHead } from "../bots/sidebar-bots";
import { NUMBERS_FRAME as FRAME, NumbersSkeleton, Panel } from "./home-panels";

/** The models named; the rest are one row. */
const MODELS = 4;
const LANDED = { landed: "var(--accent)", byAgents: kindColor("agents") };

const shown = (n: number, m: Metric) => (m === "tokens" ? tokens(n) : n.toLocaleString("en-US"));

/** What a day held, in words. */
function dayWords(d: NumbersDay, m: Metric): string {
  if (!valueOf(d, m)) return m === "landed" ? "Nothing landed" : "No agent runs";
  if (m === "runs") return plural(d.runs, "agent run");
  if (m === "tokens") return `${tokens(d.tokens)} tokens`;
  return d.byAgents ? `${plural(d.landed + d.byAgents, "change")} landed\n${d.landed} by you, ${d.byAgents} by your agents` : `${plural(d.landed, "change")} landed`;
}

/**
 * Home's numbers: the last 30 days in a few figures, each with how the week compares, and the one
 * picked a day at a time under them. A figure with nothing in it isn't there.
 */
export function NumbersPanel({ numbers: n }: { numbers: Numbers | null | undefined }) {
  const [picked, setPicked] = useState<Metric | null>(null);
  const id = useId();
  if (n === undefined) return <NumbersSkeleton />;
  const metrics = n ? METRICS.filter((m) => totalOf(n, m.key) > 0) : [];
  if (!n || !metrics.length)
    return (
      <div className={`${FRAME} grid h-[180px] place-content-center gap-1 px-6 text-center`}>
        <p className="text-[13.5px] font-medium">{n ? "A quiet month" : "The numbers couldn't be read"}</p>
        <p className="max-w-[44ch] text-[12.5px] text-pretty text-muted">{n ? "What your bots and agents get done shows here, day by day." : "They read again the next time you open Home."}</p>
      </div>
    );
  const on = metrics.find((m) => m.key === picked) ?? metrics[0];
  return (
    <section aria-label="Last 30 days" className={`${FRAME} flex h-full flex-col`}>
      <div className="overflow-hidden rounded-t-xl border-b border-line">
        <div role="tablist" aria-label="Last 30 days" className="scroll-fade-x flex overflow-x-auto [scrollbar-width:none]">
          {metrics.map((m) => {
            const change = weekChange(n, m.key);
            const is = m.key === on.key;
            return (
              <button
                key={m.key}
                type="button"
                role="tab"
                id={`${id}-${m.key}`}
                aria-selected={is}
                aria-controls={`${id}-chart`}
                onClick={() => setPicked(m.key)}
                className={`relative min-w-[132px] shrink-0 border-r border-line px-4 pt-3 pb-3.5 text-left outline-none transition-colors duration-150 first:rounded-tl-xl focus-visible:bg-fg/[0.05] ${is ? "bg-fg/[0.03]" : "hover:bg-fg/[0.02]"}`}
              >
                <span className={`block text-[12px] ${is ? "text-fg" : "text-muted"}`}>{m.label}</span>
                <span className="mt-1.5 flex items-baseline gap-2">
                  <span className="text-[24px] leading-none font-semibold tracking-[-0.045em] tabular-nums">{shown(totalOf(n, m.key), m.key)}</span>
                  {change !== null && change !== 0 && (
                    <span title="The last 7 days against the 7 before" className="text-[11.5px] text-subtle tabular-nums">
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
        <DayChart key={on.key} days={n.days} metric={on.key} />
      </div>
    </section>
  );
}

/** A bar a day on round gridlines, as tall as the column beside it leaves room for; landings in two parts, the viewer's and their agents'. */
function DayChart({ days, metric }: { days: NumbersDay[]; metric: Metric }) {
  const ticks = axis(Math.max(...days.map((d) => valueOf(d, metric))));
  const top = ticks.at(-1)!;
  const split = metric === "landed" && days.some((d) => d.byAgents > 0);
  const last = days.length - 1;
  return (
    <>
      <Tips className="flex flex-1 flex-col">
        <div aria-hidden className="fade-in grid flex-1 grid-cols-[auto_minmax(0,1fr)] grid-rows-[minmax(176px,1fr)_auto] gap-x-3 text-[10.5px] text-subtle tabular-nums">
          <div className="relative">
            {/* As wide as the widest label. */}
            <span className="invisible">{ticks.map((t) => shown(t, metric)).reduce((a, b) => (b.length > a.length ? b : a))}</span>
            {ticks.map((t) => (
              <span key={t} className="absolute right-0 translate-y-1/2 leading-none" style={{ bottom: `${(t / top) * 100}%` }}>
                {shown(t, metric)}
              </span>
            ))}
          </div>
          <div className="relative">
            {ticks.map((t) => (
              <i key={t} className={`absolute inset-x-0 h-px ${t ? "bg-line" : "bg-line-2"}`} style={{ bottom: `${(t / top) * 100}%` }} />
            ))}
            <div className="absolute inset-0 flex">
              {days.map((d, i) => {
                const v = valueOf(d, metric);
                const parts = metric === "landed" ? [{ v: d.byAgents, c: LANDED.byAgents }, { v: d.landed, c: LANDED.landed }] : [{ v, c: "var(--accent)" }];
                return (
                  <div key={d.day} {...tip(dayWords(d, metric).split("\n")[0], [...dayWords(d, metric).split("\n").slice(1), i === last ? "Today" : dayLabel(d.day, false)].join("\n"))} className="group/day flex h-full min-w-0 flex-1 flex-col justify-end px-px transition-colors duration-100 hover:bg-fg/[0.04] sm:px-0.5">
                    <div className="mx-auto flex w-full max-w-6 flex-col gap-0.5 overflow-hidden rounded-t-[4px]" style={{ height: v ? `max(3px, ${(v / top) * 100}%)` : 0 }}>
                      {parts.map((p) => p.v > 0 && <i key={p.c} className="min-h-0.5 w-full opacity-85 transition-opacity duration-100 group-hover/day:opacity-100" style={{ flex: p.v, background: p.c }} />)}
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
          <span />
          <div className="relative mt-2 h-4">
            {/* A label a week, back from today. */}
            {days.map((d, i) =>
              (last - i) % 7 ? null : (
                <span key={d.day} className={`absolute whitespace-nowrap ${i === last ? "right-0" : "-translate-x-1/2"}`} style={i === last ? undefined : { left: `${((i + 0.5) / days.length) * 100}%` }}>
                  {i === last ? "Today" : dayLabel(d.day, false)}
                </span>
              ),
            )}
          </div>
        </div>
      </Tips>
      {split && (
        <p className="mt-2 flex gap-4 text-[11.5px] text-muted">
          {[["You", LANDED.landed], ["Your agents", LANDED.byAgents]].map(([label, c]) => (
            <span key={label} className="flex items-center gap-1.5">
              <i aria-hidden className="size-2 rounded-[2px]" style={{ background: c }} />
              {label}
            </span>
          ))}
        </p>
      )}
      <table className="sr-only">
        <caption>{METRICS.find((m) => m.key === metric)!.label} a day</caption>
        <tbody>
          {days.map((d) => (
            <tr key={d.day}>
              <th scope="row">{dayLabel(d.day)}</th>
              <td>{dayWords(d, metric)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );
}

/** A row's bar: how much of the most it is. */
function Bar({ share, color }: { share: number; color: string }) {
  return (
    <span aria-hidden className="h-1.5 overflow-hidden rounded-full bg-fg/[0.06]">
      <i className="block h-full min-w-[3px] rounded-full" style={{ width: `${share * 100}%`, background: color }} />
    </span>
  );
}

/** Who did what this month: a bar a bot, in its colour. A row opens the bot. */
export function BotsPanel({ months }: { months: BotMonth[] }) {
  if (!months.length) return null;
  const most = months[0].usage.turns;
  const all = months.reduce((s, m) => s + m.usage.turns, 0);
  return (
    <Panel title="Your bots this month" aside={plural(all, "task")}>
      <ul className="border-t border-line p-1.5">
        {months.map(({ row: r, usage: u }) => (
          <li key={r.bot.id}>
            <Link
              href={botAppHref(r.bot.owner, r.bot.handle)}
              title={`${plural(u.turns, "task")}, ${duration(u.minutes * 60)} of work, ${tokens(u.tokens.input + u.tokens.output + u.tokens.cache_read)} tokens`}
              className="grid h-9 grid-cols-[26px_minmax(0,88px)_minmax(0,1fr)_52px_28px] items-center gap-2.5 rounded-lg px-2 text-[12.5px] transition-colors duration-150 hover:bg-fg/[0.04]"
            >
              <RosterHead row={r} size={22} />
              <span className="truncate font-medium">{r.bot.display_name}</span>
              <Bar share={u.turns / most} color={`var(--bot-${botColor(r.bot.owner, r.bot.handle, r.bot.avatar)})`} />
              <span className="text-right text-[11.5px] whitespace-nowrap text-subtle tabular-nums">{u.minutes > 0 && duration(u.minutes * 60)}</span>
              <span className="text-right tabular-nums">{u.turns}</span>
            </Link>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

/** The models the tokens went to. */
export function ModelsPanel({ models }: { models: Numbers["models"] }) {
  if (!models.length) return null;
  const all = models.reduce((s, m) => s + m.tokens, 0);
  const rest = models.slice(MODELS);
  const rows = rest.length > 1 ? [...models.slice(0, MODELS), { model: `${rest.length} others`, tokens: rest.reduce((s, m) => s + m.tokens, 0) }] : models;
  const most = Math.max(...rows.map((m) => m.tokens));
  return (
    <Panel title="Models" aside="last 30 days">
      <ul className="border-t border-line px-3.5 py-2">
        {rows.map((m) => (
          <li key={m.model} className="grid h-7 grid-cols-[minmax(0,148px)_minmax(0,1fr)_36px] items-center gap-2.5 text-[12.5px]">
            <span title={m.model} className="truncate font-mono text-[12px]">{m.model}</span>
            <Bar share={m.tokens / most} color="color-mix(in srgb, var(--fg) 60%, transparent)" />
            <span title={`${tokens(m.tokens)} tokens`} className="text-right tabular-nums">{percent(m.tokens, all)}%</span>
          </li>
        ))}
      </ul>
    </Panel>
  );
}
