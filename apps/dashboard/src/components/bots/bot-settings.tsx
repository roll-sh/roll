import { closeTeammate, isExpandedPage } from "@/lib/bots-panel";
import { useNavigate } from "@tanstack/react-router";
import { ChevronRight, OctagonX } from "lucide-react";
import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { Select } from "@/components/agents/ui/select";
import { confirmAction } from "@/components/confirm-dialog";
import { Switch } from "@/components/ui";
import { viewerBots, type AuditEntry, type BotAccess, type BotCredential, type BotRow, type HomeInput, type Teammates } from "@/lib/bots-api";
import { botColor, faceSeeds, type BotColor } from "@/lib/bot-color";
import { KEY_MONTHLY_USD, modelName, providerName, runsOn } from "@/lib/bot-state";
import { cronText } from "@/lib/automations-ui";
import { dropTeamBot } from "@/lib/bots-team";
import { ago, formatDateTime } from "@/lib/time";
import { BudgetAlert, errorText, Failed, field, ghost, Rows, SavedNote, sheet, solid, useLoad } from "./app-ui";
import { BotCredentialPicker } from "./credential-picker";
import { ColorRow, colorName, FaceRow } from "./look";
import { MemoryList } from "./memory-list";
import { InstructionsEditor } from "./instructions-editor";
import { predict, type OwnerContext } from "./owner-context";
import { useNow } from "./clock";
import { Schedules } from "./schedules";

export const SETTINGS_GROUPS = ["look", "work", "model", "access", "schedules", "activity", "advanced"] as const;
export type SettingsGroup = (typeof SETTINGS_GROUPS)[number];

/**
 * A bot's settings as one calm sheet (docs/code/bots.md §10.2): plain headings, each group folded
 * to one line that says its current value, one open at a time. Look (name, face, colour), What it
 * does (role, instructions, memory), Model (what runs it, where, and who pays), Access, Schedules,
 * Activity (the audit log), then Advanced (budget, who sees it, leading, the emergency stop,
 * removing it). The teammate panel slides it over the chat; the expanded page has it beside.
 */
export function BotSettings({ bot: b, ctx, viewer, onChanged, open: first = null }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; onChanged: (b: BotRow) => void; open?: SettingsGroup | null }) {
  const [open, setOpen] = useState<SettingsGroup | null>(first);
  useEffect(() => setOpen(first), [first]);
  const patch = async (body: Parameters<typeof viewerBots.patch>[2]) => onChanged({ ...b, ...(await viewerBots.patch(b.owner, b.handle, body)) });
  const toggle = (g: SettingsGroup) => setOpen((o) => (o === g ? null : g));
  const access = useLoad(() => viewerBots.access(b.owner, b.handle), [b.owner, b.handle]);
  const decision = predict(b, ctx, viewer);
  const limit = b.budget.monthly_usd ?? KEY_MONTHLY_USD;
  const g = (id: SettingsGroup, title: string, value: ReactNode, children: ReactNode) => (
    <Group id={id} title={title} value={value} open={open === id} onToggle={() => toggle(id)}>
      {children}
    </Group>
  );
  return (
    <div className="divide-y divide-line">
      {g("look", "Look", `${b.display_name} · ${colorName(botColor(b.owner, b.handle, b.avatar))}`, <LookForm bot={b} onSave={patch} />)}
      {g(
        "work",
        "What it does",
        b.role || "Nothing said yet",
        <div className="space-y-6">
          <RoleForm bot={b} onSave={(role) => patch({ role })} />
          <InstructionsEditor owner={b.owner} handle={b.handle} onSaved={(rev) => onChanged({ ...b, instructions_rev: rev })} />
          <div>
            <h3 className="mb-2 text-[12.5px] font-medium text-muted">What it remembers</h3>
            <MemoryList owner={b.owner} handle={b.handle} />
          </div>
        </div>,
      )}
      {g(
        "model",
        "Model",
        `${modelName(b.model, b.provider)}${b.effort ? `, ${b.effort}` : ""} · on ${b.home.label}`,
        <div className="space-y-6">
          <ModelForm bot={b} ctx={ctx} onSave={patch} />
          <WhoPays line={decision?.kind === "run" ? upper(runsOn(decision.credential, null).replace(/^runs on /, "")) + " pays for its work now." : "Nothing pays for it yet."}>
            {ctx ? <RunsOnForm bot={b} ctx={ctx} onSave={patch} /> : <Rows n={3} />}
          </WhoPays>
        </div>,
      )}
      {g("access", "Access", access.status === "ready" ? accessLine(access.data) : "…", <AccessForm bot={b} repos={ctx?.options?.repos ?? null} cur={access} />)}
      {g("schedules", "Schedules", "Ask it something on a schedule", <Schedules bot={b} manage={!!ctx?.options?.manage} bare />)}
      {g("activity", "Activity", "Who changed what, and when", <AuditLog owner={b.owner} handle={b.handle} />)}
      {g(
        "advanced",
        "Advanced",
        b.budget.monthly_usd != null || (b.usd_month ?? 0) > 0 ? `$${(b.usd_month ?? 0).toFixed(2)} of $${limit} this month` : "Budget, who sees it, stopping it",
        <AdvancedForm bot={b} ctx={ctx} viewer={viewer} onSave={patch} onChanged={onChanged} />,
      )}
    </div>
  );
}

const upper = (s: string) => (s ? s[0].toUpperCase() + s.slice(1) : s);

function accessLine(rows: BotAccess[]): string {
  if (!rows.length) return "No repositories yet";
  const w = rows.filter((r) => r.level === "write").length;
  const n = `${rows.length} ${rows.length === 1 ? "repository" : "repositories"}`;
  return w === rows.length ? `Works in ${n}` : w ? `${n}, writes to ${w}` : `Reads ${n}`;
}

/** Who pays, in one sentence; the choices only when the person asks to change it. */
function WhoPays({ line, children }: { line: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <h3 className="text-[12.5px] font-medium text-muted">Who pays</h3>
      <p className="mt-0.5 text-[12.5px] text-subtle">
        {line}{" "}
        <button type="button" aria-expanded={open} onClick={() => setOpen((o) => !o)} className="text-accent outline-none hover:underline focus-visible:underline">
          {open ? "Done" : "Change"}
        </button>
      </p>
      <Collapse open={open}>
        <div className="pt-3">{children}</div>
      </Collapse>
    </div>
  );
}

/** One group: its heading and current value in a row that opens it (the height eases). Bots' settings use it too. */
export function Group({ id, title, value, open, onToggle, children, wide = false }: { id: string; title: string; value: ReactNode; open: boolean; onToggle: () => void; children: ReactNode; wide?: boolean }) {
  return (
    <section id={`bot-${id}`} className="scroll-mt-4">
      <button type="button" aria-expanded={open} onClick={onToggle} className="group flex w-full items-center gap-3 py-3 text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/60 rounded-md">
        <span className={`${wide ? "w-36 sm:w-48" : "w-28"} shrink-0 text-[13px] font-medium`}>{title}</span>
        <span className={`min-w-0 flex-1 truncate text-[12.5px] text-muted transition-opacity duration-150 ${open ? "opacity-0" : ""}`}>{value}</span>
        <ChevronRight aria-hidden className={`size-4 shrink-0 text-subtle transition-transform duration-200 group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </button>
      <Collapse open={open}>
        <div className="pt-1 pb-5">{children}</div>
      </Collapse>
    </section>
  );
}

function LookForm({ bot: b, onSave }: { bot: BotRow; onSave: (p: Parameters<typeof viewerBots.patch>[2]) => Promise<void> }) {
  const own = b.avatar.kind === "generated" ? (b.avatar.seed ?? null) : null;
  const [name, setName] = useState(b.display_name);
  const [seed, setSeed] = useState<string | null>(own);
  const [seeds, setSeeds] = useState<(string | null)[]>(() => [own, ...faceSeeds(7)]);
  const [color, setColor] = useState<BotColor>(() => botColor(b.owner, b.handle, b.avatar));
  const s = useSave();
  const was = botColor(b.owner, b.handle, b.avatar);
  const dirty = name.trim() !== b.display_name || seed !== own || color !== was || (b.avatar.kind === "generated" && !b.avatar.color);
  return (
    <form onSubmit={s.run(() => onSave({ display_name: name.trim() || b.display_name, avatar: { kind: "generated", seed, color } }))} className="space-y-4">
      <label className="block space-y-1">
        <span className="block text-[11.5px] text-subtle">Name</span>
        <input value={name} maxLength={60} onChange={(e) => setName(e.target.value)} className={`${field} max-w-xs`} />
      </label>
      <div className="space-y-1.5">
        <span className="block text-[11.5px] text-subtle">Face</span>
        <FaceRow owner={b.owner} handle={b.handle} seeds={seeds} value={seed} color={color} onPick={setSeed} onShuffle={() => setSeeds([seed, ...faceSeeds(7)])} size={32} />
      </div>
      <div className="space-y-1.5">
        <span className="block text-[11.5px] text-subtle">Colour</span>
        <ColorRow value={color} onPick={setColor} />
      </div>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

function RoleForm({ bot: b, onSave }: { bot: BotRow; onSave: (role: string) => Promise<void> }) {
  const [role, setRole] = useState(b.role);
  const s = useSave();
  return (
    <form onSubmit={s.run(() => onSave(role.trim()))} className="space-y-2">
      <label className="block space-y-1">
        <span className="block text-[11.5px] text-subtle">In one line</span>
        <input value={role} maxLength={120} onChange={(e) => setRole(e.target.value)} placeholder="Reviews pull requests" className={field} />
      </label>
      {role.trim() !== b.role && <SaveRow dirty {...s} />}
    </form>
  );
}

/** What runs it and where: a computer or a sandbox, then the provider, model and effort that home has. */
function ModelForm({ bot: b, ctx, onSave }: { bot: BotRow; ctx: OwnerContext | null; onSave: (p: Parameters<typeof viewerBots.patch>[2]) => Promise<void> }) {
  const homes = useMemo(() => ctx?.options?.homes ?? [], [ctx]);
  const at = homes.findIndex((h) => (b.home.kind === "machine" ? h.home.kind === "machine" && h.home.id === b.home.id : h.home.kind === "sandbox"));
  const [ix, setIx] = useState(Math.max(0, at));
  // The homes arrive after the first paint: start on the bot's own once they do.
  useEffect(() => {
    if (at >= 0) setIx(at);
  }, [at]);
  const home = homes[ix] ?? null;
  const providers = home?.providers.length ? home.providers : [{ id: b.provider, name: providerName(b.provider), auth: "unknown" as const, models: [] }];
  const [provider, setProvider] = useState(b.provider);
  const prov = providers.find((p) => p.id === provider) ?? providers[0];
  const [model, setModel] = useState<string | null>(b.model);
  const mdl = prov.models.find((m) => m.id === model) ?? null;
  const [effort, setEffort] = useState(b.effort ?? "medium");
  const s = useSave();
  useEffect(() => {
    if (prov.models.length && !prov.models.some((m) => m.id === model)) setModel(prov.models.find((m) => m.default)?.id ?? prov.models[0].id);
  }, [prov, model]);
  if (!ctx) return <Rows n={2} />;
  const homeInput: HomeInput | null = home ? home.home : null;
  // A bot left on its provider's default model is on that model.
  const was = b.model ?? prov.models.find((m) => m.default)?.id ?? null;
  const dirty = ix !== Math.max(0, at) || prov.id !== b.provider || (mdl?.id ?? model) !== was || effort !== (b.effort ?? "medium");
  const efforts = mdl?.efforts.length ? mdl.efforts : ["low", "medium", "high"];
  return (
    <form onSubmit={s.run(() => onSave({ ...(ix !== at && homeInput ? { home: homeInput } : {}), provider: prov.id, model: mdl?.id ?? model, effort }))} className="space-y-3">
      {homes.length > 0 && (
        <label className="block space-y-1">
          <span className="block text-[11.5px] text-subtle">Runs on</span>
          <Select label="Runs on" value={String(ix)} onChange={(v) => setIx(Number(v))} className="w-full max-w-xs" options={homes.map((h, i) => ({ value: String(i), label: h.label, hint: h.home.kind === "sandbox" ? "a sandbox" : h.online ? undefined : "offline", disabled: !h.online && i !== at }))} />
        </label>
      )}
      <div className="flex flex-wrap gap-2">
        <Select label="Provider" value={prov.id} onChange={setProvider} className="w-36" options={providers.map((p) => ({ value: p.id, label: p.name, hint: p.auth === "missing" ? "not signed in" : undefined, disabled: p.auth === "missing" }))} />
        {prov.models.length > 0 && <Select label="Model" value={mdl?.id ?? null} onChange={setModel} className="w-44" options={prov.models.map((m) => ({ value: m.id, label: m.name }))} />}
        <Select label="Effort" value={effort} onChange={setEffort} className="w-28" options={efforts.map((x) => ({ value: x, label: upper(x) }))} />
      </div>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

function AdvancedForm({ bot: b, ctx, viewer, onSave, onChanged }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; onSave: (p: Parameters<typeof viewerBots.patch>[2]) => Promise<void>; onChanged: (b: BotRow) => void }) {
  const admin = !!ctx?.options?.manage;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-7">
      <div>
        <h3 className="mb-2 text-[12.5px] font-medium text-muted">Budget</h3>
        <BudgetForm bot={b} onSave={(budget) => onSave({ budget })} />
      </div>
      {ctx?.org && !b.personal && (
        <Line title="Who sees it" hint={b.visibility === "public" ? "Anyone can see its profile and its public work." : `Only ${b.owner}'s members.`}>
          <Switch checked={b.visibility === "public"} disabled={busy || !admin} onChange={(on) => void act(() => onSave({ visibility: on ? "public" : "members" }))} aria-label="Anyone can see it" />
        </Line>
      )}
      <Line title="Can lead" hint="Plans a goal into issues and hands them to other bots.">
        <Switch checked={b.can_lead} disabled={busy || !admin} onChange={(on) => void act(() => onSave({ can_lead: on }))} aria-label="Can lead" />
      </Line>
      <Line title="Emergency stop" hint={b.estop ? "On. It takes no work until it's turned off." : "Ends its work at once and takes no more."}>
        {b.estop ? (
          <button type="button" disabled={busy || !admin} onClick={() => void act(async () => onChanged({ ...b, ...(await viewerBots.estop(b.owner, b.handle, false)) }))} className={ghost}>
            Turn off
          </button>
        ) : (
          <button
            type="button"
            disabled={busy}
            onClick={async () => {
              if (await confirmAction(`Stop ${b.display_name} now?`, { action: "Stop now", danger: true, keep: "Keep it running" })) void act(async () => onChanged({ ...b, ...(await viewerBots.estop(b.owner, b.handle, true)) }));
            }}
            className="inline-flex h-7 items-center gap-1.5 rounded-lg border border-danger/40 px-2.5 text-[12.5px] text-danger transition-colors duration-150 hover:bg-danger/[0.08] disabled:opacity-40"
          >
            <OctagonX className="size-3.5" />
            Stop
          </button>
        )}
      </Line>
      <Line title="Delete" hint="Its chats and memory go. What it pushed stays.">
        <RemoveButton bot={b} viewer={viewer} />
      </Line>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </div>
  );
}

function Line({ title, hint, children }: { title: string; hint: string; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <p className="text-[13px]">{title}</p>
        <p className="text-[12px] text-subtle">{hint}</p>
      </div>
      {children}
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

function AccessForm({ bot: b, repos, cur }: { bot: BotRow; repos: { repo: string; level: "read" | "write" }[] | null; cur: ReturnType<typeof useLoad<BotAccess[]>> }) {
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
      <p className="text-[12.5px] text-subtle">It never does more than the person who asks it can.</p>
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

const money = (s: string) => (s.trim() === "" ? null : Math.max(0, Number(s)));

function BudgetForm({ bot: b, onSave }: { bot: BotRow; onSave: (budget: BotRow["budget"]) => Promise<void> }) {
  const [monthly, setMonthly] = useState(b.budget.monthly_usd?.toString() ?? "");
  const [session, setSession] = useState(b.budget.session_usd?.toString() ?? "");
  const [minutes, setMinutes] = useState(String(b.budget.turn_minutes));
  const [children, setChildren] = useState(String(b.budget.goal_children ?? 30));
  const usage = useLoad(() => viewerBots.usage(b.owner, b.handle), [b.owner, b.handle]);
  const s = useSave();
  const next = { monthly_usd: money(monthly), session_usd: money(session), turn_minutes: Math.max(1, Math.min(240, Number(minutes) || 60)), goal_children: Math.max(1, Math.min(200, Number(children) || 30)) };
  const dirty = next.monthly_usd !== b.budget.monthly_usd || next.session_usd !== b.budget.session_usd || next.turn_minutes !== b.budget.turn_minutes || next.goal_children !== b.budget.goal_children;
  const spent = usage.status === "ready" ? usage.data.usd : (b.usd_month ?? 0);
  // No budget set: $50 a month on a key (a plan's turns cost nothing, so they count for none).
  const cap = next.monthly_usd ?? KEY_MONTHLY_USD;
  const fallback = next.monthly_usd == null;
  const pct = Math.min(100, (spent / cap) * 100);
  return (
    <form onSubmit={s.run(() => onSave(next))} className="space-y-4">
      {spent >= cap * 0.8 ? <BudgetAlert spent={spent} budget={cap} fallback={fallback} handle={b.handle} /> : null}
      <div className={`${sheet} px-4 py-4`}>
        <div className="flex flex-wrap items-baseline justify-between gap-3">
          <p className="text-[13px]">
            <span className="font-mono text-[18px] font-semibold tracking-[-0.02em] tabular-nums">${spent.toFixed(2)}</span>
            <span className="text-muted">
              {" "}
              of ${cap.toFixed(0)} this month{fallback ? " (the default on a key)" : ""}
            </span>
          </p>
          {usage.status === "ready" && (
            <p className="text-[12px] text-subtle">
              {usage.data.turns} turns · {usage.data.minutes} min ·{" "}
              {usage.data.by_credential.map((c) => `${c.turns} on ${c.mode === "pool" ? "the pool" : c.mode === "endpoint" ? "keys" : "plans"}`).join(", ")}
            </p>
          )}
        </div>
        <div className="relative mt-3 h-1.5 overflow-hidden rounded-full bg-line" role="meter" aria-valuemin={0} aria-valuemax={cap} aria-valuenow={spent} aria-label="Spent this month">
          <div className={`h-full rounded-full transition-[width] duration-500 ease-out motion-reduce:transition-none ${pct >= 100 ? "bg-danger" : pct >= 80 ? "bg-fg/75" : "bg-fg/40"}`} style={{ width: `${pct}%` }} />
          <span aria-hidden className="absolute inset-y-0 left-[80%] w-px bg-bg" />
        </div>
        <div className="mt-4 grid gap-3 sm:grid-cols-3">
          <Money label="A month" value={monthly} onChange={setMonthly} placeholder="50" hint="Blank: $50 on a key." />
          <Money label="A session" value={session} onChange={setSession} hint="Blank: no limit." />
          <label className="block space-y-1">
            <span className="block text-[11.5px] text-subtle">Minutes a turn</span>
            <input inputMode="numeric" value={minutes} onChange={(e) => setMinutes(e.target.value.replace(/\D/g, ""))} className={`${field} font-mono`} />
            <span className="block text-[11.5px] text-subtle">A turn past it stops.</span>
          </label>
          {b.can_lead && (
            <label className="block space-y-1">
              <span className="block text-[11.5px] text-subtle">Issues a goal</span>
              <input inputMode="numeric" value={children} onChange={(e) => setChildren(e.target.value.replace(/\D/g, ""))} className={`${field} font-mono`} />
              <span className="block text-[11.5px] text-subtle">1 to 200: the most a plan or a goal makes.</span>
            </label>
          )}
        </div>
      </div>
      <SaveRow dirty={dirty} {...s} />
    </form>
  );
}

function Money({ label, value, onChange, hint, placeholder = "none" }: { label: string; value: string; onChange: (v: string) => void; hint: ReactNode; placeholder?: string }) {
  return (
    <label className="block space-y-1">
      <span className="block text-[11.5px] text-subtle">{label}</span>
      <span className="relative block">
        <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 font-mono text-[13px] text-subtle">$</span>
        <input inputMode="decimal" value={value} onChange={(e) => onChange(e.target.value.replace(/[^\d.]/g, ""))} placeholder={placeholder} className={`${field} pl-6 font-mono`} />
      </span>
      <span className="block text-[11.5px] text-subtle">{hint}</span>
    </label>
  );
}

function RemoveButton({ bot: b }: { bot: BotRow; viewer: string | null }) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <span className="flex shrink-0 flex-col items-end gap-1">
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          if (!(await removeBot(b))) return;
          setBusy(true);
          try {
            await viewerBots.remove(b.owner, b.handle);
            gone(b);
            if (isExpandedPage(window.location.pathname)) void navigate({ href: "/app" });
          } catch (e) {
            setError(errorText(e));
            setBusy(false);
          }
        }}
        className="inline-flex h-7 items-center rounded-lg border border-danger/40 px-2.5 text-[12.5px] text-danger transition-colors duration-150 hover:bg-danger/[0.08] disabled:opacity-40"
      >
        Delete
      </button>
      {error && <span className="text-[12px] text-danger">{error}</span>}
    </span>
  );
}

/** Asks first. */
export const removeBot = (b: BotRow) => confirmAction(`Delete ${b.display_name}? Its chats and memory go. What it pushed stays.`, { action: "Delete", danger: true });

/** It's gone: out of the sidebar, and the panel closes. */
export function gone(b: BotRow) {
  dropTeamBot(b.id);
  closeTeammate();
}

/** Read or write on one repo; write only where the person can write. */
export function LevelToggle({ value, max, onChange, disabled, label }: { value: "read" | "write"; max: "read" | "write"; onChange: (v: "read" | "write") => void; disabled?: boolean; label: string }) {
  return (
    <span role="radiogroup" aria-label={label} className={`flex shrink-0 rounded-lg border border-line p-0.5 ${disabled ? "opacity-40" : ""}`}>
      {(["read", "write"] as const).map((l) => (
        <button
          key={l}
          type="button"
          role="radio"
          aria-checked={value === l}
          disabled={disabled || (l === "write" && max !== "write")}
          title={l === "write" && max !== "write" ? "You can only read this repository, so it can only read it too." : undefined}
          onClick={() => onChange(l)}
          className={`relative rounded-md px-2 py-0.5 text-[12px] transition-colors duration-150 pointer-coarse:after:absolute pointer-coarse:after:-inset-y-2 pointer-coarse:after:inset-x-0 pointer-coarse:after:content-[''] disabled:cursor-not-allowed ${value === l ? "bg-fg/[0.08] text-fg" : "text-subtle hover:text-fg"}`}
        >
          {l === "read" ? "Read" : "Write"}
        </button>
      ))}
    </span>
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
/** A bot's fields (`edited`'s `fields`) by the words its pages use for them. */
const BOT_FIELD: Record<string, string> = {
  handle: "its handle",
  display_name: "its name",
  role: "its role",
  avatar: "its face",
  visibility: "who sees it",
  can_lead: "whether it leads",
  provider: "its model",
  model: "its model",
  effort: "its effort",
  credential: "what it runs on",
  endpoint_id: "what it runs on",
  teammates: "what it runs on",
  home: "where it runs",
  allow: "what it may do",
  fix_checks: "whether failed checks wake it",
  budget: "its budget",
};

/** "the default and the daily digest": each field once, by its section's name. */
function fieldNames(fields: unknown, names: Record<string, string>): string {
  const keys = Array.isArray(fields) ? fields.map(String) : [];
  const said = [...new Set(keys.map((k) => names[k] ?? "a setting"))];
  if (!said.length) return "a setting";
  return said.length === 1 ? said[0] : `${said.slice(0, -1).join(", ")} and ${said.at(-1)}`;
}

/** Who did it: a person's name, a bot's "@handle", or "roll" for roll itself. */
export const auditActor = (actor: string) => (actor.startsWith("@") || actor === "roll" ? actor : `@${actor}`);

/** What an audit row says, in words (the server's actions, docs/code/http-api.md "Audit"). */
/** Why a turn didn't run, as an audit row says it. */
const REFUSED: Record<string, string> = {
  estop: "an emergency stop was on",
  paused: "it was paused",
  bot_stopped: "it was stopped",
  budget: "its budget was spent",
  cap: "it had taken its 50 turns for the day",
  personal_bots_off: "personal bots are off",
  no_access: "it can't work in that repo",
  no_repo: "it has no repo to work in",
  no_home: "it has no home to run on",
  home_offline: "its home was offline",
  declined: "the plan's owner said no",
  asker_no_plan: "the asker hadn't said which plan pays",
  no_unattended: "nothing pays for work no one is waiting for",
};

/** The rows about one bot, which an owner's log says by its handle ("paused @rev"). */
const BOT_ACTIONS = new Set(["edited", "access", "instructions", "memory.add", "memory.edit", "memory.delete", "estop.on", "estop.off", "paused", "resumed", "turn.credential", "turn.refused", "schedule.add", "schedule.edit", "schedule.remove", "schedule.off"]);

/**
 * One audit row in words. `owner`: the owner's log, where each bot's row names the bot (`bot`) for
 * "it" (a row from before rows named theirs says "a bot").
 */
export function auditLine(a: AuditEntry, owner = false): string {
  const line = auditWords(a);
  if (!owner || !BOT_ACTIONS.has(a.action)) return line;
  const who = a.bot ? (a.bot.startsWith("@") ? a.bot : `@${a.bot}`) : "a bot";
  const whose = a.bot ? `${who}'s` : "a bot's";
  if (a.action === "instructions") return line.replace("instructions", `${whose} instructions,`);
  if (a.action === "turn.credential" || a.action === "turn.refused") return line.replace("a turn", `a turn of ${who}`).replace(/\bit (was|had|has|can't)\b/, `${a.bot ? who : "the bot"} $1`);
  if (a.action.startsWith("schedule.")) return line.replace("a schedule", `a schedule of ${who}`);
  return line.replace(/\bits\b/g, whose).replace(/\bit\b/g, who);
}

function auditWords(a: AuditEntry): string {
  const d = a.detail as Record<string, unknown>;
  const s = (k: string) => (d[k] === null || d[k] === undefined ? "" : String(d[k]));
  switch (a.action) {
    case "created":
      return `made @${s("handle")}${Number(d.repos) > 0 ? ` with ${s("repos")} ${Number(d.repos) === 1 ? "repository" : "repositories"}` : ""}`;
    case "edited":
      return `changed ${fieldNames(d.fields, BOT_FIELD)}`;
    case "deleted":
      return `removed @${s("handle")}`;
    case "access": {
      const repos = Array.isArray(d.repos) ? (d.repos as { repo?: string; level?: string }[]) : [];
      if (!repos.length) return "took away every repository it could touch";
      const named = repos.slice(0, 3).map((r) => `${r.repo ?? "?"}${r.level === "write" ? " (write)" : ""}`).join(", ");
      return `set what it may touch: ${named}${repos.length > 3 ? ` and ${repos.length - 3} more` : ""}`;
    }
    case "instructions":
      return `saved instructions version ${s("rev")}`;
    case "memory.add":
      return "added to its memory";
    case "memory.edit":
      return "edited a memory";
    case "memory.delete":
      return "made it forget a memory";
    case "estop.on":
      return "turned on the emergency stop";
    case "estop.off":
      return "turned the emergency stop off";
    case "owner_estop.on":
      return "turned on the emergency stop for every bot";
    case "owner_estop.off":
      return "turned the emergency stop for every bot off";
    case "schedule.add":
      return `added a schedule (${cronText(s("cron")) ?? s("cron")}, ${s("timezone").replace(/_/g, " ")})`;
    case "schedule.edit":
      return d.enabled === false ? "switched off a schedule" : "changed a schedule";
    case "schedule.remove":
      return "removed a schedule";
    case "schedule.off":
      return `switched off a schedule: @${s("made_by")}, who set it up, can no longer manage it`;
    case "paused":
      return "paused it";
    case "resumed":
      return "resumed it";
    case "settings":
      return `changed ${fieldNames(d.fields, OWNER_SETTING)} in the bots' settings`;
    case "member.plan":
      return d.set ? "said which plan pays for their asks" : "stopped paying for their asks with their plan";
    case "turn.credential": {
      const mode = s("mode");
      return `ran a turn on ${mode === "pool" ? "the pool" : mode === "endpoint" ? "a key" : mode === "owner_plan" || mode === "asker_plan" ? "a plan" : (mode.replaceAll("_", " ") || "nothing")}`;
    }
    case "turn.refused":
      return `didn't run a turn: ${REFUSED[s("reason")] ?? s("reason").replaceAll("_", " ")}`;
    case "pool.create":
      return "made the pool";
    case "pool.remove":
      return "removed the pool and every sign-in in it";
    case "pool.account.add":
      return "added an account to the pool";
    case "pool.account.remove":
      return d.why ? `took an account out of the pool (${s("why")})` : "took an account out of the pool";
    case "pool.account.edit":
      return "changed a pool account";
    case "pool.settings":
      return `changed ${fieldNames(d.fields, POOL_SETTING)} in the pool`;
    default:
      return a.action.replace(/[._]/g, " ");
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
  if (first.status === "absent") return <p className="text-[13px] text-muted">Only an admin reads the audit log.</p>;
  if (first.status === "error") return <Failed what="the audit log" error={first.error} onRetry={() => void first.reload()} />;
  const rows = [...first.data, ...more];
  if (!rows.length) return <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>Nothing yet.</div>;
  return (
    <div className="space-y-3">
      <ol className={`${sheet} divide-y divide-line overflow-hidden`}>
        {rows.map((a) => (
          <li key={a.id} className="flex items-baseline gap-3 px-4 py-2.5 text-[13px]">
            <span className="min-w-0 flex-1">
              <span className="font-medium">{auditActor(a.actor)}</span> <span className="text-fg/80">{auditLine(a, !handle)}</span>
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
            const next = await reader(rows.at(-1)!.id).catch(() => []);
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

