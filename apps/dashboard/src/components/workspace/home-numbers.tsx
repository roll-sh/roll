import { useLayoutEffect, useMemo, useRef, useState, type PointerEvent } from "react";
import { Link } from "@/components/link";
import { duration, modelName } from "@/lib/bot-state";
import { colorVars, useBotColor } from "@/lib/bot-color";
import { botAppHref } from "@/lib/bots-panel";
import { productSaid, type ByDay, type useMoney } from "@/lib/home-money";
import { METRICS, MODELS, SPAN, sum, valueOf, weekChange, type BotDays, type Metric, type Numbers } from "@/lib/home-numbers";
import { usePlace } from "@/lib/kept-place";
import type { Heard } from "@/lib/known";
import { dayLabel, percent, plural, tokens } from "@/lib/profile";
import { Chart, type Follow, type Reading } from "../resource/chart";
import type { Series } from "../resource/numbers";
import { money } from "../resource/spend";
import { RosterHead } from "../bots/sidebar-bots";
import { RowLine, stepAt } from "./charts";
import { Again, daysOf, NumbersSkeleton, Part, Section } from "./home-parts";
import { few } from "./settings/words";

const DAY = 86_400;
/** Whose the open number is: each one's in the whole window, or on the day somebody points at. */
type Whose = { label: string; values: number[]; all: number };
type Open = Reading & { week: number | null; whose?: Whose[]; /** Whose all of it is, in words. */ of?: string | null; note?: string; say: (n: number) => string };

const whole = new Intl.NumberFormat("en-US");
const brief = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", notation: "compact", maximumFractionDigits: 1 });
const SAY: Record<Metric | "spend", (n: number) => string> = { spend: money, runs: (n) => whole.format(n), tokens, landed: (n) => whole.format(n) };

/** The last 30 days as the chart takes them, a step each, and what there's something to show of. */
function drawn(n: Numbers | null | undefined, spend: ByDay | null | undefined): { series: Series; readings: Open[] } {
  const all: Record<string, number[]> = {};
  const payers = spend?.payers;
  if (payers) all.spend = Array.from({ length: SPAN }, (_, i) => sum(payers.map((p) => p.days[i])));
  if (n) for (const { key } of METRICS) all[key] = n.days.map((d) => valueOf(d, key));
  // Only the agents' computers are known by day yet: then that's what it's called, beside a month that has everything.
  const readings = ([{ key: "spend", label: spend?.partly ? productSaid("machines") : "Spend" }, ...METRICS] as const).flatMap(({ key, label }): Open[] => {
    // Less than a cent is no spend yet.
    if (!all[key] || sum(all[key]) < (key === "spend" ? 0.005 : 1)) return [];
    const say = SAY[key];
    const one: Open = { key, name: label, read: (v) => [say(v)], whole: true, scale: key === "spend" ? undefined : "whole", axis: key === "spend" ? (v) => (v < 1000 ? money(v) : brief.format(v)) : undefined, week: weekChange(all[key]), say };
    if (key === "spend")
      return [
        {
          ...one,
          of: spend!.whose,
          whose: spend!.whose ? payers!.map((p) => ({ label: p.label, values: p.days, all: p.cents / 100 })) : undefined,
          note: spend!.partly ? "What projects cost isn't kept by day yet" : spend!.undated.length ? `Without ${few(spend!.undated)}, which isn't kept by day yet` : "At list price, before what a plan includes",
        },
      ];
    const agents = key === "landed" ? n!.days.map((d) => d.byAgents) : [];
    if (sum(agents)) {
      all.byAgents = agents;
      return [{ ...one, also: { key: "byAgents", name: "by agents" }, whose: [{ label: "You", values: n!.days.map((d) => d.landed) }, { label: "Your agents", values: agents }].map((w) => ({ ...w, all: sum(w.values) })) }];
    }
    return [one];
  });
  const from = (Math.floor(Date.now() / 86_400_000) - SPAN + 1) * DAY;
  // What it says under the chart adds up to this, to the cent.
  const totals = Object.fromEntries(Object.entries(all).map(([k, v]) => [k, k === "spend" ? sum(payers!.map((p) => p.cents)) / 100 : sum(v)]));
  return { series: { range: "30d", step_s: DAY, from, to: from + SPAN * DAY, awake: Array<number>(SPAN).fill(1), series: all, totals }, readings };
}

/**
 * The last 30 days, a day at a time: money first, then what the agents got done and what landed. A
 * number with nothing in it isn't there, and without any the whole part isn't. When they can't be
 * read it says so in the same place, so trying again moves nothing.
 */
export function NumbersPanel({ numbers: n, money: spend, fresh, used, scope }: { numbers: Heard<Numbers | null>; money: ReturnType<typeof useMoney>; /** Nothing was made here yet. */ fresh: boolean; /** Whether anything was used, as far as a plan says so. */ used: boolean; scope: string }) {
  const [picked, pick] = useState<string | null>(null);
  const follow: Follow = useRef(() => {});
  const { series, readings } = useMemo(() => drawn(n.value, spend.byDay), [n.value, spend.byDay]);
  // Together, so no number comes in before the one being read.
  const waits = (n.value === undefined && !n.error) || (spend.byDay === undefined && !spend.lost);
  const noMoney = spend.lost;
  const lost = [...(n.error && !n.value ? [n] : []), ...(noMoney ? [spend] : [])];
  // Nobody did anything, so there's most likely nothing to wait for.
  const none = fresh || (!used && !!n.value && !readings.length);
  // Whoever leaves before it's known finds the place the last visit kept.
  const place = usePlace(daysOf(scope), waits ? (none ? "lost" : "grey") : lost.length ? "lost" : readings.length ? "here" : "none");
  if (waits) return none ? null : <NumbersSkeleton ref={place} readings={1 + (n.value ? readings.filter((r) => r.key !== "spend").length : 0)} payers={spend.expects.whose ? spend.expects.split : []} />;
  const again = () => Promise.all(lost.map((h) => h.again())).then(() => {});
  if (!readings.length)
    return lost.length && !none ? (
      <section ref={place} aria-label="Last 30 days" className="flex flex-col">
        <h2 className="mb-3 flex min-h-8 items-center text-[15px] font-[555] tracking-[-0.025em]">Last {SPAN} days</h2>
        <p role="status" className="flex flex-1 items-center justify-center gap-2 text-[13px] text-muted">
          Couldn&apos;t be read. <Again run={again} />
        </p>
      </section>
    ) : null;
  const open = readings.find((r) => r.key === picked) ?? readings[0];
  return (
    <section ref={place} aria-label="Last 30 days" className="[container:rb/inline-size] [--kind:var(--accent)] [&_.rc-chart]:min-h-0! @max-[675px]:[&_.rc-chart]:grid-rows-[auto_180px]! @max-[675px]:[&_.rc-readings]:grid-cols-2! @min-[676px]:[&_.rc-chart]:h-[236px]">
      <div className="mb-3 flex min-h-8 flex-wrap items-center gap-x-6 gap-y-1">
        <h2 className="flex flex-wrap items-baseline gap-x-2.5 text-[15px] font-[555] tracking-[-0.025em]">
          Last {SPAN} days {open.of && <span className="text-[12.5px] font-normal tracking-normal text-muted">{open.of}</span>}
        </h2>
        <span className="ml-auto flex items-center gap-2.5 text-[12.5px] text-muted">
          {lost.length ? (
            <>
              {noMoney ? "Spend" : "What agents did"} couldn't be read. <Again run={again} />
            </>
          ) : (
            open.week !== null &&
            open.week !== 0 && (
              <span>
                This week {Math.min(999, Math.abs(open.week))}% {open.week > 0 ? "more" : "less"}
                {/* On a phone it would be a line of its own, which nobody can keep a place for. */}
                <span className="@max-[675px]:sr-only"> than the week before</span>
              </span>
            )
          )}
        </span>
      </div>
      <Chart of={{ value: series, at: Math.max(n.at, spend.at), again }} readings={readings} metric={open.key} pick={pick} follow={follow} />
      {(open.whose || open.note) && <Split key={open.key} whose={open.whose} say={open.say} note={open.note} from={series.from} follow={follow} />}
    </section>
  );
}

/** What the open number is made of, following the chart. */
function Split({ whose, say, note, from, follow }: { whose?: Whose[]; say: (n: number) => string; note?: string; from: number; follow: Follow }) {
  const [on, set] = useState<number | null>(null);
  useLayoutEffect(() => {
    follow.current = (at) => set(at === null ? null : Math.floor((at - from) / DAY));
    return () => {
      follow.current = () => {};
    };
  }, [follow, from]);
  return (
    <p className="mt-4 flex flex-wrap gap-x-6 gap-y-1 text-[12.5px] text-muted tabular-nums">
      {whose?.map((w) => (
        <span key={w.label}>
          {w.label} <b className="ml-1 text-[13px] font-[480] text-soft">{say(on === null ? w.all : w.values[on])}</b>
        </span>
      ))}
      {note && <span className="ml-auto max-sm:ml-0">{note}</span>}
    </p>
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
    <Section title="Your bots" aside={`${plural(sum(bots.map((b) => of(b.turns))), "task")}, ${on === null ? `last ${SPAN} days` : on === SPAN - 1 ? "today" : dayLabel(today - SPAN + 1 + on, false)}`}>
      <ul onPointerMove={move} onPointerLeave={() => setOn(null)}>
        {bots.map((b) => (
          <BotRow key={b.row.bot.id} b={b} top={top} on={on} turns={of(b.turns)} minutes={of(b.minutes)} />
        ))}
      </ul>
    </Section>
  );
}

function BotRow({ b: { row: r, turns: days }, top, on, turns, minutes }: { b: BotDays; top: number; on: number | null; turns: number; minutes: number }) {
  const color = useBotColor(r.bot.owner, r.bot.handle, r.bot.avatar);
  return (
    <li className="border-t border-line">
      <Link
        href={botAppHref(r.bot.owner, r.bot.handle)}
        aria-label={`${r.bot.display_name}: ${plural(sum(days), "task")} in the last ${SPAN} days`}
        className="-mx-3 grid h-13 grid-cols-[28px_minmax(0,120px)_minmax(0,1fr)_52px_28px] items-center gap-3 rounded-lg px-3 text-[13.5px] transition-colors duration-150 hover:bg-fg/[0.04]"
      >
        <RosterHead row={r} size={24} />
        <span className="truncate font-medium">{r.bot.display_name}</span>
        <RowLine values={days} top={top} color={colorVars(color).fill} on={on} />
        <span className="text-right text-[12.5px] whitespace-nowrap text-subtle tabular-nums">{minutes > 0 && duration(minutes * 60)}</span>
        <span className="text-right tabular-nums">{turns || ""}</span>
      </Link>
    </li>
  );
}

/** The models the tokens went to, as parts of them all. */
export function ModelsPanel({ models }: { models: Numbers["models"] }) {
  if (!models.length) return null;
  const all = sum(models.map((m) => m.tokens));
  // One left over keeps its name.
  const named = models.length > MODELS ? models.slice(0, MODELS - 1) : models;
  const rest = models.slice(named.length);
  const rows = [...named, ...(rest.length ? [{ model: `${rest.length} others`, tokens: sum(rest.map((m) => m.tokens)) }] : [])];
  return (
    <Section title="Models" aside={`Last ${SPAN} days`}>
      <ul className="space-y-3 pt-1">
        {rows.map((m) => (
          // A model's tokens are what went in and out; the chart counts cached ones too.
          <li key={m.model} title={`${m.model}, ${tokens(m.tokens)} tokens in and out`} className="flex items-center gap-3 text-[13px]">
            <span className="w-[134px] shrink-0 truncate">{modelName(m.model, "")}</span>
            <Part part={m.tokens / Math.max(...models.map((x) => x.tokens))} />
            <span className="w-9 text-right text-muted tabular-nums">{percent(m.tokens, all)}%</span>
          </li>
        ))}
      </ul>
    </Section>
  );
}
