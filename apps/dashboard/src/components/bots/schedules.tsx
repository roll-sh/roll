import { Pencil, Play, Plus, Trash2, X } from "lucide-react";
import { useRef, useState, type FormEvent } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { ScheduleField } from "@/components/agents/automations/schedule-field";
import { Segmented } from "@/components/agents/ui/toggle-group";
import { Select } from "@/components/agents/ui/select";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { viewerBots, type BotRow, type RoutineCondition, type ScheduledAsk, type ScheduledAskInput, type StandingApprovalInput } from "@/lib/bots-api";
import { usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { useWorkspace } from "@/lib/workspace-store";
import { routineWhen } from "@/lib/bot-together";
import { ApiError } from "@/lib/code-call";
import { botAppHref } from "@/lib/bots-panel";
import { ago, formatDateTime } from "@/lib/time";
import { DotLine, Failed, field, ghost, Rows, Section, solid, useLoad } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { useNow } from "./clock";
import { StateGlyph } from "./state-glyph";

const CONDITIONS: Record<Extract<RoutineCondition, string>, string> = {
  default_branch_moved: "only if the default branch moved",
  open_changes: "only if there are open changes",
};

/** A routine's check before the model, in words. */
function conditionText(c: RoutineCondition): string {
  return typeof c === "string" ? CONDITIONS[c] : `only if ${c.service}'s ${c.environment} is failing`;
}

const localZone = () => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
};

/** "in 23m", "in 5h", "Mon 9 Dec, 09:00": when it runs next, from here. */
function nextText(at: number, now: number): string {
  const d = at - now;
  if (d < 60) return "in a moment";
  if (d < 3600) return `in ${Math.round(d / 60)}m`;
  if (d < 86_400) return `in ${Math.round(d / 3600)}h`;
  return new Date(at * 1000).toLocaleString("en-GB", { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
}

/**
 * A bot's routines, its scheduled asks (docs/code/bots.md §5.1, §5.12): what it's asked and when,
 * in words ("Every weekday at 9:00", "Once, tomorrow 14:00"), the check before it runs ("only if
 * the default branch moved"), when it runs next, on or off, who set it up; each paused, removed,
 * run now or edited in place. Each run is an
 * unattended turn in its maker's chat with the bot, acting within the rights its maker has now: when they can no longer manage
 * the bot it turns itself off, and its note says why. Members read them; admins (as people) make
 * and change them. The when is the automations' schedule field (`ScheduleField`), so a bot's
 * schedule and an automation's read and parse the same. A roll without bots has no section.
 */
export function Schedules({ bot: b, manage, bare = false }: { bot: BotRow; manage: boolean; bare?: boolean }) {
  const list = useLoad(() => viewerBots.schedules(b.owner, b.handle), [b.owner, b.handle]);
  // Live on the owner's stream (`bot_routine`): made, changed, run, skipped, parked or removed.
  const live = useBotStream([b.owner], (ev) => {
    if (ev.type !== "bot_routine" || ev.routine.bot !== b.id || list.status !== "ready") return;
    const r = ev.routine;
    const rows = list.data ?? [];
    if ("deleted" in r) return list.set(rows.filter((x) => x.id !== r.id));
    const shown = rows.find((x) => x.id === r.id);
    if (shown && shown.updated_at > r.updated_at) return;
    list.set(shown ? rows.map((x) => (x.id === r.id ? r : x)) : [...rows, r]);
  });
  usePollWhenDown(live, () => void list.reload(), 60_000);
  if (list.status === "absent") return bare ? <p className="text-[13px] text-muted">Schedules aren&apos;t on this roll yet.</p> : null;
  if (bare) return <ScheduleList bot={b} list={list} manage={manage} />;
  return (
    <Section id="schedules" title="Routines" lead={`Things @${b.handle} is asked on a schedule. Each run is a turn in the chat of whoever set it up, that no one waits on: it runs on the owner's setting for unattended work, within their rights.`}>
      <ScheduleList bot={b} list={list} manage={manage} />
    </Section>
  );
}

function ScheduleList({ bot: b, list, manage }: { bot: BotRow; list: ReturnType<typeof useLoad<ScheduledAsk[]>>; manage: boolean }) {
  const [adding, setAdding] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  if (list.status === "loading") return <Rows n={2} />;
  if (list.status === "error") return <Failed what="its schedules" error={list.error} onRetry={() => void list.reload()} />;
  const rows = list.data ?? [];
  const put = (x: ScheduledAsk) => list.set(rows.some((r) => r.id === x.id) ? rows.map((r) => (r.id === x.id ? x : r)) : [...rows, x]);
  const drop = (id: string) => list.set(rows.filter((r) => r.id !== id));
  return (
    <div className="space-y-3">
      {rows.length > 0 ? (
        <ul className="divide-y divide-line overflow-hidden rounded-xl border border-line">
          {rows.map((x) => (
            <ScheduleRow key={x.id} bot={b} item={x} now={now} manage={manage} onSaved={put} onRemoved={() => drop(x.id)} />
          ))}
        </ul>
      ) : (
        !adding && (
          <p className="rounded-xl border border-dashed border-line px-4 py-4 text-[13px] leading-relaxed text-muted">
            {manage ? "Nothing yet. Ask it something every morning, every Monday or once; each run shows in your chat with it." : "Nothing yet."}
          </p>
        )
      )}
      <Collapse open={adding}>
        <div className="rounded-xl border border-line-2 bg-fg/[0.02] p-4">
          <ScheduleForm
            bot={b}
            initial={null}
            onCancel={() => {
              setAdding(false);
              // The button comes back with the next render.
              requestAnimationFrame(() => addButton.current?.focus());
            }}
            onSaved={(x) => {
              put(x);
              setAdding(false);
              // The button comes back with the next render.
              requestAnimationFrame(() => addButton.current?.focus());
            }}
          />
        </div>
      </Collapse>
      {!adding && manage && (
        <button ref={addButton} type="button" onClick={() => setAdding(true)} className={ghost}>
          <Plus className="size-3.5" />
          New routine
        </button>
      )}
      {!manage && <p className="text-[12px] text-subtle">Only {b.owner}&apos;s admins make and change routines: each run spends the owner&apos;s setting for unattended work.</p>}
    </div>
  );
}

function ScheduleRow({ bot: b, item: x, now, manage, onSaved, onRemoved }: { bot: BotRow; item: ScheduledAsk; now: number; manage: boolean; onSaved: (x: ScheduledAsk) => void; onRemoved: () => void }) {
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState<"toggle" | "run" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [started, setStarted] = useState<string | null>(null);
  const edit = useRef<HTMLButtonElement>(null);
  const when = routineWhen(x, now);
  const toggle = async (on: boolean) => {
    setBusy("toggle");
    setError(null);
    onSaved({ ...x, enabled: on, next_run_at: on ? x.next_run_at : null });
    try {
      onSaved(await viewerBots.editSchedule(b.owner, b.handle, x.id, { enabled: on }));
    } catch (e) {
      onSaved(x);
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  const remove = async () => {
    setBusy("toggle");
    setError(null);
    try {
      await viewerBots.removeSchedule(b.owner, b.handle, x.id);
      onRemoved();
    } catch (e) {
      setError(errorText(e));
      setBusy(null);
    }
  };
  const run = async () => {
    setBusy("run");
    setError(null);
    try {
      const t = await viewerBots.runSchedule(b.owner, b.handle, x.id);
      setStarted(botAppHref(b.owner, b.handle));
      onSaved({ ...x, last: { at: Math.floor(Date.now() / 1000), session: t.session, display: t.state === "failed" || t.state === "refused" ? "failed" : t.state === "done" ? "done" : t.state === "stopped" ? "stopped" : "working" } });
    } catch (e) {
      // Its maker can't manage the bot any more: the server turned it off and says why.
      if (e instanceof ApiError && e.status === 409) {
        setError("It's off: whoever set it up can no longer manage this bot. Edit it to run it as you.");
        void viewerBots.schedules(b.owner, b.handle).then((all) => {
          const now = all?.find((r) => r.id === x.id);
          if (now) onSaved(now);
        });
      } else setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <li className={`transition-colors duration-150 ${editing ? "bg-fg/[0.02]" : ""}`}>
      <div className="flex items-start gap-3 px-4 py-3">
        <div className="min-w-0 flex-1">
          <p className={`line-clamp-2 text-[13px] leading-snug text-pretty ${x.enabled ? "text-fg" : "text-muted"}`}>{x.message}</p>
          <DotLine className="mt-1 text-[12px] text-subtle">
            <span className={when === x.cron ? "font-mono" : ""}>
              {when}
              {!x.once && x.timezone !== localZone() ? `, ${x.timezone.replace(/_/g, " ")}` : ""}
            </span>
            {x.repo && <span>in {x.repo}</span>}
            {x.only_if && <span>{conditionText(x.only_if)}</span>}
            {x.standing.length > 0 && <span>{standingLine(x.standing)}</span>}
            <span>set up by @{x.created_by}</span>
            {x.enabled && x.next_run_at ? !x.once && <span title={formatDateTime(x.next_run_at)}>next {nextText(x.next_run_at, now)}</span> : <span>{x.once ? "Done" : "Paused"}</span>}
            {x.last && (
              <Link href={botAppHref(b.owner, b.handle)} className="inline-flex items-center gap-1.5 rounded outline-none hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70">
                <StateGlyph state={x.last.display} word={false} />
                ran {ago(x.last.at, now)}
              </Link>
            )}
          </DotLine>
          {x.waiting ? (
            <p className="mt-1.5 flex min-w-0 items-center gap-1.5 text-[12px] text-muted">
              <StateGlyph state="needs_you" word={false} />
              <span className="min-w-0 truncate">
                Waits on @{x.waiting.on}: {x.waiting.what}
              </span>
              <Link href={botAppHref(b.owner, b.handle)} className="shrink-0 text-fg/85 underline-offset-2 hover:text-fg hover:underline">
                Answer
              </Link>
            </p>
          ) : (
            x.note && (
              <p className="mt-1 text-[12px] text-muted">
                {x.note}
                {x.untrusted && (
                  <>
                    {" "}
                    <Link href={botAppHref(b.owner, b.handle)} className="text-fg/85 underline-offset-2 hover:text-fg hover:underline">
                      Answer
                    </Link>
                  </>
                )}
              </p>
            )
          )}
          {manage && (
            <div className="mt-2 -ml-1.5 flex items-center gap-0.5">
              <button type="button" onClick={() => void run()} disabled={!!busy || b.estop} className="inline-flex h-7 items-center gap-1.5 rounded-lg px-1.5 text-[12px] text-muted transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-40" aria-label={`Run now: ${x.message}`}>
                <Play className="size-3.5" />
                {busy === "run" ? <span className="shimmer">Starting…</span> : "Run now"}
              </button>
              <button
                ref={edit}
                type="button"
                onClick={() => setEditing((v) => !v)}
                aria-expanded={editing}
                aria-label={`Edit: ${x.message}`}
                className="inline-flex h-7 items-center gap-1.5 rounded-lg px-1.5 text-[12px] text-muted transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
              >
                <Pencil className="size-3.5" />
                Edit
              </button>
              <button type="button" onClick={() => void remove()} disabled={!!busy} aria-label={`Remove: ${x.message}`} className="inline-flex h-7 items-center gap-1.5 rounded-lg px-1.5 text-[12px] text-muted transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-danger focus-visible:ring-2 focus-visible:ring-accent/70">
                <Trash2 className="size-3.5" />
                Remove
              </button>
            </div>
          )}
        </div>
        {manage && (
          <span className="grid h-6 shrink-0 place-items-center" title={x.enabled ? "Pause" : "Resume"}>
            <Switch checked={x.enabled} disabled={busy === "toggle"} onChange={(v) => void toggle(v)} aria-label={`On: ${x.message}`} />
          </span>
        )}
      </div>
      {(error || started) && (
        <p role={error ? "alert" : "status"} className={`fade-in px-4 pb-3 -mt-1 text-[12px] ${error ? "text-danger" : "text-muted"}`}>
          {error ?? (
            <>
              Started.{" "}
              <Link href={started!} className="text-accent hover:underline">
                Open the chat
              </Link>
            </>
          )}
        </p>
      )}
      <Collapse open={editing}>
        <div className="border-t border-line px-4 py-4">
          <ScheduleForm
            bot={b}
            initial={x}
            onCancel={() => {
              setEditing(false);
              edit.current?.focus();
            }}
            onSaved={(n) => {
              onSaved(n);
              setEditing(false);
              edit.current?.focus();
            }}
            onRemoved={onRemoved}
          />
        </div>
      </Collapse>
    </li>
  );
}

/** Tomorrow at 9:00 here, as a `datetime-local` value. */
function tomorrowAtNine(): string {
  const d = new Date(Date.now() + 86_400_000);
  d.setHours(9, 0, 0, 0);
  return localInput(d);
}
const localInput = (d: Date) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}T${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;

interface Draft {
  message: string;
  /** Repeats on `cron`, or runs once at `at` (a `datetime-local` value, here). */
  repeat: "cron" | "once";
  cron: string;
  timezone: string;
  at: string;
  only_if: RoutineCondition | null;
  standing: StandingApprovalInput[];
}

/** "deploys web to staging without asking". */
function standingLine(xs: ScheduledAsk["standing"]): string {
  const one = (s: ScheduledAsk["standing"][number]) => `${s.service_name}${s.project_name ? ` in ${s.project_name}` : ""} to ${s.environment}`;
  return `deploys ${xs.length <= 2 ? xs.map(one).join(" and ") : `${one(xs[0])} and ${xs.length - 1} more`} without asking`;
}

function ScheduleForm({ bot: b, initial, onSaved, onCancel, onRemoved }: { bot: BotRow; initial: ScheduledAsk | null; onSaved: (x: ScheduledAsk) => void; onCancel: () => void; onRemoved?: () => void }) {
  const fresh = (): Draft => ({
    message: initial?.message ?? "",
    repeat: initial?.once ? "once" : "cron",
    cron: initial && !initial.once ? initial.cron : "0 9 * * 1-5",
    timezone: initial && !initial.once ? initial.timezone : localZone(),
    at: initial?.once && initial.next_run_at ? localInput(new Date(initial.next_run_at * 1000)) : tomorrowAtNine(),
    only_if: initial?.only_if ?? null,
    standing: (initial?.standing ?? []).map((s) => ({ action: s.action, service: s.service, environment: s.environment })),
  });
  const [v, setV] = useState<Draft>(fresh);
  // The revision these fields came from: saving over a change they don't show is refused.
  const [rev] = useState(initial?.rev);
  const [busy, setBusy] = useState<"save" | "remove" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const was = initial ? fresh() : null;
  const dirty = !was || (Object.keys(v) as (keyof Draft)[]).some((k) => JSON.stringify(v[k]) !== JSON.stringify(was[k]));
  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (!v.message.trim()) return setError(`Say what @${b.handle} is asked.`);
    const at = Math.floor(new Date(v.at).getTime() / 1000);
    if (v.repeat === "once" && !(at > Date.now() / 1000 + 60)) return setError("Pick a time at least a minute from now.");
    setBusy("save");
    setError(null);
    try {
      const body: ScheduledAskInput = { message: v.message.trim(), ...(v.repeat === "once" ? { at } : { cron: v.cron, timezone: v.timezone }), only_if: v.only_if, standing: v.standing, ...(initial ? { rev } : { enabled: true }) };
      const saved = initial ? await viewerBots.editSchedule(b.owner, b.handle, initial.id, body) : await viewerBots.addSchedule(b.owner, b.handle, body);
      if (!initial) setV(fresh());
      onSaved(saved);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const remove = async () => {
    if (!initial) return;
    setBusy("remove");
    setError(null);
    try {
      await viewerBots.removeSchedule(b.owner, b.handle, initial.id);
      onRemoved?.();
    } catch (err) {
      setError(errorText(err));
      setBusy(null);
    }
  };
  const id = initial?.id ?? "new";
  return (
    <form onSubmit={(e) => void save(e)} className="space-y-4">
      <div className="space-y-1.5">
        <label htmlFor={`ask-${id}`} className="text-[12.5px] font-medium">
          What it&apos;s asked
        </label>
        <textarea
          id={`ask-${id}`}
          rows={2}
          autoFocus
          value={v.message}
          onChange={(e) => setV({ ...v, message: e.target.value })}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              onCancel();
            }
          }}
          placeholder={`Look over yesterday's merged pull requests and list anything that landed without a test.`}
          className="block w-full resize-y rounded-lg border border-line bg-bg/40 px-2.5 py-2 text-[13px] leading-relaxed outline-none transition-colors duration-150 placeholder:text-subtle focus:border-line-3"
        />
        {initial?.untrusted && <p className="text-[12px] text-muted">Outside text changed this routine. When @{initial.created_by} saves words of their own here, that confirms it.</p>}
      </div>
      <fieldset className="space-y-3">
        <legend className="mb-1.5 text-[12.5px] font-medium">When</legend>
        <Segmented
          label="Repeats or once"
          value={v.repeat}
          onChange={(repeat) => setV({ ...v, repeat })}
          options={[
            { value: "cron", label: "Repeats" },
            { value: "once", label: "Once" },
          ]}
        />
        {v.repeat === "cron" ? (
          <ScheduleField cron={v.cron} timezone={v.timezone} onChange={(w) => setV({ ...v, ...w })} />
        ) : (
          <input type="datetime-local" aria-label="At" value={v.at} onChange={(e) => e.target.value && setV({ ...v, at: e.target.value })} className={`${field} w-[15rem] font-mono text-[12.5px]`} />
        )}
      </fieldset>
      <div className="space-y-1.5">
        <span className="block text-[12.5px] font-medium">Only if</span>
        <Select
          label="Only if"
          value={typeof v.only_if === "string" ? v.only_if : v.only_if ? "service_failing" : "always"}
          onChange={(c) => setV({ ...v, only_if: c === "always" ? null : c === "service_failing" ? v.only_if : (c as RoutineCondition) })}
          className="w-[17rem] max-w-full"
          options={[
            { value: "always", label: "Every time" },
            { value: "default_branch_moved", label: "The default branch moved" },
            { value: "open_changes", label: "There are open changes" },
            // Set by a bot or the API; kept as it is here.
            ...(v.only_if && typeof v.only_if === "object" ? [{ value: "service_failing", label: conditionText(v.only_if) }] : []),
          ]}
        />
        <p className="text-[11.5px] text-subtle">Checked before it runs: when it fails, nothing runs and the routine says why. Run now skips it.</p>
      </div>
      {initial?.repo && (
        <p className="text-[12.5px] text-muted">
          Works in <span className="font-mono text-fg">{initial.repo}</span>
        </p>
      )}
      <Standing value={v.standing} names={Object.fromEntries((initial?.standing ?? []).map((s) => [s.service, s.service_name]))} onChange={(standing) => setV({ ...v, standing })} />
      <div className="flex flex-wrap items-center gap-2 pt-1">
        {initial && (
          <button type="button" onClick={() => void remove()} disabled={!!busy} className="mr-auto inline-flex h-7 items-center rounded-lg px-2 text-[12.5px] text-muted transition-colors duration-150 outline-none hover:text-danger focus-visible:ring-2 focus-visible:ring-accent/70">
            {busy === "remove" ? "Removing…" : "Remove"}
          </button>
        )}
        {error && (
          <span role="alert" className={`text-[12px] text-danger ${initial ? "" : "mr-auto"}`}>
            {error}
          </span>
        )}
        <span className={`flex items-center gap-2 ${initial || error ? "" : "ml-auto"}`}>
          <button type="button" onClick={onCancel} className={ghost}>
            Cancel
          </button>
          <button type="submit" disabled={!!busy || !dirty} className={solid}>
            {busy === "save" ? <span className="shimmer">Saving…</span> : initial ? "Save" : "Add routine"}
          </button>
        </span>
      </div>
    </form>
  );
}

/**
 * What its runs may do without asking (§5.12): deploy a service to an environment that isn't
 * production or protected, given now so a night's run can finish. Each still runs within the maker's
 * rights at the time; the server refuses one it can't take in advance and says which.
 */
function Standing({ value, names, onChange }: { value: StandingApprovalInput[]; names: Record<string, string>; onChange: (v: StandingApprovalInput[]) => void }) {
  const ws = useWorkspace();
  const services = [...ws.inventory.values()].filter((r) => r.kind === "service");
  const name = (id: string) => services.find((s) => s.ref === id)?.name ?? names[id] ?? id;
  const [service, setService] = useState<string | null>(null);
  const [env, setEnv] = useState("staging");
  const add = () => {
    const e = env.trim();
    if (!service || !e || value.some((x) => x.service === service && x.environment === e)) return;
    onChange([...value, { action: "deploy", service, environment: e }]);
    setService(null);
  };
  return (
    <div className="space-y-1.5">
      <span className="block text-[12.5px] font-medium">Without asking</span>
      {value.length > 0 && (
        <ul className="flex flex-wrap gap-1.5">
          {value.map((x) => (
            <li key={`${x.service}:${x.environment}`} className="inline-flex h-7 items-center gap-1 rounded-full border border-line-2 bg-fg/[0.05] pr-1 pl-2.5 text-[12.5px]">
              Deploy {name(x.service)} to {x.environment}
              <button type="button" aria-label={`Ask again before deploying ${name(x.service)} to ${x.environment}`} onClick={() => onChange(value.filter((y) => y !== x))} className="grid size-5 place-items-center rounded-full text-subtle transition-colors hover:bg-fg/[0.08] hover:text-fg">
                <X className="size-3.5" />
              </button>
            </li>
          ))}
        </ul>
      )}
      {value.length < 5 && services.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <Select label="Service it may deploy" value={service} placeholder="Deploy a service…" onChange={setService} className="w-[13rem] max-w-full" options={services.map((s) => ({ value: s.ref, label: s.name }))} />
          <span className="text-[12.5px] text-muted">to</span>
          <input aria-label="Environment" value={env} onChange={(e) => setEnv(e.target.value)} className={`${field} w-[8rem] font-mono text-[12.5px]`} />
          <button type="button" onClick={add} disabled={!service || !env.trim()} className={ghost}>
            Add
          </button>
        </div>
      )}
      <p className="text-[11.5px] text-subtle">Never production, a protected environment, a delete or a password: those still ask you.</p>
    </div>
  );
}
