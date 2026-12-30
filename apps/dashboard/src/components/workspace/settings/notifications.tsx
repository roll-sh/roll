import { useEffect, useRef, useState, type ReactNode } from "react";
import { useSession } from "@/lib/accounts-session";
import { appsApi, isOperatorOnly, type MyNotifications, type NotifyDelivery, type NotifyEmailTo, type NotifyEvent, type NotifyTarget, type Service } from "@/lib/apps-api";
import { saving, setKnown, useKnown, type Heard } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { confirmAction } from "../../confirm-dialog";
import { Choice, Line, Lines, Pick, Setting } from "../../resource/settings";
import { hearing } from "../../resource/service/settings-save";
import { AddForm, Count, Field, Is, OneOf, Toggle, Unread } from "../../resource/service/settings-parts";
import { envName, refusalOf, stamp } from "../../resource/service/words";
import { after, byKey, gets, getsOf, groups, known, mailed, muchOf, nameOf, offered, placeOf, places, usual, wordsOf, type Much } from "./news";
import { inOrder } from "../environments";
import { From, names, Once, Place, Several, wentWrong, type Of } from "./parts";
import { few } from "./words";
import { useShownOnce } from "../../resource/here";

export const pathOf = (project: string) => `/v1/apps/projects/${encodeURIComponent(project)}/notifications`;
type Change = Parameters<typeof appsApi.updateNotifyTarget>[2];

/** Where what happens with the project's apps is told, and what of it reaches whoever looks. */
export function Notifications({ project, may, kept, services = [] }: Of & { services?: readonly Service[] }) {
  const path = pathOf(project.id);
  const heard = useKnown<NotifyTarget[]>(path);
  const mine = useSession().status === "signed_in";
  // Only roll's admins may read these for now: whoever else is in still has their own mail.
  const closed = isOperatorOnly(heard.error);
  return (
    <>
      {!closed && <Places project={project} may={may} kept={kept} heard={heard} services={services} />}
      {mine && <Mine project={project} kept={kept} targets={heard.value} />}
      {!closed && <Browser />}
    </>
  );
}

type PlacesProps = Of & { heard: Heard<NotifyTarget[]>; services: readonly Service[] };
function Places({ project, may, kept, heard, services }: PlacesProps) {
  const path = pathOf(project.id);
  const [open, setOpen] = useState<{ id: string; /** It was just added. */ fresh?: boolean }>();
  /** Shown once: gone when somebody has it, and when the page is left. */
  const [secret, show] = useShownOnce<{ id: string; value: string }>("its secret");
  const all = heard.value;
  if (!all) return heard.error ? <Unread name="Where they go" again={() => void heard.again()} /> : <Setting name="Where they go" />;
  const apps = new Map(services.map((s) => [s.id, s.name]));
  const added = ({ secret, ...t }: NotifyTarget) => {
    setKnown<NotifyTarget[]>(path, (was) => [...was, t]);
    setOpen({ id: t.id, fresh: true });
    if (secret) show({ id: t.id, value: secret }, { name: `The target ${low(nameOf(t))}`, unseen: "its secret", end: () => gone(t) });
    kept.keep(gets(t, "what goes wrong"), () => void kept.save(() => gone(t), { say: "Undone" }));
  };
  const gone = async (t: NotifyTarget) => {
    await saving(path, () => toDo(`Remove ${low(nameOf(t))}`, () => appsApi.removeNotifyTarget(project.id, t.id)));
    // What went on from here goes nowhere now.
    setKnown<NotifyTarget[]>(path, (was) => was.filter((x) => x.id !== t.id).map((x) => (x.escalate?.to === t.id ? { ...x, escalate: undefined } : x)));
    show((s) => (s?.id === t.id ? undefined : s));
  };
  const remove = async (t: NotifyTarget) => {
    const name = nameOf(t, all);
    const before = all.filter((x) => x.escalate?.to === t.id).map((x) => nameOf(x, all));
    const on = before.length ? ` Problems nobody takes at ${few(before)} go nowhere then.` : "";
    // Only where it goes to is lost with it: who gets a mail can be said again.
    const back = t.kind === "email" && !on;
    if (!back && !(await confirmAction(`Remove ${low(name)}?${t.kind === "email" ? "" : ` To add it again you need its ${byKey(t.kind) ? "key" : "address"}, roll never shows it.`}${on}`, { action: "Remove", danger: true }))) return;
    const { to, events, environments, services, previews, escalate } = t;
    void kept.save(() => gone(t), {
      say: t.kind === "email" ? `No more ${low(name)}` : `${name} gets nothing any more`,
      undo: back
        ? async () => {
            const made = await add({ kind: "email", to, events, environments, services, previews, ...(escalate && { escalate }) });
            setKnown<NotifyTarget[]>(path, (was) => [...was, made]);
          }
        : undefined,
    });
  };
  const add = async (body: Parameters<typeof appsApi.addNotifyTarget>[1]) => {
    const made = await saving(path, () => toDo(`Add ${placeOf(body.kind)?.name ?? "it"}`, () => appsApi.addNotifyTarget(project.id, body)));
    void heard.again();
    return made;
  };
  return (
    <Setting name="Where they go" hint={!all.length && (may ? "Nobody is told when something goes wrong with an app here." : "Nobody is told anything yet.")}>
      {all.length > 0 && (
        <div className="ps-places">
          {all.map((t) => (
            <Place key={t.id} name={nameOf(t, all)} says={secret?.id === t.id ? "Its secret is only shown now" : getsOf(t, apps)} open={open?.id === t.id} toggle={() => setOpen(open?.id === t.id ? undefined : { id: t.id })}>
              <Told project={project} may={may} kept={kept} t={t} all={all} services={services} fresh={open?.fresh} remove={() => void remove(t)}>
                {secret?.id === t.id && (
                  <Once value={secret.value} done={() => show(undefined)}>
                    <b>Its secret.</b> Each message is signed with it.
                  </Once>
                )}
              </Told>
            </Place>
          ))}
        </div>
      )}
      {may && all.length < 20 && <Add add={async (body) => added(await add(body))} />}
    </Setting>
  );
}

const muches: readonly (readonly [Much, string])[] = [
  ["usual", "What goes wrong"],
  ["all", "Everything"],
  ["some", "Only some"],
];
type ToldProps = Of & { t: NotifyTarget; all: readonly NotifyTarget[]; services: readonly Service[]; fresh?: boolean; remove: () => void; /** What stands above its test. */ children: ReactNode };
function Told({ project, may, kept, t, all, services, fresh, remove, children }: ToldProps) {
  const path = pathOf(project.id);
  const name = nameOf(t, all);
  /** "Only some" was picked, and what it gets is still all of what it was. */
  const [some, pick] = useState(false);
  const much = some ? "some" : muchOf(t);
  const change = (to: Change, say?: string) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, k === "events" && muchOf(t) === "usual" ? null : (t[k as keyof Change] ?? null)])) as Change;
    const put = (x: Partial<NotifyTarget>) => setKnown<NotifyTarget[]>(path, (now) => now.map((o) => (o.id === t.id ? { ...o, ...x } : o)));
    const go = async (x: Change) => {
      const { events, escalate, ...rest } = x;
      put({ ...rest, ...("events" in x && { events: events ?? [...usual] }), ...("escalate" in x && { escalate: escalate ?? undefined }) });
      const now = await saving(path, () => toDo(`Change what ${low(name)} gets`, () => appsApi.updateNotifyTarget(project.id, t.id, x)));
      // What's left out of the answer isn't set any more.
      put({ escalate: undefined, ...now });
    };
    void kept.save(() => go(to), { say, undo: () => go(was), back: () => put({ escalate: undefined, ...t }), refused: hearing() });
  };
  const next = after(t, all);
  return (
    <>
      <OneOf
        name="What it gets"
        may={may}
        value={much}
        options={muches}
        set={(m) => {
          pick(m === "some");
          if (m !== "some") change({ events: m === "usual" ? (null as unknown as NotifyEvent[]) : [...offered(t.kind)] }, gets(t, m === "all" ? "everything" : "what goes wrong", all));
        }}
      >
        {much === "some" && <News may={may} from={offered(t.kind)} on={t.events} save={(events) => (pick(true), change({ events }))} />}
      </OneOf>
      {t.kind === "email" && <OneOf name="Who gets it" hint={t.to === "author" && "Whoever started a deploy hears how it went."} may={may} value={t.to ?? "owner"} options={mailed.map(([v, text]) => [v, text] as const)} set={(to) => change({ to })} />}
      <From may={may} services={services} on={t} save={change} />
      <Toggle name="Previews too" hint="What goes wrong in a pull request's preview." may={may} on={t.previews} set={(previews) => change({ previews })} />
      {(next.length > 0 || t.escalate) && (
        <OneOf
          name="When nobody takes a problem"
          may={may}
          value={t.escalate?.to ?? ""}
          options={[["", "Nothing more"], ...next.map((x) => [x.id, `Tell ${lower(nameOf(x, all))}`] as const)]}
          set={(to) => change({ escalate: to ? { to, after_min: t.escalate?.after_min ?? 15 } : null })}
        />
      )}
      {t.escalate && <Count name="How long it waits for that" may={may} value={t.escalate.after_min} unit="minutes" least={5} most={1440} set={(n, say) => change({ escalate: { to: t.escalate!.to, after_min: n! } }, say)} />}
      {children}
      <Sent project={project} may={may} t={t} name={name} fresh={fresh} />
      {may && (
        <button type="button" className="ls-button ps-stop" onClick={remove}>
          Remove {t.kind === "email" ? "this email" : name}
        </button>
      )}
    </>
  );
}
/** One's name inside a sentence. */
const low = (name: string) => (name.startsWith("Email") ? `e${name.slice(1)}` : name);
const lower = (name: string) => (name.startsWith("Email") ? name.replace("Email to ", "") : name);
/** Every sort of news there is, and how much of each: a line per subject, its news in a menu. */
function News({ may, from, on, save }: { may: boolean; from: readonly NotifyEvent[]; on: readonly NotifyEvent[]; save: (events: NotifyEvent[]) => void }) {
  return (
    <Lines>
      {groups.map((g) => {
        const of = g.news.filter(([e]) => from.includes(e));
        const ticked = of.map(([e]) => e).filter((e) => on.includes(e));
        const says = (n: number) => (!n ? "None" : n < of.length ? `${n} of ${of.length}` : of.length === 1 ? "Yes" : "All");
        if (!of.length) return null;
        return (
          <Line key={g.name}>
            <b>{g.name}</b>
            <span className="ls-gap" />
            {may ? (
              <Several plain all label={g.name} every={`All of ${of.length}`} of={of} on={ticked} says={(now) => says(now.length)} stays={on.length === ticked.length} save={(now) => save([...on.filter((e) => !ticked.includes(e)), ...now])} />
            ) : (
              <span title={ticked.map((e) => of.find(([x]) => x === e)![1]).join(", ")}>{says(ticked.length)}</span>
            )}
          </Line>
        );
      })}
    </Lines>
  );
}

/** What one was sent lately, and a try. */
function Sent({ project, may, t, name, fresh }: { project: WorkspaceProject; may: boolean; t: NotifyTarget; name: string; /** Just added: a test is what's next. */ fresh?: boolean }) {
  const path = `${pathOf(project.id)}/${encodeURIComponent(t.id)}/deliveries`;
  const heard = useKnown<NotifyDelivery[]>(path, { every: 20_000 });
  const [more, setMore] = useState(false);
  const [busy, set] = useState("");
  const [said, say] = useState<{ ok: boolean; text: string }>();
  const list = heard.value ?? [];
  const run = async (what: string, doing: () => Promise<void>) => {
    // The button keeps the focus, so it isn't disabled.
    if (busy) return;
    set(what);
    say(undefined);
    await doing().catch((e) => say({ ok: false, text: refusalOf(e) }));
    set("");
  };
  const test = () =>
    run("test", async () => {
      const got = await toDo(`Send ${name} a test`, () => appsApi.testNotifyTarget(project.id, t.id));
      say(got.ok ? { ok: true, text: t.kind === "email" ? "The test is on its way" : "The test arrived" } : { ok: false, text: `The test didn't arrive. ${wentWrong(got)}` });
    });
  const again = (d: NotifyDelivery) =>
    run(d.id, async () => {
      const now = await toDo(`Send it to ${name} again`, () => appsApi.redeliver(project.id, t.id, d.id));
      setKnown<NotifyDelivery[]>(path, (all) => all.map((x) => (x.id === now.id ? now : x)));
    });
  return (
    <Setting
      name="What it was sent"
      hint={heard.value && !list.length ? "Nothing yet." : heard.error && !heard.value ? "This couldn't be read." : undefined}
      control={
        <>
          {heard.error && !heard.value && (
            <button type="button" className="ls-button" onClick={() => void heard.again()}>
              Try again
            </button>
          )}
          {may && (
            <button type="button" className="ls-button" autoFocus={fresh} aria-busy={busy === "test"} onClick={() => void test()}>
              {busy === "test" ? "One moment…" : "Send a test"}
            </button>
          )}
        </>
      }
    >
      {said && (
        <p className="ps-went" role="status" data-wrong={!said.ok || undefined}>
          {said.text}
        </p>
      )}
      {list.length > 0 && (
        <Lines>
          {list.slice(0, more ? undefined : 5).map((d) => (
            <Line key={d.id}>
              <b data-wide>{wordsOf(d.kind)}</b>
              {d.status === "failed" && (
                <span data-wrong data-wide title={d.error ?? undefined}>
                  {wentWrong(d)}
                </span>
              )}
              <span className="ls-gap" />
              {may && d.status !== "pending" && (
                <button type="button" className="ls-button ps-again" data-quiet data-shown={d.status === "failed" || undefined} onClick={() => void again(d)}>
                  Send again
                </button>
              )}
              <span>{d.status === "pending" ? (d.attempts ? "Trying again" : "On its way") : stamp(d.at)}</span>
            </Line>
          ))}
        </Lines>
      )}
      {list.length > 5 && !more && (
        <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
          Show all {list.length}
        </button>
      )}
    </Setting>
  );
}

/** Where to, and the one thing that takes: everything else is as most want it, and can be changed after. */
function Add({ add }: { add: (body: Parameters<typeof appsApi.addNotifyTarget>[1]) => Promise<void> }) {
  const [kind, pick] = useState<NotifyTarget["kind"]>("slack");
  const [to, mail] = useState<NotifyEmailTo>("owner");
  const [region, setRegion] = useState<"us" | "eu">("us");
  const place = placeOf(kind)!;
  return (
    <AddForm
      label="Add a place"
      leads
      under={place.under}
      save={async (said) => {
        if (kind === "email") return void (await add({ kind, to }));
        const v = said("where");
        if (!place.is!.test(v)) return place.no;
        await add(kind === "pagerduty" ? { kind, routing_key: v, region } : kind === "opsgenie" ? { kind, api_key: v, region } : { kind, url: v });
      }}
    >
      <Pick label="Where to" value={kind} options={places.map((p) => [p.kind, p.name] as const)} onChange={pick} next={() => document.querySelector<HTMLInputElement>('input[name="where"]')} />
      {kind === "email" ? (
        <Pick label="Who gets it" value={to} options={mailed.map(([v, text]) => [v, text] as const)} onChange={mail} />
      ) : (
        <Field key={byKey(kind) ? kind : "url"} name="where" says={place.example} aria-label={byKey(kind) ? place.example : `${place.name}'s address`} type={byKey(kind) ? "password" : "text"} autoFocus required wide onInput={(e) => pick(known(e.currentTarget.value.trim()) ?? kind)} />
      )}
      {byKey(kind) && (
        <Pick
          label="Where that account is"
          value={region}
          options={[
            ["us", "US account"],
            ["eu", "EU account"],
          ]}
          onChange={setRegion}
        />
      )}
    </AddForm>
  );
}

type Mail = "all" | "some" | "none";
/** Whoever looks, and the project's mail to them. It leaves out what they don't want, for them only. */
function Mine({ project, kept, targets }: { project: WorkspaceProject; kept: Of["kept"]; targets?: readonly NotifyTarget[] }) {
  const path = `${pathOf(project.id)}/me`;
  const heard = useKnown<MyNotifications>(path);
  const [some, pick] = useState(false);
  const { again } = heard;
  // Which of them reach somebody may have changed with them.
  const reach = targets?.map((t) => `${t.id}${t.to}${t.events.length}`).join();
  const first = useRef(reach);
  useEffect(() => {
    if (first.current !== undefined && reach !== first.current) void again();
    first.current = reach;
  }, [reach, again]);
  const me = heard.value;
  if (!me) return heard.error && !("status" in heard.error && [400, 404].includes(heard.error.status as number)) ? <Unread name="Email to you" again={() => void again()} /> : null;
  if (!me.targets.length) return <Setting name="Email to you" hint={me.member ? `You get none: ${project.name} doesn't mail you.` : `You get none, as you have no role in ${project.name}.`} />;
  const from = [...new Set(me.targets.flatMap((t) => t.events))];
  const how: Mail = me.none ? "none" : some || me.events.length || me.environments.length ? "some" : "all";
  const change = (to: { none?: boolean; events?: NotifyEvent[]; environments?: string[] }, say?: string) => {
    const was = me.none ? { none: true } : { events: me.events, environments: me.environments };
    const show = (x: typeof to) => setKnown<MyNotifications>(path, (m) => ({ ...m, none: !!x.none, events: x.events ?? [], environments: x.environments ?? [] }));
    const go = async (x: typeof to) => {
      show(x);
      const now = await saving(path, () => toDo("Change what's mailed to you", () => appsApi.setMyNotifications(project.id, x)));
      setKnown<MyNotifications>(path, () => now);
    };
    void kept.save(() => go(to), { say, undo: () => go(was), back: () => show(was) });
  };
  const envs = inOrder([...me.project_environments, ...me.environments]).map((e) => [e, envName(e)] as const);
  return (
    <Setting
      name="Email to you"
      hint="Only yours, at your account's address. Each mail has a link that stops them."
      control={
        <Choice<Mail>
          label="Email to you"
          value={how}
          options={[
            ["all", "All of it"],
            ["some", "Only some"],
            ["none", "None"],
          ]}
          onChange={(v) => {
            pick(v === "some");
            if (v === "none") change({ none: true }, `${project.name} doesn't mail you any more`);
            else if (v === "all" || me.none) change({}, v === "all" ? "You get all of it" : undefined);
          }}
        />
      }
    >
      {how === "some" && (
        <>
          <News
            may
            from={from}
            on={me.events.length ? me.events : from}
            save={(events) => (pick(true), change({ events: from.every((e) => events.includes(e)) ? [] : events, environments: me.environments }))}
          />
          {envs.length > 1 && (
            <Lines>
              <Line>
                <b>From</b>
                <span className="ls-gap" />
                <Several plain label="Which environments" every="Every environment" of={envs} on={me.environments} says={(on) => names(on, envs, "Every environment")} save={(environments) => (pick(true), change({ events: me.events, environments }))} />
              </Line>
            </Lines>
          )}
        </>
      )}
    </Setting>
  );
}

/** A notice from the browser itself, while roll is open behind something else (lib/home-waiting.ts). */
export function Browser() {
  const [now, set] = useState<NotificationPermission>();
  useEffect(() => set(typeof Notification === "undefined" ? undefined : Notification.permission), []);
  if (!now) return null;
  return (
    <Setting
      name="In this browser"
      hint={now === "denied" ? "This browser blocks them. You can allow them in its settings for this site." : "When something goes wrong while roll is open behind something else."}
      control={
        now === "default" ? (
          <button type="button" className="ls-button" onClick={() => void Notification.requestPermission().then(set)}>
            Turn on
          </button>
        ) : (
          <Is>{now === "granted" ? "On" : "Blocked"}</Is>
        )
      }
    />
  );
}
