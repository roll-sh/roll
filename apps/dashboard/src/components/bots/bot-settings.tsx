import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Switch } from "@/components/ui";
import { viewerBots, type AuditEntry, type BotAccess, type BotCredential, type BotRow, type BotSchedule, type Teammates } from "@/lib/bots-api";
import { ago, formatDateTime } from "@/lib/time";
import { errorText, Failed, field, ghost, Rows, SavedNote, Section, sheet, solid, useLoad } from "./app-ui";
import { BudgetAlert } from "./bot-page";
import { BotCredentialPicker } from "./credential-picker";
import { LevelToggle } from "./new-bot";
import type { OwnerContext } from "./owner-context";
import { useNow } from "./clock";
import { Schedules } from "./schedules";

/**
 * A bot's settings (docs/code/bots.md §10.2.4): what its turns run on (the picker, §10.3), what it
 * may touch, when it works, and what it may spend, each saved on its own; then removing it.
 */
export function BotSettings({ bot: b, ctx, viewer, onChanged }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; onChanged: (b: BotRow) => void }) {
  const patch = async (body: Parameters<typeof viewerBots.patch>[2]) => onChanged({ ...b, ...(await viewerBots.patch(b.owner, b.handle, body)) });
  return (
    <div className="space-y-12">
      <Section id="runs-on" title="What its turns run on" lead="Which plan or key pays for its work. Each choice says what it means; the lines under them say what a turn would run on now.">
        {ctx ? <RunsOnForm bot={b} ctx={ctx} onSave={patch} /> : <Rows n={3} />}
      </Section>
      <Section id="access" title="What it may touch" lead="Repositories it can read, and those it can push its own branches to. Never more than the person who grants it can.">
        <AccessForm bot={b} repos={ctx?.options?.repos ?? null} />
      </Section>
      <Section id="schedule" title="When it works" lead="Outside these hours new work waits until they start, as it does when a plan's limit resets.">
        <ScheduleForm bot={b} onSave={(schedule) => patch({ schedule })} />
      </Section>
      <Section id="schedules" title="Schedules" lead={`Things @${b.handle} is asked on a schedule. Each run is a chat of its own that no one waits on, so it runs on the owner's setting for unattended work.`}>
        <Schedules bot={b} />
      </Section>
      <Section id="budget" title="What it may spend" lead="Keys cost money per turn; plans don't. At 80% its admins are told; at 100% new work waits until the 1st.">
        <BudgetForm bot={b} onSave={(budget) => patch({ budget })} />
      </Section>
      <Section title="Remove it" lead={`Its sessions end, its memory and instructions go, and @${b.handle} is free to use again. What it pushed stays.`}>
        <Remove bot={b} viewer={viewer} />
      </Section>
    </div>
  );
}

function SaveRow({ dirty, busy, error, saved, label = "Save" }: { dirty: boolean; busy: boolean; error: string | null; saved: number | null; label?: string }) {
  return (
    <div className="flex flex-wrap items-center justify-end gap-3 pt-1">
      {error ? <span className="mr-auto text-[12px] text-danger">{error}</span> : <SavedNote at={saved} />}
      <button type="submit" disabled={!dirty || busy} className={solid}>
        {busy ? <span className="shimmer">Saving…</span> : label}
      </button>
    </div>
  );
}

function useSave() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<number | null>(null);
  const run = (f: () => Promise<unknown>) => async (e?: FormEvent) => {
    e?.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await f();
      setSaved(Date.now());
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, saved, run };
}

function RunsOnForm({ bot: b, ctx, onSave }: { bot: BotRow; ctx: OwnerContext; onSave: (p: { credential: BotCredential; endpoint_id: string | null; teammates: Teammates }) => Promise<void> }) {
  const [v, setV] = useState({ credential: b.credential, endpoint_id: b.endpoint_id, teammates: b.teammates });
  const s = useSave();
  const dirty = v.credential !== b.credential || v.endpoint_id !== b.endpoint_id || v.teammates !== b.teammates;
  return (
    <form onSubmit={s.run(() => onSave(v))} className="space-y-3">
      <BotCredentialPicker bot={b} value={v} onChange={setV} ctx={{ ...ctx, home: b.home.label, settingsHref: `/app/bots/settings?owner=${encodeURIComponent(b.owner)}` }} />
      <SaveRow dirty={dirty && !(v.credential === "endpoint" && !v.endpoint_id)} {...s} />
    </form>
  );
}

function AccessForm({ bot: b, repos }: { bot: BotRow; repos: { repo: string; level: "read" | "write" }[] | null }) {
  const cur = useLoad(() => viewerBots.access(b.owner, b.handle), [b.owner, b.handle]);
  const [rows, setRows] = useState<BotAccess[] | null>(null);
  const s = useSave();
  useEffect(() => {
    if (cur.status === "ready") setRows(cur.data);
  }, [cur.status, cur.data]);
  if (cur.status === "loading" || (cur.status === "ready" && !rows)) return <Rows n={2} />;
  if (cur.status === "error") return <Failed what="its access" error={cur.error} onRetry={() => void cur.reload()} />;
  if (cur.status === "absent" || !rows) return <p className="text-[13px] text-muted">Not readable on this roll yet.</p>;
  const all = [...new Set([...(repos ?? []).map((r) => r.repo), ...rows.map((r) => r.repo)])].sort();
  const dirty = JSON.stringify([...rows].sort((a, c) => a.repo.localeCompare(c.repo))) !== JSON.stringify([...cur.data].sort((a, c) => a.repo.localeCompare(c.repo)));
  return (
    <form onSubmit={s.run(async () => cur.set(await viewerBots.setAccess(b.owner, b.handle, rows)))} className="space-y-3">
      <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
        {all.map((repo) => {
          const row = rows.find((r) => r.repo === repo);
          const max = repos?.find((r) => r.repo === repo)?.level ?? row?.level ?? "read";
          return (
            <li key={repo} className="flex items-center gap-3 px-4 py-2.5">
              <Switch checked={!!row} onChange={(on) => setRows((xs) => (on ? [...(xs ?? []), { repo, level: "read" }] : (xs ?? []).filter((x) => x.repo !== repo)))} aria-label={`@${b.handle} on ${repo}`} />
              <span className={`min-w-0 flex-1 truncate font-mono text-[12.5px] ${row ? "" : "text-subtle"}`}>{repo}</span>
              <LevelToggle value={row?.level ?? "read"} max={max} disabled={!row} onChange={(level) => setRows((xs) => (xs ?? []).map((x) => (x.repo === repo ? { ...x, level } : x)))} label={`Read or write on ${repo}`} />
            </li>
          );
        })}
      </ul>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const BLANK_SCHEDULE: BotSchedule = { mode: "always", days: [1, 2, 3, 4, 5], from: "09:00", to: "18:00", tz: typeof Intl !== "undefined" ? Intl.DateTimeFormat().resolvedOptions().timeZone : "UTC", pause_until: null };

function ScheduleForm({ bot: b, onSave }: { bot: BotRow; onSave: (s: BotSchedule) => Promise<void> }) {
  const base = b.schedule ?? BLANK_SCHEDULE;
  const [v, setV] = useState<BotSchedule>(base);
  const s = useSave();
  const dirty = JSON.stringify(v) !== JSON.stringify(base);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  const pausedFor = v.pause_until && v.pause_until > now ? v.pause_until : null;
  return (
    <form onSubmit={s.run(() => onSave(v))} className={`${sheet} space-y-4 px-4 py-4`}>
      <div className="flex flex-wrap gap-2" role="radiogroup" aria-label="When it works">
        {(["always", "hours"] as const).map((m) => (
          <button key={m} type="button" role="radio" aria-checked={v.mode === m} onClick={() => setV({ ...v, mode: m })} className={`rounded-xl border px-3.5 py-2 text-left transition-colors duration-150 ${v.mode === m ? "border-line-3 bg-fg/[0.04]" : "border-line hover:border-line-2"}`}>
            <span className="block text-[13px] font-medium">{m === "always" ? "Any time" : "Set hours"}</span>
            <span className="block text-[12px] text-muted">{m === "always" ? "It takes work whenever it's asked." : "Only on the days and hours below."}</span>
          </button>
        ))}
      </div>
      {v.mode === "hours" && (
        <div className="bot-arrive flex flex-wrap items-center gap-3">
          <span className="flex gap-1" role="group" aria-label="Days">
            {DAYS.map((d, i) => {
              const on = v.days.includes(i);
              return (
                <button key={d} type="button" aria-pressed={on} onClick={() => setV({ ...v, days: on ? v.days.filter((x) => x !== i) : [...v.days, i].sort() })} className={`h-7 w-10 rounded-lg border text-[12px] transition-colors duration-150 ${on ? "border-line-3 bg-fg/[0.06] text-fg" : "border-line text-subtle hover:text-fg"}`}>
                  {d}
                </button>
              );
            })}
          </span>
          <span className="flex items-center gap-2 text-[12.5px] text-muted">
            <input type="time" aria-label="From" value={v.from} onChange={(e) => setV({ ...v, from: e.target.value })} className={`${field} !w-auto font-mono`} />
            to
            <input type="time" aria-label="To" value={v.to} onChange={(e) => setV({ ...v, to: e.target.value })} className={`${field} !w-auto font-mono`} />
          </span>
          <span className="font-mono text-[12px] text-subtle">{v.tz}</span>
        </div>
      )}
      <div className="flex flex-wrap items-center gap-3 border-t border-line pt-3 text-[12.5px]">
        <span className="text-muted">{pausedFor ? `Paused until ${formatDateTime(pausedFor)}.` : "Pause it for a while:"}</span>
        {pausedFor ? (
          <button type="button" onClick={() => setV({ ...v, pause_until: null })} className={ghost}>
            Resume now
          </button>
        ) : (
          [
            ["1 hour", 3600],
            ["Until tomorrow", 86_400],
            ["A week", 7 * 86_400],
          ].map(([l, sec]) => (
            <button key={l} type="button" onClick={() => setV({ ...v, pause_until: now + (sec as number) })} className={ghost}>
              {l}
            </button>
          ))
        )}
      </div>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

const money = (s: string) => (s.trim() === "" ? null : Math.max(0, Number(s)));

function BudgetForm({ bot: b, onSave }: { bot: BotRow; onSave: (budget: BotRow["budget"]) => Promise<void> }) {
  const [monthly, setMonthly] = useState(b.budget.monthly_usd?.toString() ?? "");
  const [session, setSession] = useState(b.budget.session_usd?.toString() ?? "");
  const [minutes, setMinutes] = useState(String(b.budget.turn_minutes));
  const usage = useLoad(() => viewerBots.usage(b.owner, b.handle), [b.owner, b.handle]);
  const s = useSave();
  const next = { monthly_usd: money(monthly), session_usd: money(session), turn_minutes: Math.max(1, Math.min(240, Number(minutes) || 30)) };
  const dirty = next.monthly_usd !== b.budget.monthly_usd || next.session_usd !== b.budget.session_usd || next.turn_minutes !== b.budget.turn_minutes;
  const spent = usage.status === "ready" ? usage.data.usd : (b.usd_month ?? 0);
  const cap = next.monthly_usd;
  const pct = cap ? Math.min(100, (spent / cap) * 100) : 0;
  return (
    <form onSubmit={s.run(() => onSave(next))} className="space-y-4">
      {cap && spent >= cap * 0.8 ? <BudgetAlert spent={spent} budget={cap} handle={b.handle} /> : null}
      <div className={`${sheet} px-4 py-4`}>
        <div className="flex flex-wrap items-baseline justify-between gap-3">
          <p className="text-[13px]">
            <span className="font-mono text-[18px] font-semibold tracking-[-0.02em] tabular-nums">${spent.toFixed(2)}</span>
            <span className="text-muted"> {cap ? `of $${cap.toFixed(0)}` : "spent"} this month</span>
          </p>
          {usage.status === "ready" && (
            <p className="text-[12px] text-subtle">
              {usage.data.turns} turns · {usage.data.minutes} min ·{" "}
              {usage.data.by_credential.map((c) => `${c.turns} on ${c.mode === "pool" ? "the pool" : c.mode === "endpoint" ? "keys" : "plans"}`).join(", ")}
            </p>
          )}
        </div>
        {cap ? (
          <div className="relative mt-3 h-1.5 overflow-hidden rounded-full bg-line" role="meter" aria-valuemin={0} aria-valuemax={cap} aria-valuenow={spent} aria-label="Spent this month">
            <div className={`h-full rounded-full transition-[width] duration-500 ease-out motion-reduce:transition-none ${pct >= 100 ? "bg-danger" : pct >= 80 ? "bg-fg/75" : "bg-fg/40"}`} style={{ width: `${pct}%` }} />
            <span aria-hidden className="absolute inset-y-0 left-[80%] w-px bg-bg" />
          </div>
        ) : null}
        <div className="mt-4 grid gap-3 sm:grid-cols-3">
          <Money label="A month" value={monthly} onChange={setMonthly} hint="Blank: no limit." />
          <Money label="A session" value={session} onChange={setSession} hint="Blank: no limit." />
          <label className="block space-y-1">
            <span className="block text-[11.5px] text-subtle">Minutes a turn</span>
            <input inputMode="numeric" value={minutes} onChange={(e) => setMinutes(e.target.value.replace(/\D/g, ""))} className={`${field} font-mono`} />
            <span className="block text-[11.5px] text-subtle">A turn past it stops.</span>
          </label>
        </div>
      </div>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

function Money({ label, value, onChange, hint }: { label: string; value: string; onChange: (v: string) => void; hint: ReactNode }) {
  return (
    <label className="block space-y-1">
      <span className="block text-[11.5px] text-subtle">{label}</span>
      <span className="relative block">
        <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 font-mono text-[13px] text-subtle">$</span>
        <input inputMode="decimal" value={value} onChange={(e) => onChange(e.target.value.replace(/[^\d.]/g, ""))} placeholder="none" className={`${field} pl-6 font-mono`} />
      </span>
      <span className="block text-[11.5px] text-subtle">{hint}</span>
    </label>
  );
}

function Remove({ bot: b }: { bot: BotRow; viewer: string | null }) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="flex flex-wrap items-center gap-3">
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          if (!(await confirmAction(`Remove @${b.handle}? Its sessions end and its memory goes. What it pushed stays.`, { action: "Remove", danger: true }))) return;
          setBusy(true);
          try {
            await viewerBots.remove(b.owner, b.handle);
            void navigate({ href: "/app/bots" });
          } catch (e) {
            setError(errorText(e));
            setBusy(false);
          }
        }}
        className="inline-flex h-7 items-center rounded-lg border border-danger/40 px-2.5 text-[12.5px] text-danger transition-colors duration-150 hover:bg-danger/[0.08] disabled:opacity-40"
      >
        Remove @{b.handle}
      </button>
      {error && <span className="text-[12px] text-danger">{error}</span>}
    </div>
  );
}

/** The settings' fields by the names of the sections that hold them on the settings pages. */
const OWNER_SETTING: Record<string, string> = {
  default_credential: "the default",
  default_endpoint: "the default",
  unattended: "what runs when no one is waiting",
  unattended_endpoint: "what runs when no one is waiting",
  asker_fallback: "what an asker with no plan gets",
  personal_bots: "members' own bots",
  second_person: "the second-person rule",
  digest_hour: "the daily digest",
  tz: "the daily digest",
};
const POOL_SETTING: Record<string, string> = {
  pool_for: "who can use it",
  join_policy: "whose accounts",
  strategy: "which account a turn uses",
  when_limited: "what happens when every account is limited",
  fallback_endpoint: "what happens when every account is limited",
  max_live: "its limits",
  monthly_usd: "its limits",
};

/** "the default and the daily digest": each field once, by its section's name. */
function settingNames(d: Record<string, unknown>, names: Record<string, string>): string {
  const said = [...new Set(Object.keys(d).map((k) => names[k] ?? "a setting"))];
  if (!said.length) return "a setting";
  return said.length === 1 ? said[0] : `${said.slice(0, -1).join(", ")} and ${said.at(-1)}`;
}

/** What an audit row says, in words. */
export function auditLine(a: AuditEntry): string {
  const d = a.detail as Record<string, unknown>;
  const s = (k: string) => (d[k] === null || d[k] === undefined ? "" : String(d[k]));
  switch (a.action) {
    case "bot.created":
      return `made @${s("handle")}`;
    case "bot.instructions":
      return `saved instructions version ${s("rev")}`;
    case "bot.memory.add":
      return `added to its memory: “${s("text")}”`;
    case "bot.memory.edit":
      return `edited a memory: “${s("text")}”`;
    case "bot.memory.forget":
      return `made it forget “${s("text")}”`;
    case "bot.model":
      return `changed its model from ${s("from")} to ${s("to")}`;
    case "bot.access":
      return d.repo ? `gave it ${s("level")} access to ${s("repo")}` : `changed what it may touch (${s("repos")} repositories)`;
    case "bot.budget":
      return d.monthly_usd !== undefined ? `set its budget to $${s("monthly_usd")} a month` : "changed its budget";
    case "bot.budget.alert":
      return `told its admins it reached ${s("percent")}% of its budget`;
    case "bot.budget.spent":
      return `held its work: its $${s("usd")} for the month is spent`;
    case "bot.pause":
      return "paused it";
    case "bot.resume":
      return "resumed it";
    case "bot.estop":
      return d.on ? "pressed its emergency stop" : "turned it back on after an emergency stop";
    case "bots.estop":
      return d.on ? "stopped every bot" : "turned bots back on";
    case "bots.settings":
      return `changed ${settingNames(d, OWNER_SETTING)} in the bots' settings`;
    case "pool.created":
      return `made the pool on ${s("host") === "machine" ? "a computer" : "a roll sandbox"}`;
    case "pool.removed":
      return "removed the pool and every sign-in in it";
    case "pool.account.added":
      return "added an account to the pool";
    case "pool.account.removed":
      return "took an account out of the pool";
    case "pool.account.cap":
      return `capped an account at ${s("cap_percent")}%`;
    case "pool.account":
      return "changed a pool account";
    case "pool.strategy":
      return `set the pool's routing to ${({ fill_first: "fill one, then the next", round_robin: "take turns", weighted: "by weight" } as Record<string, string>)[s("strategy")] ?? s("strategy").replaceAll("_", " ")}`;
    case "pool.settings":
      return `changed ${settingNames(d, POOL_SETTING)} in the pool`;
    default:
      return a.action.replace(/^bots?\./, "").replace(/[._]/g, " ");
  }
}

/** Who did what, newest first, fifty at a time. */
export function AuditLog({ owner, handle, read }: { owner: string; handle?: string; read?: (before?: number) => Promise<AuditEntry[]> }) {
  const reader = read ?? ((before?: number) => viewerBots.audit(owner, handle!, before));
  const first = useLoad(() => reader(), [owner, handle]);
  const [more, setMore] = useState<AuditEntry[]>([]);
  const [done, setDone] = useState(false);
  const [busy, setBusy] = useState(false);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  if (first.status === "loading") return <Rows n={5} />;
  if (first.status === "absent") return <p className="text-[13px] text-muted">Only its admins and its person read its audit log.</p>;
  if (first.status === "error") return <Failed what="the audit log" error={first.error} onRetry={() => void first.reload()} />;
  const rows = [...first.data, ...more];
  if (!rows.length) return <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>Nothing yet.</div>;
  return (
    <div className="space-y-3">
      <ol className={`${sheet} divide-y divide-line overflow-hidden`}>
        {rows.map((a) => (
          <li key={a.id} className="flex items-baseline gap-3 px-4 py-2.5 text-[13px]">
            <span className="min-w-0 flex-1">
              <span className="font-medium">{a.actor === "roll" ? "roll" : `@${a.actor}`}</span> <span className="text-fg/80">{auditLine(a)}</span>
            </span>
            <time dateTime={new Date(a.at * 1000).toISOString()} title={formatDateTime(a.at)} className="shrink-0 text-[12px] text-subtle tabular-nums">
              {ago(a.at, now)}
            </time>
          </li>
        ))}
      </ol>
      {!done && rows.length >= 50 && (
        <button
          type="button"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            const next = await reader(rows.at(-1)!.at).catch(() => []);
            setMore((m) => [...m, ...next]);
            if (next.length < 50) setDone(true);
            setBusy(false);
          }}
          className={ghost}
        >
          {busy ? <span className="shimmer">Reading…</span> : "Older"}
        </button>
      )}
    </div>
  );
}

