/**
 * The gateway popup's Overview and Usage (docs/code/gateway.md, "The popup"): a few big numbers, its
 * accounts with how much of the week each answered, a stacked chart by model, and one list grouped
 * by key, machine, model or account. Everything comes from the host's `gateway.status` and
 * `gateway.usage` (rolled up by the hour there); nothing is a bill: worth is at list prices.
 */

import { useEffect, useMemo, useState } from "react";
import { IDENTITY_COLORS, type GatewayAccount, type IdentityColor, type UsageBucket, type UsageBy, type UsageReport, type UsageRow } from "@/lib/agents-api";
import { compact, metricOf, rowsInRange, stackUsage, usageTotals, usd } from "@/lib/agents-gateway";
import { useTeam } from "@/lib/bots-team";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BotChip } from "@/components/bots/bot-chip";
import { signinName } from "@/lib/model-access";
import { Monogram, tint } from "../identity";
import { ProviderMarks } from "../model-access";
import { AccountLogo, modelLogo } from "../account-logos";
import { cn, Segmented, Select } from "../ui";
import type { GatewayView } from "./popup";
import { message, Problem, smallBtn } from "./shared";
import { StackedColumns, useColours } from "./usage";

const HOUR = 3_600_000;
const DAY = 24 * HOUR;

/** `gateway.usage` for `[from, to)`, again whenever those change (and while the host is connected). */
export function useUsage(view: GatewayView | null, from: number, to: number, by: UsageBy, bucket: UsageBucket): { report: UsageReport | null; problem: string | null } {
  const { gw, live } = view ?? {};
  const [report, setReport] = useState<UsageReport | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    if (!gw || !live) return;
    let on = true;
    gw.usage(from, to, by, bucket).then(
      (r) => on && (setReport(r), setProblem(null)),
      (e: unknown) => on && setProblem(message(e)),
    );
    return () => {
      on = false;
    };
    // `gw` is rebuilt with the host's record; the query changes only with these.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [from, to, by, bucket, live]);
  return { report, problem };
}

/** The end of today (UTC), so a window's buckets are whole days. */
const endOfToday = () => Math.ceil(Date.now() / DAY) * DAY;

const tokens = (rows: readonly UsageRow[]) => rows.reduce((a, r) => a + metricOf(r, "tokens"), 0);
const sumBy = (rows: readonly UsageRow[]) => {
  const m = new Map<string, UsageRow[]>();
  for (const r of rows) m.set(r.key, [...(m.get(r.key) ?? []), r]);
  return m;
};

/** A big number, its label over it and a line under it. */
export function Big({ label, value, line, mono = true, dot }: { label: string; value: string; line?: string; mono?: boolean; dot?: string }) {
  return (
    <div className="min-w-0">
      <dt className="text-[12px] text-subtle">{label}</dt>
      <dd className={cn("mt-1 flex items-center gap-2 text-[28px] leading-none font-semibold", mono ? "font-mono tracking-[-0.04em] tabular-nums" : "tracking-[-0.04em]")}>
        {dot && <span className={cn("size-2 shrink-0 rounded-full", dot)} aria-hidden />}
        {value}
      </dd>
      {line && <dd className="mt-1.5 truncate text-[12px] text-muted">{line}</dd>}
    </div>
  );
}

export function Panel({ title, action, children, className }: { title?: string; action?: React.ReactNode; children: React.ReactNode; className?: string }) {
  return (
    <section aria-label={title} className={cn("rounded-xl border border-line-2 bg-panel inset-shadow-highlight", className)}>
      {title && (
        <div className="flex items-center gap-3 px-4 pt-3.5 pb-1">
          <h3 className="flex-1 text-[13px] font-semibold tracking-[-0.01em]">{title}</h3>
          {action}
        </div>
      )}
      {children}
    </section>
  );
}

/** A thin bar: `share` of it filled. */
export function Bar({ share, className, style }: { share: number; className?: string; style?: React.CSSProperties }) {
  return (
    <span className="relative block h-1 w-full overflow-hidden rounded-full bg-fg/[0.08]" aria-hidden>
      <span className={cn("absolute inset-y-0 left-0 rounded-full", className ?? "bg-muted")} style={{ width: `${Math.max(0, Math.min(1, share)) * 100}%`, ...style }} />
    </span>
  );
}

const days = (ms: number) => {
  const d = Math.floor(ms / DAY);
  if (d >= 1) return `${d} day${d === 1 ? "" : "s"}`;
  const h = Math.floor(ms / HOUR);
  return h >= 1 ? `${h} hour${h === 1 ? "" : "s"}` : "a few minutes";
};

export const pct = (part: number, all: number) => (all > 0 && part > 0 ? `${((part / all) * 100).toFixed(part / all < 0.1 ? 1 : 0)}%` : "0%");

// ── Overview ──

export function OverviewPane({ view, onAccounts }: { view: GatewayView; onAccounts: () => void }) {
  const to = useMemo(endOfToday, []);
  const { report, problem } = useUsage(view, to - 7 * DAY, to, "account", "day");
  const rows = useMemo(() => (report ? rowsInRange(report) : []), [report]);
  const totals = usageTotals(rows);
  const byAccount = useMemo(() => sumBy(rows), [rows]);
  const viaAccounts = tokens(rows.filter((r) => r.key));
  const run = view.info?.run;
  const down = (view.status?.upstreams ?? []).filter((u) => u.circuit === "open").map((u) => view.info?.settings.upstreams?.find((x) => x.id === u.upstream)?.name ?? u.upstream);
  const failing = (view.info?.accounts ?? []).filter((a) => a.state === "failed" || a.state === "signed_out");
  const status =
    !view.host || !view.live
      ? { value: view.host ? "Offline" : "Gone", dot: "bg-faint", line: view.host ? `${view.hostName} isn't connected` : "its computer was removed from roll" }
      : run?.state === "running"
        ? {
            value: failing.length ? "Needs a look" : "Healthy",
            dot: failing.length ? "bg-danger" : "bg-ok",
            line: [`up ${days(Date.now() - run.since)} on ${view.hostName}`, ...down.map((d) => `${d} isn't answering`), ...failing.map((a) => `${signinName(a.provider)} needs a sign-in`)].join(" · "),
          }
        : run?.state === "failed"
          ? { value: "Can't start", dot: "bg-danger", line: run.error }
          : { value: "Stopped", dot: "bg-faint", line: `on ${view.hostName}` };
  return (
    <div className="space-y-5">
      <dl className="grid grid-cols-1 gap-5 sm:grid-cols-3 sm:gap-8 lg:flex lg:gap-14">
        <Big label="Status" value={status.value} mono={false} dot={status.dot} line={status.line} />
        <Big label="This week" value={report ? compact(totals.tokens) : "–"} line={`tokens · ${totals.requests.toLocaleString("en-US")} requests`} />
        <Big label="Errors" value={report ? pct(totals.errors, totals.requests) : "–"} line={totals.errors ? `${totals.errors.toLocaleString("en-US")} of ${totals.requests.toLocaleString("en-US")} requests` : "none this week"} />
      </dl>
      {problem && <Problem>{problem}</Problem>}
      <Panel
        title="Accounts"
        action={
          <button type="button" onClick={onAccounts} className={smallBtn}>
            Connect
          </button>
        }
      >
        <AccountRows accounts={view.info?.accounts ?? []} tokensOf={(id) => tokens(byAccount.get(id) ?? [])} all={viaAccounts} onConnect={onAccounts} />
      </Panel>
    </div>
  );
}

const accountState = (a: GatewayAccount) => (a.state === "cooling" ? "bg-accent" : a.state === "failed" || a.state === "signed_out" ? "bg-danger" : "bg-ok");

function AccountRows({ accounts, tokensOf, all, onConnect }: { accounts: readonly GatewayAccount[]; tokensOf: (id: string) => number; all: number; onConnect: () => void }) {
  if (!accounts.length)
    return (
      <div className="flex flex-col items-center gap-3 px-4 pt-4 pb-6 text-center">
        <ProviderMarks className="gap-2.5 [&>svg]:size-4" />
        <p className="text-[12.5px] text-muted">Every machine on the gateway uses the accounts you connect.</p>
        <button type="button" onClick={onConnect} className={smallBtn}>
          Connect an account
        </button>
      </div>
    );
  return (
    <ul className="divide-y divide-line px-4 pb-1.5">
      {accounts.map((a) => {
        const used = tokensOf(a.id);
        const resting = a.state === "cooling" && a.cooling_until && a.cooling_until > Date.now() ? Math.max(1, Math.ceil((a.cooling_until - Date.now()) / 60_000)) : null;
        const who = a.email ? `${a.email.split("@")[0]}@…` : (a.label ?? "");
        return (
          <li key={a.id} className="flex items-center gap-3 py-3">
            <span className="relative grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-fg inset-shadow-highlight" aria-hidden>
              <AccountLogo provider={a.provider} />
              <span className={cn("absolute -right-0.5 -bottom-0.5 size-2 rounded-full ring-2 ring-(--panel)", accountState(a))} />
            </span>
            <div className="min-w-0 flex-1">
              <p className="truncate text-[13px]" title={a.email}>
                {signinName(a.provider)}
                {who && <span className="text-muted"> · {who}</span>}
              </p>
              <p className="truncate text-[12px] text-subtle">{a.state === "failed" || a.state === "signed_out" ? (a.error ?? "Signed out: connect it again") : `${a.label ? `${a.label} ` : `${signinName(a.provider)} `}subscription`}</p>
            </div>
            <span className="w-36 shrink-0 text-right text-[12px] text-muted max-sm:hidden">{resting ? `resting ${resting} min` : `${pct(used, all)} of the week`}</span>
            <span className="w-24 shrink-0 sm:w-40">
              <Bar share={all ? used / all : 0} className={resting ? "bg-accent/70" : "bg-muted"} />
            </span>
          </li>
        );
      })}
    </ul>
  );
}

// ── Usage ──

type Span = "day" | "week" | "month";
const SPANS: { value: Span; label: string }[] = [
  { value: "day", label: "Day" },
  { value: "week", label: "Week" },
  { value: "month", label: "Month" },
];
const SPAN_MS: Record<Span, number> = { day: DAY, week: 7 * DAY, month: 30 * DAY };
const LAST: Record<Span, string> = { day: "yesterday", week: "last week", month: "last month" };

type Group = Extract<UsageBy, "client" | "machine" | "model" | "account">;
const GROUPS: { value: Group; label: string }[] = [
  { value: "client", label: "Keys" },
  { value: "machine", label: "Machines" },
  { value: "model", label: "Models" },
  { value: "account", label: "Accounts" },
];

const utc = (t: number, o: Intl.DateTimeFormatOptions) => new Date(t).toLocaleString("en-US", { ...o, timeZone: "UTC" });

/** A group's own colour, by its key: the same key the same colour in every list. */
function colourOf(key: string): IdentityColor {
  let h = 0;
  for (const c of key) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return IDENTITY_COLORS[h % IDENTITY_COLORS.length];
}

export function UsagePane({ view }: { view: GatewayView }) {
  const [span, setSpan] = useState<Span>("week");
  const [group, setGroup] = useState<Group>("client");
  const bucket: UsageBucket = span === "day" ? "hour" : "day";
  const to = useMemo(() => (span === "day" ? Math.ceil(Date.now() / HOUR) * HOUR : endOfToday()), [span]);
  const from = to - SPAN_MS[span];
  // Twice the span by model: the chart, and the span before for the comparison.
  const models = useUsage(view, from - SPAN_MS[span], to, "model", bucket);
  const accounts = useUsage(view, from, to, "account", bucket);
  const list = useUsage(view, from, to, group, bucket);
  const shown = useMemo(() => (models.report ? { ...models.report, from } : null), [models.report, from]);
  const now = useMemo(() => (shown ? rowsInRange(shown) : []), [shown]);
  const before = useMemo(() => (models.report ? models.report.rows.filter((r) => r.at < from) : []), [models.report, from]);
  const t = usageTotals(now);
  const prev = usageTotals(before);
  const stack = useMemo(() => (shown ? stackUsage(shown, "tokens") : null), [shown]);
  const colour = useColours(stack?.series.map((s) => s.key) ?? [], "gateway-popup");
  const inputs = now.reduce((a, r) => a + r.input_tokens + r.cache_read_tokens + r.cache_write_tokens, 0);
  const onKeys = (accounts.report ? rowsInRange(accounts.report) : []).filter((r) => !r.key).reduce((a, r) => a + r.cost_micros, 0);
  const change = prev.requests ? Math.round(((t.requests - prev.requests) / prev.requests) * 100) : null;
  const paid = !accounts.report ? "from list prices" : onKeys === 0 && t.requests ? "you paid $0: subscriptions" : onKeys < t.cost_micros ? `${usd(onKeys)} of it on API keys` : "from list prices: an estimate";
  const label = span === "day" ? (x: number) => utc(x, { hour: "2-digit", hour12: false }) : span === "week" ? (x: number) => utc(x, { weekday: "short" }) : (x: number) => utc(x, { month: "short", day: "numeric" });
  const long = span === "day" ? (x: number) => utc(x, { weekday: "short", hour: "2-digit", minute: "2-digit", hour12: false }) : (x: number) => utc(x, { weekday: "short", month: "short", day: "numeric" });
  const problem = models.problem ?? list.problem ?? accounts.problem;

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-start gap-x-8 gap-y-4">
        <dl className="flex flex-1 flex-wrap gap-x-10 gap-y-4 lg:gap-x-14">
          <Big label="Tokens" value={shown ? compact(t.tokens) : "–"} line={`${pct(t.cache_read_tokens, inputs)} from cache`} />
          <Big label="Requests" value={shown ? t.requests.toLocaleString("en-US") : "–"} line={change === null ? `none ${LAST[span]}` : `${change >= 0 ? "+" : ""}${change}% on ${LAST[span]}`} />
          <Big label="Worth at list prices" value={shown ? usd(t.cost_micros) : "–"} line={paid} />
        </dl>
        <Segmented label="Usage over" value={span} onChange={setSpan} options={SPANS} />
      </div>
      {problem && <Problem>{problem}</Problem>}
      <Panel className="px-4 pt-4 pb-3">
        {stack ? (
          <>
            <StackedColumns stack={stack} metric="tokens" colour={colour} name={(k) => k || "Unknown"} label={label} long={long} />
            <ul className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-[11.5px]" aria-label="Models">
              {stack.series.map((s) => (
                <li key={s.key} className="flex items-center gap-1.5">
                  <span className="size-2 rounded-[2px]" style={{ background: colour(s.key) }} aria-hidden />
                  <ModelMark model={s.key} className="size-3 text-subtle" />
                  <span className="text-muted">{s.key.startsWith("\u0000") ? "Other" : s.key}</span>
                </li>
              ))}
            </ul>
          </>
        ) : (
          <div className="h-[168px]" aria-busy />
        )}
      </Panel>
      <div className="flex items-center gap-3">
        <Select label="Group usage by" className="w-32" value={group} onChange={setGroup} options={GROUPS} />
        <span className="text-[12px] text-subtle">or {GROUPS.filter((g) => g.value !== group).map((g) => g.label.toLowerCase()).join(", ")}</span>
      </div>
      <GroupList view={view} group={group} report={list.report} />
    </div>
  );
}

function GroupList({ view, group, report }: { view: GatewayView; group: Group; report: UsageReport | null }) {
  const rows = useMemo(() => (report && report.by === group ? [...sumBy(rowsInRange(report)).entries()].map(([key, rs]) => ({ key, ...usageTotals(rs) })).filter((r) => r.requests > 0).sort((a, b) => b.tokens - a.tokens || a.key.localeCompare(b.key)) : null), [report, group]);
  const team = useTeam();
  if (!rows) return <Panel className="h-24">{null}</Panel>;
  const all = rows.reduce((a, r) => a + r.tokens, 0);
  const clients = view.info?.clients ?? [];
  /** A bot's own key (docs/code/bots.md §6.1): made by the bot, it shows as the bot, with its face. */
  const botOf = (key: string) => {
    const by = group === "client" ? clients.find((x) => x.id === key)?.created_by : undefined;
    return by?.startsWith("bot_") ? (team.bots.find((b) => b.id === by) ?? { handle: clients.find((x) => x.id === key)?.name.replace(/^@/, "") ?? "", display_name: null, owner: null, avatar: null }) : null;
  };
  /** The mark for a row: its account's provider, or its model's maker. */
  const mark = (key: string) => {
    if (group === "account") {
      const a = view.info?.accounts?.find((x) => x.id === key);
      return a ? <AccountLogo provider={a.provider} className="size-3.5" /> : null;
    }
    if (group === "model") return <ModelMark model={key} className="size-3.5" />;
    return null;
  };
  const describe = (key: string): { name: string; line: string } => {
    if (group === "client") {
      const c = clients.find((x) => x.id === key);
      if (!key) return { name: "Without a key", line: "the host's own clients" };
      if (!c) return { name: "A revoked key", line: "no longer works" };
      const bot = botOf(key);
      if (bot) return { name: bot.display_name ?? c.name, line: `@${bot.handle}` };
      if (c.public) return { name: c.name, line: [c.tools?.join(", "), c.last4 && `key …${c.last4}`].filter(Boolean).join(" · ") || "a key on its public address" };
      return { name: c.name, line: "a machine on the gateway" };
    }
    if (group === "machine") return key ? { name: view.machines.find((m) => m.id === key)?.name ?? key, line: "a machine on the gateway" } : { name: "Through its public address", line: "keys, not machines" };
    if (group === "account") {
      const a = view.info?.accounts?.find((x) => x.id === key);
      return !key ? { name: "API keys", line: "upstreams, not subscriptions" } : a ? { name: `${signinName(a.provider)} · ${a.email?.split("@")[0] ?? ""}@…`, line: `${a.label ? `${a.label} ` : ""}subscription` } : { name: "A removed account", line: "" };
    }
    return { name: key || "Unknown", line: "" };
  };
  if (!rows.length) return <p className="text-[12.5px] text-subtle">Nothing in this range yet.</p>;
  return (
    <Panel>
      <ul className="divide-y divide-line px-4">
        {rows.map((r) => {
          const d = describe(r.key);
          const colour = colourOf(r.key || group);
          const bot = botOf(r.key);
          return (
            <li key={r.key} className="flex items-center gap-3 py-3" style={tint(colour)}>
              {bot?.owner ? (
                <BotAvatar owner={bot.owner} handle={bot.handle} avatar={bot.avatar} size={28} className="shrink-0" />
              ) : mark(r.key) ? (
                <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-(--tint)/15 text-fg" aria-hidden>
                  {mark(r.key)}
                </span>
              ) : (
                <Monogram text={(d.name.match(/[A-Za-z0-9]/)?.[0] ?? "?").toUpperCase()} color={colour} className="size-7" />
              )}
              <div className="min-w-0 flex-1">
                <p className="flex min-w-0 items-center gap-1.5 text-[13px]">
                  <span className="truncate">{d.name}</span>
                  {bot && <BotChip />}
                </p>
                <p className="truncate text-[12px] text-subtle">{[d.line, `${compact(r.requests)} request${r.requests === 1 ? "" : "s"}`].filter(Boolean).join(" · ")}</p>
              </div>
              <span className="w-24 shrink-0 sm:w-48">
                <Bar share={all ? r.tokens / all : 0} className="bg-(--tint)" />
              </span>
              <span className="w-16 shrink-0 text-right font-mono text-[12.5px] tabular-nums">{compact(r.tokens)}</span>
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}

/** A model's maker's mark, when its name says who (`claude-*`, `gpt-*`, `gemini-*`); nothing otherwise. */
export function ModelMark({ model, className }: { model: string; className?: string }) {
  const Logo = modelLogo(model);
  return Logo ? <Logo className={cn("shrink-0", className)} aria-hidden /> : null;
}
