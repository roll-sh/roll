import { useState } from "react";
import { Pause, Play, Plus, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { saving, setKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { call, callQuiet } from "@/lib/roll-api";
import type { Schedule as Row, ScheduleContents, ScheduleUpdate } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { Folded, TextField } from "../settings";
import { Button, Heard, Say } from "../states";
import { contentsOf, useTasks, type Schedule } from "./data";
import { To } from "./overview";
import { Choose } from "./pick";
import { CopyId, Fact, Held, useOpened } from "./run";
import { backTo, blank, changedOf, draftOf, Field, sentOf, stays, What, type Draft } from "./start";
import { nameOf, oftenOf, targetOf, until, when, whyOf } from "./words";

const pathOf = (base: string, id: string) => `${base}/schedules/${encodeURIComponent(id)}`;
/** What's done to a schedule: shown at once, and put back where it wasn't kept. */
export function useScheduled() {
  const { base, act, schedules, latest } = useTasks();
  const { go } = usePageAddress();
  const list = `${base}/schedules`;
  const show = (id: string, to: Partial<Schedule>) => setKnown<Schedule[]>(list, (all) => all.map((s) => (s.id === id ? { ...s, ...to } : s)));
  const pause = async (s: Schedule, paused: boolean, undone = false) => {
    show(s.id, { paused });
    const done = await act(s.id, `${nameOf(s)} wasn't ${paused ? "paused" : "resumed"}`, () => saving(list, () => call("POST", `${pathOf(base, s.id)}/${paused ? "pause" : "resume"}`)));
    if (!done) return show(s.id, { paused: !paused });
    void schedules.again();
    showNotice({ text: `${nameOf(s)} is ${paused ? "paused" : "on again"}`, action: undone ? undefined : { label: "Undo", run: () => void pause(s, !paused, true) } });
  };
  const now = async (s: Schedule) => {
    if (!(await act(s.id, `${nameOf(s)} wasn't started`, () => call("POST", `${pathOf(base, s.id)}/trigger`)))) return;
    showNotice({ text: `${nameOf(s)} was started`, action: s.starts.type === "function" ? { label: "See its runs", run: () => go({ place: "runs", of: s.starts.type === "function" ? s.starts.id : null }) } : undefined });
    void schedules.again();
    void latest.again();
  };
  const change = async (s: Schedule, to: ScheduleUpdate, says = "Saved", back?: ScheduleUpdate) => {
    const done = await act(s.id, "It wasn't changed", () => call("PATCH", pathOf(base, s.id), to));
    await schedules.again();
    if (done) showNotice({ text: says, action: back && { label: "Undo", run: () => void change(s, back, "Undone") } });
    return !!done;
  };
  const remove = async (s: Schedule) => {
    const back = s.own ? "Its function asks for it in code, so it comes back when the app is read again. Pausing it lasts." : "What it sends goes with it. This can't be undone.";
    if (!(await confirmAction(`Delete ${nameOf(s)}? ${back}`))) return;
    if (!(await act(s.id, "It wasn't deleted", () => call("DELETE", pathOf(base, s.id))))) return;
    go({ item: null }, true);
    setKnown<Schedule[]>(list, (all) => all.filter((x) => x.id !== s.id));
    showNotice({ text: `${nameOf(s)} was deleted` });
  };
  return { pause, now, change, remove };
}

const kindOf = (s: Schedule) => (s.starts.type === "function" ? "Runs a function" : s.starts.type === "event" ? `Sends ${s.starts.name}` : s.starts.to === "url" ? `${s.starts.method ?? "POST"} ${targetOf(s.starts)}` : `Sends to ${s.starts.to} ${s.starts.name}`);

export function Schedules() {
  const { schedules, busy } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const { pause, now } = useScheduled();
  const all = schedules.value ?? [];
  const sorted = [...all].sort((a, b) => Number(a.paused) - Number(b.paused) || (a.next ?? Infinity) - (b.next ?? Infinity));
  return (
    <div className="tk">
      <div className="tk-top">
        <h2>
          Schedules <small>{all.length || ""}</small>
        </h2>
        {can.change && (
          <Button onClick={() => go({ item: "new" })}>
            <Plus />
            New schedule
          </Button>
        )}
      </div>
      <Heard of={schedules} what="its schedules">
        {() =>
          all.length ? (
            <ul className="tk-table">
              {sorted.map((s) => (
                <li key={s.id} data-off={s.paused || undefined} data-here={asked.item === s.id || undefined}>
                  <To className="tk-fn" change={{ item: s.id }} aria-current={asked.item === s.id || undefined}>
                    <strong>{nameOf(s)}</strong>
                    <span>{oftenOf(s.cron, s.tz)}</span>
                  </To>
                  <span>{kindOf(s)}</span>
                  <span>{s.paused ? "Paused" : s.next ? `${when(s.next)}, ${until(s.next)}` : ""}</span>
                  {can.change && (
                    <span className="tk-does">
                      <button className="rp-place" disabled={busy === s.id} onClick={() => void now(s)}>
                        Run now
                      </button>
                      <button className="rp-place" disabled={busy === s.id} onClick={() => void pause(s, !s.paused)}>
                        {s.paused ? "Resume" : "Pause"}
                      </button>
                    </span>
                  )}
                </li>
              ))}
            </ul>
          ) : (
            <Say title="Nothing is scheduled" action={can.change && <Button onClick={() => go({ item: "new" })}>New schedule</Button>}>
              A schedule runs a function, sends an event or calls an address, as often as you say. Functions can also bring their own.
            </Say>
          )
        }
      </Heard>
    </div>
  );
}

const often: readonly (readonly [string, string])[] = [
  ["*/5 * * * *", "Every 5 minutes"],
  ["0 * * * *", "Every hour"],
  ["0 9 * * *", "Every day at 9"],
  ["0 9 * * 1-5", "Weekdays at 9"],
  ["0 9 * * 1", "Mondays at 9"],
];
const mine = () => Intl.DateTimeFormat().resolvedOptions().timeZone;
const zones = () => {
  // Asked once: it's slow, and there are over 400 of them.
  const here = mine();
  return [...new Set(["UTC", here, ...Intl.supportedValuesOf("timeZone")])].map((id) => ({ id, says: id === here ? "Yours" : undefined }));
};
const wrongOften = (v: string) => (/^@/.test(v) || [5, 6].includes(v.split(/\s+/).length) ? undefined : "Five fields, as 0 9 * * 1, or @every 10m");

/** One schedule: what it starts, when, and what it did last. */
export function OneSchedule({ id }: { id: string }) {
  const { schedules, busy } = useTasks();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const { pause, now, remove } = useScheduled();
  const s = schedules.value?.find((x) => x.id === id);
  const close = () => go({ item: null });
  if (id === "new") return <New close={close} />;
  return (
    <Beside
      title={s ? nameOf(s) : "Schedule"}
      close={close}
      actions={
        s &&
        can.change && (
          <Button disabled={busy === s.id} onClick={() => void now(s)}>
            <Play />
            Run now
          </Button>
        )
      }
    >
      <div className="tk-one">
        <Heard of={schedules} what="this schedule">
          {() =>
            !s ? (
              <p className="tk-quiet">It isn&apos;t here any more.</p>
            ) : (
              <>
                <Told s={s} />
                {can.change && (
                  <div className="tk-decide tk-row">
                    <Button disabled={busy === s.id} onClick={() => void pause(s, !s.paused)}>
                      {s.paused ? <Play /> : <Pause />}
                      {s.paused ? "Resume" : "Pause"}
                    </Button>
                    {can.manage && (
                      <Button data-danger="" disabled={busy === s.id} onClick={() => void remove(s)}>
                        <Trash2 />
                        Delete
                      </Button>
                    )}
                  </div>
                )}
              </>
            )
          }
        </Heard>
      </div>
    </Beside>
  );
}

function Told({ s }: { s: Schedule }) {
  const { base } = useTasks();
  const { can } = useOpenCard();
  const { change } = useScheduled();
  return (
    <>
      <dl className="tk-facts">
        <Fact name="Starts">
          {s.starts.type === "function" ? <To change={{ place: "functions", item: s.starts.id }}>{s.starts.id}</To> : s.starts.type === "event" ? <To change={{ place: "events", name: s.starts.name }}>{s.starts.name}</To> : kindOf(s)}
        </Fact>
        {can.change ? (
          <>
            <div className="tk-edit">
              <dt>When</dt>
              <dd>
                <TextField name="When, as cron" value={s.cron} wrong={wrongOften} save={(cron) => void change(s, { cron }, oftenOf(cron, s.tz), { cron: s.cron })} />
                <small>{oftenOf(s.cron, s.tz)}</small>
              </dd>
            </div>
            <div className="tk-edit">
              <dt>Time zone</dt>
              <dd>
                <Choose items={zones()} value={s.tz ?? "UTC"} label="Time zone" what="time zones" pick={(tz) => void change(s, { tz: tz === "UTC" ? null : tz }, oftenOf(s.cron, tz), { tz: s.tz ?? null })} />
              </dd>
            </div>
            <div className="tk-edit">
              <dt>Name</dt>
              <dd>
                <TextField name="Name" words value={s.label ?? ""} placeholder={nameOf({ ...s, label: undefined })} save={(label) => void change(s, { label: label || null }, "Saved", { label: s.label ?? null })} />
              </dd>
            </div>
          </>
        ) : (
          <Fact name="When">{oftenOf(s.cron, s.tz)}</Fact>
        )}
        <Fact name="Last time">{s.last ? s.sent && s.starts.type === "message" ? <To change={{ place: "messages", item: s.sent }}>{when(s.last)}</To> : when(s.last) : "Never"}</Fact>
        <Fact name="Id">
          <CopyId id={s.id} />
        </Fact>
      </dl>
      {s.own && <p className="tk-quiet">Its function asks for it in code. What you change here lasts until the app is read again.</p>}
      <div>
        <h3>Next</h3>
        {s.coming.length ? (
          <ol className="tk-coming">
            {s.coming.map((t) => (
              <li key={t}>
                <span>{when(t)}</span>
                <span>{until(t)}</span>
              </li>
            ))}
          </ol>
        ) : (
          <p className="tk-quiet">{s.paused ? "Not while it's paused." : "Never again."}</p>
        )}
      </div>
      {s.starts.type !== "function" && s.starts.has && (
        <Held
          says="Show what it sends"
          open={async () => {
            const { target: t } = await contentsOf<ScheduleContents>(pathOf(base, s.id));
            if (t.type === "event") return [["Data", t.data]];
            if (t.type === "publish") return [["Address", t.request.url], ["Headers", t.request.headers], ["Body", t.request.body ?? t.request.body_base64]];
            return [];
          }}
        />
      )}
      {can.change && (
        <div className="tk-folds">
          <Folded title="Change what it starts">
            <Another key={s.id} s={s} />
          </Folded>
        </div>
      )}
    </>
  );
}

type Target = ScheduleContents["target"];
/**
 * Something else for it to start. Whoever may open what it sends changes that, and what isn't typed stays. Whoever may not
 * gives it something new: an address of theirs would be sent what they can't open.
 */
function Another({ s }: { s: Schedule }) {
  const { base, busy, keeps } = useTasks();
  const { can } = useOpenCard();
  const { change } = useScheduled();
  const { starts } = s;
  const holds = starts.type !== "function" && starts.has;
  const [draft, set] = useState<Draft>({ ...blank, kind: starts.type, ...(starts.type === "function" ? { fn: starts.id } : starts.type === "event" ? { event: starts.name } : { to: starts.to, name: starts.to === "url" ? "" : starts.name, method: starts.method ?? "POST" }) });
  /** What it sends now, once somebody opened it to change it. */
  const [was, know] = useState<Target>();
  const [wrong, say] = useState<string>();
  const [opening, work] = useState(false);
  // What was opened is gone with the page, as everywhere.
  const asked = useOpened(() => {
    work(false);
    if (!was) return;
    know(undefined);
    set(blank);
  });
  const open = async () => {
    const theirs = asked();
    work(true);
    say(undefined);
    try {
      const { target } = await contentsOf<ScheduleContents>(pathOf(base, s.id));
      if (!theirs()) return;
      know(target);
      set(draftOf(target));
    } catch (e) {
      if (theirs()) say(whyOf(e));
    } finally {
      if (theirs()) work(false);
    }
  };
  const save = async () => {
    try {
      const { data: _, ...to } = (was ? changedOf(was, draft) : sentOf(draft)) as { data?: unknown } & ScheduleUpdate;
      if (!(await change(s, to, "It starts that from now on", was && (backTo(was) as ScheduleUpdate))) || !was) return;
      // The form may stay, when there's nothing left to open: then only with what the page shows of it anyway.
      know(undefined);
      set((d) => ({ ...blank, kind: d.kind, fn: d.fn, event: d.event, to: d.to, name: d.to === "url" ? "" : d.name, method: d.method }));
    } catch (e) {
      say(whyOf(e));
    }
  };
  const bad = wrong && (
    <p role="alert" data-bad="">
      {wrong}
    </p>
  );
  if (holds && can.contents && !was)
    return (
      <div className="tk-form">
        <p className="tk-quiet">What it sends now is opened for that{keeps ? ", and Opened contents says who did" : ""}.</p>
        {bad}
        <Button disabled={opening} onClick={() => void open()}>
          {opening ? "Opening…" : "Open and change it"}
        </Button>
      </div>
    );
  return (
    <form
      className="tk-form"
      onChange={() => say(undefined)}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      {holds && (
        <p className="tk-quiet">
          {was && stays(was, draft) ? "What you don't change stays, also what isn't shown here, as headers." : `This takes the place of all it sends now, its data and headers too.${was ? "" : " You can't open those, so you can't keep them either."}`}
        </p>
      )}
      <What draft={draft} set={set} later binary={was?.type === "publish" && was.request.body_base64 !== undefined && stays(was, draft)} />
      {bad}
      <Button type="submit" disabled={busy === s.id}>
        Change it
      </Button>
    </form>
  );
}

function New({ close }: { close: () => void }) {
  const { base, fns, schedules } = useTasks();
  const { go } = usePageAddress();
  const [draft, set] = useState<Draft>({ ...blank, kind: fns.length ? "function" : "message" });
  const [cron, setCron] = useState("0 9 * * *");
  const [tz, setTz] = useState(mine());
  const [label, setLabel] = useState("");
  const [id, setId] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState<string>();
  const add = async () => {
    try {
      const no = wrongOften(cron.trim());
      if (no) throw new Error(no);
      const { data: _, ...what } = sentOf(draft) as { data?: unknown };
      work(true);
      const made = await call<Row>("POST", `${base}/schedules`, { ...what, cron: cron.trim(), tz: tz === "UTC" ? undefined : tz, label: label.trim() || undefined, id: id.trim() || undefined });
      await schedules.again();
      go({ item: made.id }, true);
      showNotice({ text: `Added. ${oftenOf(cron, tz)}` });
    } catch (e) {
      say(whyOf(e));
    } finally {
      work(false);
    }
  };
  return (
    <Beside title="New schedule" close={close}>
      <form
        className="tk-one tk-form"
        onChange={() => say(undefined)}
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <What draft={draft} set={set} later />
        <Field name="When" hint={oftenOf(cron, tz)}>
          <input className="ls-text" value={cron} onChange={(e) => setCron(e.target.value)} autoComplete="off" spellCheck={false} />
        </Field>
        <div className="tk-often">
          {often.map(([v, says]) => (
            <button key={v} type="button" className="rp-place" aria-pressed={v === cron} onClick={() => setCron(v)}>
              {says}
            </button>
          ))}
        </div>
        <div className="tk-field">
          <span>Time zone</span>
          <Choose items={zones()} value={tz} label="Time zone" what="time zones" pick={setTz} />
        </div>
        <Field name="Name">
          <input className="ls-text" data-words="" value={label} onChange={(e) => setLabel(e.target.value)} placeholder="What it starts, when left out" autoComplete="off" />
        </Field>
        <Field name="Id" hint="For code that changes it later. One is made when it's left out.">
          <input className="ls-text" value={id} onChange={(e) => setId(e.target.value)} placeholder="nightly-report" autoComplete="off" spellCheck={false} />
        </Field>
        {wrong && (
          <p role="alert" data-bad="">
            {wrong}
          </p>
        )}
        <Button type="submit" data-main="" disabled={busy}>
          {busy ? "One moment…" : "Add schedule"}
        </Button>
      </form>
    </Beside>
  );
}
