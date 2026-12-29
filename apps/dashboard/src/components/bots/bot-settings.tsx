import { closeTeammate, isExpandedPage } from "@/lib/bots-panel";
import { useNavigate } from "@tanstack/react-router";
import { ChevronRight, OctagonX } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { Select } from "@/components/agents/ui/select";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { sameHome, viewerBots, type AuditEntry, type BotAccess, type BotAccessInput, type BotAccessSettings, type BotCredential, type BotPatch, type BotRow, type ScheduledAsk, type Teammates } from "@/lib/bots-api";
import { botColor, type BotColor } from "@/lib/bot-color";
import { KEY_MONTHLY_USD, modelLabel, providerName, runsOn } from "@/lib/bot-state";
import { cronText } from "@/lib/automations-ui";
import { routineWhen } from "@/lib/bot-together";
import { dropTeamBot, putTeamBot, teamBot, useTeam, useTeamFace } from "@/lib/bots-team";
import { ago, formatDateTime } from "@/lib/time";
import { BudgetAlert, Failed, field, ghost, Rows, SavedNote, sheet, useLoad } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { BotCredentialPicker } from "./credential-picker";
import { ColorRow, faceChoices, FaceRow } from "./look";
import { MemoryList } from "./memory-list";
import { InstructionsEditor } from "./instructions-editor";
import { predict, type OwnerContext } from "./owner-context";
import { useNow } from "./clock";
import { Schedules } from "./schedules";
import { PlatformForm } from "./platform-settings";
import { platformLine } from "@/lib/bot-reach";
import { useWorkspace } from "@/lib/workspace-store";

/** The profile's groups a link may open (`?settings=model`); the bot page's route has the same list. */
export const SETTINGS_GROUPS = ["look", "work", "memory", "model", "pays", "access", "platform", "schedules", "team", "activity", "advanced"] as const;
export type SettingsGroup = (typeof SETTINGS_GROUPS)[number];

/**
 * A bot's profile (docs/code/bots.md §10.2), the sheet that slides over its chat: who it is (a large
 * living head, its name edited in place, its handle and the "bot" chip), its look (faces as real
 * heads and the ten colours, applied at once), what it does in one line, and everything else folded
 * to one line that says its current value: Job description, Memory, Model, Who pays, Access, Routines,
 * Activity, Advanced. Changes apply at once with a quiet "Saved" (Undo where it's cheap); only the
 * job description, a document, has a Save.
 */
export function ProfileBody({ bot: b, ctx, viewer, onChanged, open: first = null, visible = true }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; onChanged: (b: BotRow) => void; open?: SettingsGroup | null; visible?: boolean }) {
  const [open, setOpen] = useState<SettingsGroup | null>(first === "look" ? null : first);
  useEffect(() => setOpen(first === "look" ? null : first), [first]);
  const patch = async (body: BotPatch) => onChanged({ ...b, ...(await viewerBots.patch(b.owner, b.handle, body)) });
  const toggle = (g: SettingsGroup) => setOpen((o) => (o === g ? null : g));
  const access = useRepoAccess(b, visible && open === "access");
  const mode = access.data?.mode ?? b.access_mode;
  // Read again as the group folds, in case one was added or switched there.
  const routines = useLoad(() => viewerBots.schedules(b.owner, b.handle), [b.owner, b.handle, open === "schedules"]);
  const decision = predict(b, ctx, viewer);
  const projects = useWorkspace().projects;
  const projectName = (id: string) => projects.find((x) => x.id === id)?.name ?? "One project";
  const limit = b.budget.monthly_usd ?? KEY_MONTHLY_USD;
  const g = (id: SettingsGroup, title: string, value: ReactNode, children: ReactNode, wide = false) => (
    <Group id={id} title={title} value={value} open={open === id} onToggle={() => toggle(id)} wide={wide}>
      {children}
    </Group>
  );
  return (
    <div className="pb-8">
      <Identity bot={b} onChanged={onChanged} />
      <div className="divide-y divide-line border-t border-line">
        {g("work", "Job description", `Version ${b.instructions_rev}`, <InstructionsEditor owner={b.owner} handle={b.handle} onSaved={(rev) => onChanged({ ...b, instructions_rev: rev })} />)}
        {g("memory", "Memory", "What it remembers", <MemoryList owner={b.owner} handle={b.handle} />)}
        {g("model", "Model", `${modelLabel(b, ctx?.options?.homes)}${b.effort ? `, ${b.effort}` : ""} · ${b.home.label}`, <ModelForm bot={b} ctx={ctx} onSave={patch} />)}
        {g("pays", "Who pays", decision?.kind === "run" ? upper(runsOn(decision.credential, null).replace(/^runs on /, "")) : "Nothing yet", ctx ? <RunsOnForm bot={b} ctx={ctx} onSave={patch} /> : <Rows n={3} />)}
        {g("access", "Access", mode === "full" ? "Full access" : "Selected repositories", <AccessForm bot={b} cur={access} />)}
        {g("platform", "What it can use", platformLine(b.platform, projectName), <PlatformForm bot={b} canChange={!!ctx?.options?.manage || b.personal} onSave={patch} />, true)}
        {g("schedules", "Routines", routines.status === "ready" ? routinesLine(routines.data ?? []) : "…", <Schedules bot={b} manage={!!ctx?.options?.manage} bare />)}
        {g("team", "Team", teamLine(b), <TeamForm bot={b} manage={!!ctx?.options?.manage} onChanged={onChanged} />)}
        {g("activity", "Activity", "Who changed what", <AuditLog owner={b.owner} handle={b.handle} />)}
        {g(
          "advanced",
          "Advanced",
          b.budget.monthly_usd != null || (b.usd_month ?? 0) > 0 ? `$${(b.usd_month ?? 0).toFixed(2)} of $${limit} this month` : "Budget, leading, stopping it",
          <AdvancedForm bot={b} ctx={ctx} viewer={viewer} onSave={patch} onChanged={onChanged} />,
        )}
      </div>
    </div>
  );
}

const upper = (s: string) => (s ? s[0].toUpperCase() + s.slice(1) : s);

function accessLine(rows: BotAccess[]): string {
  if (!rows.length) return "No repositories yet";
  const w = rows.filter((r) => r.level === "write").length;
  const n = `${rows.length} ${rows.length === 1 ? "repository" : "repositories"}`;
  return w === rows.length ? n : w ? `${n} · ${w} writable` : `${n} · Read only`;
}

/**
 * The top of the profile: the head, large and alive; the name, edited where it is; the handle and
 * the chip; its look as rows of real heads and swatches; and what it does in one line. Each change
 * shows at once and is saved at once; "Saved · Undo" says so for a few seconds.
 */
function Identity({ bot: b, onChanged }: { bot: BotRow; onChanged: (b: BotRow) => void }) {
  const face = useTeamFace(b.owner, b.handle);
  const own = b.avatar.kind === "generated" ? (b.avatar.seed ?? null) : null;
  const color = botColor(b.owner, b.handle, b.avatar);
  const team = useTeam();
  const [choices, setChoices] = useState(() => faceChoices(b.owner, team.bots, b));
  const [note, setNote] = useState<{ at: number; undo: { body: BotPatch; was: BotRow } | null; error: string | null } | null>(null);
  const apply = async (body: BotPatch, was: BotRow, undoable = true): Promise<boolean> => {
    onChanged({ ...b, ...body } as BotRow);
    try {
      const saved = await viewerBots.patch(b.owner, b.handle, body);
      onChanged({ ...b, ...saved });
      setNote({ at: Date.now(), undo: undoable ? { body: undoOf(body, was), was } : null, error: null });
      return true;
    } catch (e) {
      onChanged(was);
      setNote({ at: Date.now(), undo: null, error: errorText(e) });
      return false;
    }
  };
  const look = (seed: string | null, c: BotColor) => void apply({ avatar: { kind: "generated", seed, color: c } }, b);
  return (
    <div className="flex flex-col items-center px-1 pt-6 pb-5 text-center">
      <div key={`${own}:${color}`} className="bot-arrive">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={84} state={face?.state} activity={face?.activity} asleep={face?.asleep} look />
      </div>
      <InPlace
        value={b.display_name}
        label="Name"
        max={60}
        className="mt-4 text-[20px] font-semibold tracking-[-0.04em]"
        onSave={(display_name) => apply({ display_name }, b)}
      />
      <p className="mt-0.5 flex items-center gap-1.5 text-[12px] text-subtle">
        <span className="font-mono">@{b.handle}</span>
        <BotChip />
      </p>
      <InPlace
        value={b.role}
        label="What it does"
        max={120}
        placeholder="Say what it does in one line"
        className="mt-3 text-[13px] leading-relaxed text-muted"
        multiline
        onSave={(role) => apply({ role }, b)}
      />
      <Applied note={note} onUndo={(u) => void apply(u.body, { ...b, ...u.was }, false)} />
      <div className="mt-3 w-full space-y-4 text-left">
        <FaceRow owner={b.owner} handle={b.handle} choices={choices} value={own} color={color} onPick={(s) => look(s, color)} onShuffle={() => setChoices(faceChoices(b.owner, team.bots, b, choices))} />
        <div>
          <p className="mb-1.5 text-[11.5px] font-medium text-subtle">Colour</p>
          <ColorRow value={color} onPick={(c) => look(own, c)} size={32} />
        </div>
      </div>
    </div>
  );
}

/** What puts a change back: the fields it changed, as they were. */
function undoOf(body: BotPatch, was: BotRow): BotPatch {
  const out: Record<string, unknown> = {};
  for (const k of Object.keys(body)) out[k] = (was as unknown as Record<string, unknown>)[k];
  return out as BotPatch;
}

/** "Saved · Undo" for a few seconds after a change, or why it didn't save. */
function Applied({ note, onUndo }: { note: { at: number; undo: { body: BotPatch; was: BotRow } | null; error: string | null } | null; onUndo: (u: { body: BotPatch; was: BotRow }) => void }) {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    if (!note) return;
    setShown(true);
    // Why it didn't save stays until the next change (Linear's): it's what to fix.
    if (note.error) return;
    const t = window.setTimeout(() => setShown(false), 4000);
    return () => window.clearTimeout(t);
  }, [note]);
  return (
    <p aria-live="polite" role={note?.error ? "alert" : undefined} className={`mt-1 flex min-h-5 items-center gap-1.5 text-[12px] transition-opacity duration-200 ${shown && note ? "opacity-100" : "pointer-events-none opacity-0"}`}>
      {note?.error ? (
        <span className="text-danger">{note.error}</span>
      ) : (
        <>
          <span className="text-muted">Saved</span>
          {note?.undo && (
            <button type="button" onClick={() => (setShown(false), onUndo(note.undo!))} className="text-accent hover:underline">
              Undo
            </button>
          )}
        </>
      )}
    </p>
  );
}

/** Text edited where it reads: a quiet field that saves on Enter or leaving it, and goes back on Escape. */
function InPlace({ value, label, max, placeholder, className, multiline = false, onSave }: { value: string; label: string; max: number; placeholder?: string; className: string; multiline?: boolean; onSave: (v: string) => Promise<boolean> | void }) {
  const [text, setText] = useState(value);
  const editing = useRef(false);
  useEffect(() => {
    if (!editing.current) setText(value);
  }, [value]);
  const done = () => {
    editing.current = false;
    const v = text.trim();
    if (!v && label === "Name") return setText(value);
    // A save that failed keeps what was typed (the note above says why), never the old value back.
    if (v !== value) void Promise.resolve(onSave(v)).then((ok) => ok === false && setText(v));
  };
  const common = {
    "aria-label": label,
    value: text,
    maxLength: max,
    placeholder,
    spellCheck: false,
    onFocus: () => (editing.current = true),
    onBlur: done,
    className: `w-full rounded-md bg-transparent px-1.5 text-center outline-none transition-colors duration-150 placeholder:text-subtle hover:bg-fg/[0.04] focus:bg-fg/[0.05] ${className}`,
  };
  const keys = (e: React.KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      e.currentTarget.blur();
    }
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      setText(value);
      editing.current = false;
      requestAnimationFrame(() => (document.activeElement as HTMLElement | null)?.blur());
    }
  };
  if (multiline) return <textarea {...common} rows={2} onChange={(e) => setText(e.target.value.replace(/\n/g, " "))} onKeyDown={keys} className={`${common.className} resize-none py-1 [field-sizing:content]`} />;
  return <input {...common} onChange={(e) => setText(e.target.value)} onKeyDown={keys} />;
}

/** One group: its heading and current value in a row that opens it (the height eases). Bots' settings use it too. */
/** The Routines group's line: the one that's on, how many are, or none. */
function routinesLine(xs: readonly ScheduledAsk[]): string {
  const on = xs.filter((x) => x.enabled);
  if (on.length === 1) return routineWhen(on[0], Math.floor(Date.now() / 1000));
  if (on.length > 1) return `${on.length} routines`;
  if (xs.length) return xs.length === 1 ? "One routine, off" : `${xs.length} routines, off`;
  return "None yet";
}

export function Group({ id, title, value, open, onToggle, children, wide = false }: { id: string; title: string; value: ReactNode; open: boolean; onToggle: () => void; children: ReactNode; wide?: boolean }) {
  return (
    <section id={`bot-${id}`} className="scroll-mt-4">
      <button type="button" aria-expanded={open} onClick={onToggle} className="group flex w-full items-center gap-3 rounded-md py-3 text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
        <span className={`${wide ? "w-36 sm:w-48" : "w-24"} shrink-0 text-[13px] font-medium`}>{title}</span>
        <span className={`min-w-0 flex-1 truncate text-right text-[12.5px] text-muted transition-opacity duration-150 ${open ? "opacity-0" : ""}`}>{value}</span>
        <ChevronRight aria-hidden className={`size-4 shrink-0 text-subtle transition-transform duration-200 group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </button>
      <Collapse open={open}>
        <div className="pt-1 pb-5">{children}</div>
      </Collapse>
    </section>
  );
}

/**
 * What runs it and where, applied as each is picked: a computer or a sandbox, then the provider,
 * model and effort that home has (a home without its provider moves it to one the home has).
 */
function ModelForm({ bot: b, ctx, onSave }: { bot: BotRow; ctx: OwnerContext | null; onSave: (p: BotPatch) => Promise<void> }) {
  const homes = useMemo(() => ctx?.options?.homes ?? [], [ctx]);
  const s = useSave();
  if (!ctx) return <Rows n={2} />;
  const at = homes.findIndex((h) => sameHome(h.home, b.home));
  const home = homes[at] ?? null;
  const providers = home?.providers.length ? home.providers : [{ id: b.provider, name: providerName(b.provider), auth: "unknown" as const, models: [] }];
  const prov = providers.find((p) => p.id === b.provider) ?? providers[0];
  const model = b.model ?? prov.models.find((m) => m.default)?.id ?? null;
  const mdl = prov.models.find((m) => m.id === model) ?? null;
  const efforts = mdl?.efforts.length ? mdl.efforts : ["low", "medium", "high"];
  const save = (body: BotPatch) => void s.run(() => onSave(body))();
  const firstModel = (p: (typeof providers)[number]) => p.models.find((m) => m.default)?.id ?? p.models[0]?.id ?? null;
  return (
    <div className="space-y-3">
      {homes.length > 0 && (
        <Labeled label="Runs on">
          <Select
            label="Runs on"
            value={at >= 0 ? String(at) : null}
            onChange={(v) => {
              const h = homes[Number(v)];
              if (!h) return;
              const p = h.providers.find((x) => x.id === b.provider) ?? h.providers.find((x) => x.auth === "ready") ?? h.providers[0];
              save({ home: h.home, ...(p && p.id !== b.provider ? { provider: p.id, model: firstModel(p) } : {}) });
            }}
            className="w-full"
            options={homes.map((h, i) => ({ value: String(i), label: h.label, hint: h.home.kind === "sandbox" ? "a sandbox" : h.online ? undefined : "offline", disabled: !h.online && i !== at }))}
          />
        </Labeled>
      )}
      <div className="grid grid-cols-2 gap-2">
        <Labeled label="Provider">
          <Select label="Provider" value={prov.id} onChange={(id) => id !== b.provider && save({ provider: id, model: firstModel(providers.find((p) => p.id === id) ?? prov) })} className="w-full" options={providers.map((p) => ({ value: p.id, label: p.name, hint: p.auth === "missing" ? "not signed in" : undefined, disabled: p.auth === "missing" }))} />
        </Labeled>
        <Labeled label="Effort">
          <Select label="Effort" value={b.effort ?? "medium"} onChange={(effort) => save({ effort })} className="w-full" options={efforts.map((x) => ({ value: x, label: upper(x) }))} />
        </Labeled>
      </div>
      {prov.models.length > 0 && (
        <Labeled label="Model">
          <Select label="Model" value={mdl?.id ?? null} onChange={(m) => m !== model && save({ model: m })} className="w-full" options={prov.models.map((m) => ({ value: m.id, label: m.name }))} />
        </Labeled>
      )}
      <Said {...s} />
    </div>
  );
}

function Labeled({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0 space-y-1">
      <span className="block text-[11.5px] text-subtle">{label}</span>
      {children}
    </div>
  );
}

/** "Saved", or why not, under a group that applies its changes at once. */
function Said({ error, saved, busy }: { error: string | null; saved: number | null; busy: boolean }) {
  return <p className="flex h-5 items-center text-[12px]">{error ? <span className="text-danger">{error}</span> : busy ? <span className="shimmer text-muted">Saving…</span> : <SavedNote at={saved} />}</p>;
}

function AdvancedForm({ bot: b, ctx, viewer, onSave, onChanged }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; onSave: (p: BotPatch) => Promise<void>; onChanged: (b: BotRow) => void }) {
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
        <Line title="Who sees it" hint={`${b.visibility === "public" ? "Anyone can see its profile and its public work." : `Only ${b.owner}'s members.`}${admin ? "" : ` ${b.owner}'s admins change it.`}`}>
          <Switch checked={b.visibility === "public"} disabled={busy || !admin} onChange={(on) => void act(() => onSave({ visibility: on ? "public" : "members" }))} aria-label="Anyone can see it" />
        </Line>
      )}
      <Line title="Manager" hint={`Leads goals and delegates to other bots. Can also write code in your chat where it has write access.${admin ? "" : ` ${b.owner}'s admins change it.`}`}>
        <Switch checked={b.can_lead} disabled={busy || !admin} onChange={(on) => void act(() => onSave({ can_lead: on }))} aria-label="Manager" />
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

/** The picker's value for no manager (a handle is never empty or upper case). */
const NOBODY = "Nobody";

/** The Team group's line: who it reports to and, for a manager, how many report to it. */
function teamLine(b: BotRow): string {
  const to = b.reports_to ? `Reports to @${b.reports_to}` : null;
  const team = b.can_lead ? (b.team.length ? `${b.team.length} ${b.team.length === 1 ? "bot reports" : "bots report"} to it` : "No team yet") : null;
  return [to, team].filter(Boolean).join(" · ") || "Reports to no one";
}

/**
 * Who it reports to (one of the owner's managers, or nobody) and, for a manager, its team: their
 * heads, each with Remove, and Add for a bot of the owner's that has no manager yet (§5.11). Only the
 * owner's admins change either; the server refuses a loop or a team too deep, and says so here.
 */
function TeamForm({ bot: b, manage, onChanged }: { bot: BotRow; manage: boolean; onChanged: (b: BotRow) => void }) {
  const team = useTeam();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mine = team.bots.filter((x) => x.owner.toLowerCase() === b.owner.toLowerCase() && x.id !== b.id);
  const managers = mine.filter((x) => x.can_lead);
  const reports = b.team.map((h) => teamBot(team, b.owner, h) ?? h);
  const free = mine.filter((x) => !x.can_lead && !x.reports_to && !b.team.includes(x.handle));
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
  // Another bot's manager changes: its record, and this one's team.
  const setReport = (other: BotRow, to: string | null) =>
    act(async () => {
      putTeamBot({ ...other, ...(await viewerBots.patch(other.owner, other.handle, { reports_to: to })) });
      onChanged({ ...b, team: to ? [...b.team, other.handle] : b.team.filter((h) => h !== other.handle) });
    });
  return (
    <div className="space-y-6">
      <Labeled label="Reports to">
        {manage ? (
          <Select
            label="Reports to"
            value={b.reports_to ?? NOBODY}
            disabled={busy}
            className="w-full"
            onChange={(v) => void act(async () => onChanged({ ...b, ...(await viewerBots.patch(b.owner, b.handle, { reports_to: v === NOBODY ? null : v })) }))}
            options={[{ value: NOBODY, label: "Nobody" }, ...managers.map((m) => ({ value: m.handle, label: `${m.display_name} · @${m.handle}` }))]}
          />
        ) : (
          <p className="text-[13px] text-muted">{b.reports_to ? `@${b.reports_to}` : "Nobody"}</p>
        )}
        <p className="mt-1.5 text-[12px] text-subtle">{managers.length ? "Its manager may ask it for work without an allow list." : `${b.owner} has no manager yet. Turn on Manager under Advanced on one.`}</p>
      </Labeled>
      {b.can_lead && (
        <div>
          <p className="mb-2 text-[11.5px] font-medium text-subtle">Its team</p>
          {reports.length ? (
            <ul className="divide-y divide-line rounded-lg border border-line">
              {reports.map((r) =>
                typeof r === "string" ? (
                  <li key={r} className="px-3 py-2 font-mono text-[12.5px] text-muted">@{r}</li>
                ) : (
                  <li key={r.id} className="flex items-center gap-2.5 px-3 py-2">
                    <BotAvatar owner={r.owner} handle={r.handle} avatar={r.avatar} size={22} />
                    <span className="min-w-0 flex-1 truncate text-[13px]">
                      {r.display_name} <span className="font-mono text-[12px] text-subtle">@{r.handle}</span>
                    </span>
                    {manage && (
                      <button type="button" disabled={busy} onClick={() => void setReport(r, null)} className="text-[12px] text-subtle transition-colors duration-150 hover:text-fg disabled:opacity-40">
                        Remove
                      </button>
                    )}
                  </li>
                ),
              )}
            </ul>
          ) : (
            <p className="text-[12.5px] text-subtle">No team yet. Ask it to make a bot, or set "Reports to" on one.</p>
          )}
          {manage && free.length > 0 && (
            <div className="mt-2.5">
              <Select
                label="Add to its team"
                value={null}
                placeholder="Add a bot"
                disabled={busy}
                className="w-full"
                onChange={(id) => {
                  const other = free.find((x) => x.id === id);
                  if (other) void setReport(other, b.handle);
                }}
                options={free.map((x) => ({ value: x.id, label: `${x.display_name} · @${x.handle}` }))}
              />
            </div>
          )}
        </div>
      )}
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

/** Who pays, applied as it's picked (a key waits until one is chosen). */
function RunsOnForm({ bot: b, ctx, onSave }: { bot: BotRow; ctx: OwnerContext; onSave: (p: { credential: BotCredential; endpoint_id: string | null; teammates: Teammates }) => Promise<void> }) {
  const [v, setV] = useState({ credential: b.credential, endpoint_id: b.endpoint_id, teammates: b.teammates });
  const s = useSave();
  return (
    <div className="space-y-2">
      <BotCredentialPicker
        bot={b}
        value={v}
        onChange={(next) => {
          setV(next);
          const changed = next.credential !== b.credential || next.endpoint_id !== b.endpoint_id || next.teammates !== b.teammates;
          if (changed && !(next.credential === "endpoint" && !next.endpoint_id)) void s.run(() => onSave(next))();
        }}
        ctx={{ ...ctx, home: b.home.label, settingsHref: `/dashboard/bots/settings?owner=${encodeURIComponent(b.owner)}` }}
      />
      <Said {...s} />
    </div>
  );
}

// A sheet stays mounted when closed. Read current levels and admin rights each time it opens.
function useRepoAccess(b: BotRow, visible: boolean) {
  // Hide the previous choices during a refresh so a late read can't undo a newer save.
  const [version, setVersion] = useState(0);
  const access = useLoad(visible ? () => viewerBots.access(b.owner, b.handle) : null, [b.owner, b.handle, version]);
  return { ...access, refresh: () => setVersion((v) => v + 1) };
}

/** The chat's shortcut opens the same controls without the rest of the profile. */
export function RepositoryAccess({ bot: b, visible }: { bot: BotRow; visible: boolean }) {
  const access = useRepoAccess(b, visible);
  return (
    <div className="space-y-4 py-5">
      <div className="flex items-center gap-3">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={38} look />
        <div className="min-w-0">
          <div className="flex items-center gap-1.5">
            <span className="truncate text-[15px] font-semibold tracking-[-0.025em]">{b.display_name}</span>
            <BotChip />
          </div>
          <p className="truncate font-mono text-[12px] text-muted">@{b.owner}/{b.handle}</p>
        </div>
      </div>
      <AccessForm bot={b} cur={access} />
    </div>
  );
}

/** Keep showing the saved levels until the server confirms the change. */
function AccessForm({ bot: b, cur }: { bot: BotRow; cur: ReturnType<typeof useRepoAccess> }) {
  if (cur.status === "loading") return <Rows n={2} />;
  if (cur.error) return <Failed what="repository access" error={cur.error} onRetry={cur.refresh} />;
  if (!cur.data || Array.isArray(cur.data)) return <p className="text-[13px] text-muted">Repository access settings are unavailable on this server.</p>;
  return <AccessChoices bot={b} settings={cur.data} onSaved={cur.set} refresh={cur.refresh} />;
}

function AccessChoices({ bot: b, settings, onSaved, refresh }: {
  bot: BotRow;
  settings: BotAccessSettings;
  onSaved: (next: BotAccessSettings) => void;
  refresh: () => void;
}) {
  const s = useSave();
  const { mode, manage, repos, selection_limit: limit } = settings;
  const full = mode === "full";
  const choices = full ? repos : settings.available;
  const configured = new Map(repos.map((r) => [r.repo, r]));
  const available = new Map(choices.map((r) => [r.repo, r.level]));
  const all = [...new Set([...available.keys(), ...configured.keys()])].sort();
  const atLimit = !full && manage && configured.size >= limit && all.length > configured.size;
  const put = (next: BotAccessInput) => {
    void s.run(async () => {
      const saved = await viewerBots.setAccess(b.owner, b.handle, next);
      const mode = Array.isArray(next) ? "selected" : "full";
      onSaved({ ...settings, mode, repos: saved, available: mode === "full" ? [] : choices });
      putTeamBot({ ...b, access_mode: mode });
    })();
  };
  const changeMode = async (on: boolean) => {
    if (on) return put({ mode: "full" });
    // Freeze today's levels when switching to a selection. Never silently truncate a large team.
    if (repos.length <= limit) return put(repos);
    if (await confirmAction(`Start with no repositories? You can select up to ${limit}. Turning off Full access removes all ${repos.length} until you choose which ones to allow.`, { action: "Remove access", danger: true })) put([]);
  };
  const changeLevel = async (repo: string, level: Level) => {
    const next = new Map(configured);
    if (level === "off") next.delete(repo);
    else next.set(repo, { repo, level });
    // A replacement must fit today's grants, even if a different repository lost access.
    let restricted = false;
    for (const [name, row] of next) {
      const max = available.get(name);
      if (!max) next.delete(name);
      else if (max === "read" && row.level === "write") next.set(name, { repo: name, level: "read" });
      else continue;
      restricted = true;
    }
    if (restricted && !await confirmAction("Update other permissions too? Some saved permissions are no longer available. Saving this change also removes unavailable repositories and reduces write access where you can only read.", { action: "Update permissions" })) return;
    put([...next.values()]);
  };
  return (
    <div className="space-y-3">
      <label className={`${sheet} flex items-start justify-between gap-4 p-3`}>
        <span className="min-w-0">
          <span className="block text-[13px] font-medium text-fg">Full access</span>
          <span className="mt-1 block wrap-anywhere text-[12.5px] leading-relaxed text-muted">
            {b.personal ? "Everything its person can reach, now and later, including organizations that allow personal bots." : <>Covers all current and future repositories in {b.owner}, within each person’s permissions.</>}
            {full && manage && <> On by default: turn it off only to limit @{b.handle} to chosen repositories.</>}
          </span>
        </span>
        <Switch checked={full} onChange={(on) => void changeMode(on)} disabled={s.busy || !manage} aria-label="Full access" />
      </label>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-[12.5px] font-medium text-fg">{full ? accessLine(repos) : "Selected repositories"}</p>
        <div className="flex items-center gap-3 text-[12px] text-muted">
          {!full && manage && repos.length > 1 && (
            <button type="button" className="hover:text-fg" disabled={s.busy} onClick={async () => {
              if (await confirmAction(`Clear the selection? This removes access to all ${repos.length} selected repositories.`, { action: "Remove access" })) put([]);
            }}>Clear</button>
          )}
          <button type="button" aria-label="Refresh repositories" className="hover:text-fg" disabled={s.busy} onClick={refresh}>Refresh</button>
        </div>
      </div>
      {s.error && <p role="alert" className="wrap-anywhere text-[12.5px] text-danger">{s.error}</p>}
      {atLimit && <p className="text-[12.5px] text-muted">You’ve selected the maximum of {limit}. Turn one off to add another.</p>}
      {manage && all.length === 0 && (
        <p className="text-[12.5px] leading-relaxed text-muted">
          <Link href="/dashboard/code" className="text-accent hover:underline" target="_blank" rel="noopener">Add a repository to roll</Link>{full ? " and this bot will get access automatically." : ", then refresh this list to grant access."}
        </p>
      )}
      {all.length > 0 && (
        <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
          {all.map((repo) => {
            const row = configured.get(repo);
            return (
              <li key={repo} className="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5">
                <span className="min-w-0 wrap-anywhere font-mono text-[12.5px] text-fg">{repo}</span>
                {full || !manage ? (
                  <span className="text-[12px] font-medium text-muted">{upper(row?.level ?? "off")}</span>
                ) : (
                  <LevelToggle
                    label={`Access to ${repo}`}
                    value={row?.level ?? "off"}
                    max={atLimit && !row ? undefined : available.get(repo)}
                    saving={s.busy}
                    onChange={(level) => void changeLevel(repo, level)}
                  />
                )}
              </li>
            );
          })}
        </ul>
      )}
      <p className="wrap-anywhere text-[12.5px] leading-relaxed text-muted">
        {manage ? <>@{b.handle} can push to its own branches with write access. A person reviews and lands changes.</> : <>Ask an admin of {b.owner} to change repository access.</>}
      </p>
      {!s.error && <Said {...s} />}
    </div>
  );
}

const money = (s: string) => (s.trim() === "" ? null : Math.max(0, Number(s)));
const MONEY = /^\d+(\.\d{1,2})?$/;
/** Why a budget field won't save as typed (never a cap dropped or a number moved without a word). */
export function budgetProblem(monthly: string, session: string, minutes: string, children: string, lead: boolean): string | null {
  if (monthly.trim() && !MONEY.test(monthly.trim())) return "A month is dollars, like 50 or 12.50.";
  if (session.trim() && !MONEY.test(session.trim())) return "A session is dollars, like 5 or 2.50.";
  const m = Number(minutes);
  if (!Number.isInteger(m) || m < 1 || m > 240) return "Minutes a turn is 1 to 240.";
  const c = Number(children);
  if (lead && (!Number.isInteger(c) || c < 1 || c > 200)) return "Issues a goal is 1 to 200.";
  return null;
}

/** Its budget, each field applied when the person leaves it. */
function BudgetForm({ bot: b, onSave }: { bot: BotRow; onSave: (budget: BotRow["budget"]) => Promise<void> }) {
  const [monthly, setMonthly] = useState(b.budget.monthly_usd?.toString() ?? "");
  const [session, setSession] = useState(b.budget.session_usd?.toString() ?? "");
  const [minutes, setMinutes] = useState(String(b.budget.turn_minutes));
  const [children, setChildren] = useState(String(b.budget.goal_children ?? 30));
  const usage = useLoad(() => viewerBots.usage(b.owner, b.handle), [b.owner, b.handle]);
  const s = useSave();
  const problem = budgetProblem(monthly, session, minutes, children, b.can_lead);
  const next = { monthly_usd: money(monthly), session_usd: money(session), turn_minutes: Number(minutes), goal_children: b.can_lead ? Number(children) : (b.budget.goal_children ?? 30) };
  const dirty = next.monthly_usd !== b.budget.monthly_usd || next.session_usd !== b.budget.session_usd || next.turn_minutes !== b.budget.turn_minutes || next.goal_children !== b.budget.goal_children;
  // Only what reads as typed is saved: a bad amount or a minute count out of range says why instead.
  const commit = () => !problem && dirty && void s.run(() => onSave(next))();
  const spent = usage.status === "ready" ? usage.data.usd : (b.usd_month ?? 0);
  // No budget set: $50 a month on a key (a plan's turns cost nothing, so they count for none).
  const cap = next.monthly_usd ?? KEY_MONTHLY_USD;
  const fallback = next.monthly_usd == null;
  const pct = Math.min(100, (spent / cap) * 100);
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        commit();
      }}
      onBlur={commit}
      className="space-y-3"
    >
      {spent >= cap * 0.8 ? <BudgetAlert spent={spent} budget={cap} fallback={fallback} handle={b.handle} /> : null}
      <div className={`${sheet} px-4 py-4`}>
        <p className="text-[13px]">
          <span className="font-mono text-[18px] font-semibold tracking-[-0.02em] tabular-nums">${spent.toFixed(2)}</span>
          <span className="text-muted">
            {" "}
            of ${cap.toFixed(0)} this month{fallback ? " (the default on a key)" : ""}
          </span>
        </p>
        {usage.status === "ready" && (
          <p className="mt-0.5 text-[12px] text-subtle">
            {usage.data.turns} turns · {usage.data.minutes} min
            {usage.data.by_credential.length > 0 && ` · ${usage.data.by_credential.map((c) => `${c.turns} on ${c.mode === "pool" ? "the pool" : c.mode === "gateway" ? "the model gateway" : c.mode === "endpoint" ? "keys" : "plans"}`).join(", ")}`}
          </p>
        )}
        <div className="relative mt-3 h-1.5 overflow-hidden rounded-full bg-line" role="meter" aria-valuemin={0} aria-valuemax={cap} aria-valuenow={spent} aria-label="Spent this month">
          <div className={`h-full rounded-full transition-[width] duration-500 ease-out motion-reduce:transition-none ${pct >= 100 ? "bg-danger" : pct >= 80 ? "bg-fg/75" : "bg-fg/40"}`} style={{ width: `${pct}%` }} />
          <span aria-hidden className="absolute inset-y-0 left-[80%] w-px bg-bg" />
        </div>
        <div className="mt-4 grid grid-cols-2 gap-3">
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
              <span className="block text-[11.5px] text-subtle">The most a plan makes (1–200).</span>
            </label>
          )}
        </div>
      </div>
      {problem && (
        <p role="alert" className="text-[12px] text-danger">
          {problem}
        </p>
      )}
      <Said {...s} />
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
            if (isExpandedPage(window.location.pathname)) void navigate({ href: "/dashboard" });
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

type Level = "off" | BotAccess["level"];

function LevelToggle({ value, max, onChange, saving, label }: {
  value: Level;
  max: BotAccess["level"] | undefined;
  onChange: (v: Level) => void;
  saving: boolean;
  label: string;
}) {
  const name = useId();
  return (
    <span role="radiogroup" aria-label={label} aria-busy={saving} className="flex shrink-0 rounded-lg border border-line-2 p-0.5">
      {(["off", "read", "write"] as const).map((level) => {
        const disabled = (level === "read" && !max) || (level === "write" && max !== "write");
        return (
          <label key={level} title={disabled ? `You can’t grant ${level} access to this repository.` : undefined} className="relative">
            <input
              type="radio"
              name={name}
              className="peer absolute top-1/2 left-0 z-10 size-full -translate-y-1/2 cursor-pointer opacity-0 disabled:cursor-not-allowed pointer-coarse:h-10"
              checked={value === level}
              disabled={disabled}
              aria-disabled={saving || undefined}
              onChange={() => !saving && onChange(level)}
            />
            <span className={`flex min-h-6 items-center justify-center rounded-md px-2 py-0.5 text-[12px] transition-colors duration-150 peer-focus-visible:ring-2 peer-focus-visible:ring-accent/70 pointer-coarse:min-w-10 ${value === level ? "bg-fg/[0.08] font-medium text-fg" : "text-muted peer-hover:text-fg peer-disabled:opacity-45"}`}>
              {upper(level)}
            </span>
          </label>
        );
      })}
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
  github_signin: "whether it uses its owner's GitHub connection",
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
  no_repo: "the repo it was about was gone",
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
  if (a.action === "instructions") return line.replace("the job description", `${whose} job description`);
  if (a.action === "turn.credential" || a.action === "turn.refused") return line.replace("a turn", `a turn of ${who}`).replace(/\bit (was|had|has|can't)\b/, `${a.bot ? who : "the bot"} $1`);
  if (a.action.startsWith("schedule.")) return line.replace("a schedule", `a schedule of ${who}`);
  return line.replace(/\bits\b/g, whose).replace(/\bit\b/g, who);
}

function auditWords(a: AuditEntry): string {
  const d = a.detail as Record<string, unknown>;
  const s = (k: string) => (d[k] === null || d[k] === undefined ? "" : String(d[k]));
  switch (a.action) {
    case "created":
      if (d.mode === "full") return `made @${s("handle")} with Full access`;
      return `made @${s("handle")}${Number(d.repos) > 0 ? ` with ${s("repos")} ${Number(d.repos) === 1 ? "repository" : "repositories"}` : ""}`;
    case "edited":
      return `changed ${fieldNames(d.fields, BOT_FIELD)}`;
    case "deleted":
      return `removed @${s("handle")}`;
    case "access": {
      if (d.mode === "full") return "gave it Full access to current and future repositories";
      const repos = Array.isArray(d.repos) ? (d.repos as { repo?: string; level?: string }[]) : [];
      if (!repos.length) return "took away every repository it could touch";
      const named = repos.slice(0, 3).map((r) => `${r.repo ?? "?"}${r.level === "write" ? " (write)" : ""}`).join(", ");
      return `set what it may touch: ${named}${repos.length > 3 ? ` and ${repos.length - 3} more` : ""}`;
    }
    case "instructions":
      return `saved the job description, version ${s("rev")}`;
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
      return `ran a turn on ${mode === "pool" ? "the pool" : mode === "gateway" ? "the model gateway" : mode === "endpoint" ? "a key" : mode === "owner_plan" || mode === "asker_plan" ? "a plan" : (mode.replaceAll("_", " ") || "nothing")}`;
    }
    case "turn.refused":
      return `didn't run a turn: ${REFUSED[s("reason")] ?? s("reason").replaceAll("_", " ")}`;
    case "mcp.call":
      if (d.outcome === "refused") return `was refused ${s("tool")} through roll code's MCP server${d.why ? `: ${s("why")}` : ""}`;
      return `called ${s("tool")} through roll code's MCP server${d.outcome === "error" ? ", which failed" : ""}`;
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
    case "pool.machine.join":
      return "connected a machine to the pool";
    case "pool.machine.leave":
      return "disconnected a machine from the pool";
    case "pool.machine.failed":
      return "tried to connect a machine to the pool, and it didn't join";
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

