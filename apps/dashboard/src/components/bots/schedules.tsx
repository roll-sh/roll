import { Pencil, Play, Plus } from "lucide-react";
import { useRef, useState, type FormEvent } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { ScheduleField } from "@/components/agents/automations/schedule-field";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { cronText } from "@/lib/automations-ui";
import { viewerBots, type BotRow, type ScheduledAsk, type ScheduledAskInput } from "@/lib/bots-api";
import { ApiError } from "@/lib/code-call";
import { botAppHref } from "@/lib/bots-panel";
import { ago, formatDateTime } from "@/lib/time";
import { DotLine, errorText, Failed, ghost, Rows, Section, solid, useLoad } from "./app-ui";
import { useNow } from "./clock";
import { StateGlyph } from "./state-glyph";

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
 * A bot's routines, its scheduled asks (docs/code/bots.md §5.1): what it's asked and when, in words,
 * when it runs next, on or off, who set it up; each edited in place, with Run now. Each run is an
 * unattended turn in its maker's chat with the bot, acting within the rights its maker has now: when they can no longer manage
 * the bot it turns itself off, and its note says why. Members read them; admins (as people) make
 * and change them. The when is the automations' schedule field (`ScheduleField`), so a bot's
 * schedule and an automation's read and parse the same. A roll without bots has no section.
 */
export function Schedules({ bot: b, manage, bare = false }: { bot: BotRow; manage: boolean; bare?: boolean }) {
  const list = useLoad(() => viewerBots.schedules(b.owner, b.handle), [b.owner, b.handle], 60_000);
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
            {manage ? "Nothing yet. Ask it something every morning or every Monday; each run shows in your chat with it." : "Nothing yet. An admin can set one up."}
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
          Add a schedule
        </button>
      )}
    </div>
  );
}

function ScheduleRow({ bot: b, item: x, now, manage, onSaved, onRemoved }: { bot: BotRow; item: ScheduledAsk; now: number; manage: boolean; onSaved: (x: ScheduledAsk) => void; onRemoved: () => void }) {
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState<"toggle" | "run" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [started, setStarted] = useState<string | null>(null);
  const edit = useRef<HTMLButtonElement>(null);
  const words = cronText(x.cron);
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
            <span>
              {words ?? <span className="font-mono">{x.cron}</span>}, {x.timezone.replace(/_/g, " ")}
            </span>
            <span>set up by @{x.created_by}</span>
            {x.enabled && x.next_run_at ? <span title={formatDateTime(x.next_run_at)}>next {nextText(x.next_run_at, now)}</span> : <span>Off</span>}
            {x.last && (
              <Link href={botAppHref(b.owner, b.handle)} className="inline-flex items-center gap-1.5 rounded outline-none hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70">
                <StateGlyph state={x.last.display} word={false} />
                ran {ago(x.last.at, now)}
              </Link>
            )}
          </DotLine>
          {x.note && !x.enabled && <p className="mt-1 text-[12px] text-muted">{x.note}</p>}
        </div>
        {manage && (
        <div className="flex shrink-0 items-center gap-1.5">
          <button type="button" onClick={() => void run()} disabled={!!busy || b.estop} className={`${ghost} max-sm:px-2`} aria-label={`Run now: ${x.message}`} title="Run now">
            <Play className="size-3.5" />
            <span className="max-sm:hidden">{busy === "run" ? <span className="shimmer">Starting…</span> : "Run now"}</span>
          </button>
          <button
            ref={edit}
            type="button"
            onClick={() => setEditing((v) => !v)}
            aria-expanded={editing}
            aria-label={`Edit: ${x.message}`}
            title="Edit"
            className="grid size-7 max-sm:size-9 place-items-center rounded-lg text-muted transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
          >
            <Pencil className="size-3.5" />
          </button>
          <span className="grid h-7 max-sm:h-9 place-items-center pl-1">
            <Switch checked={x.enabled} disabled={busy === "toggle"} onChange={(v) => void toggle(v)} aria-label={`On: ${x.message}`} />
          </span>
        </div>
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

function ScheduleForm({ bot: b, initial, onSaved, onCancel, onRemoved }: { bot: BotRow; initial: ScheduledAsk | null; onSaved: (x: ScheduledAsk) => void; onCancel: () => void; onRemoved?: () => void }) {
  const fresh = (): Required<ScheduledAskInput> => ({ message: initial?.message ?? "", cron: initial?.cron ?? "0 9 * * 1-5", timezone: initial?.timezone ?? localZone(), enabled: initial?.enabled ?? true });
  const [v, setV] = useState<Required<ScheduledAskInput>>(fresh);
  const [busy, setBusy] = useState<"save" | "remove" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const dirty = !initial || v.message !== initial.message || v.cron !== initial.cron || v.timezone !== initial.timezone;
  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (!v.message.trim()) return setError(`Say what @${b.handle} is asked.`);
    setBusy("save");
    setError(null);
    try {
      const body = { ...v, message: v.message.trim() };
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
      </div>
      <fieldset className="space-y-2">
        <legend className="mb-1.5 text-[12.5px] font-medium">When</legend>
        <ScheduleField cron={v.cron} timezone={v.timezone} onChange={(w) => setV({ ...v, ...w })} />
      </fieldset>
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
            {busy === "save" ? <span className="shimmer">Saving…</span> : initial ? "Save" : "Add schedule"}
          </button>
        </span>
      </div>
    </form>
  );
}
