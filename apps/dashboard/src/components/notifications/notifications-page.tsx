import { CircleAlert, CircleCheck } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { saving, setKnown, useKnown } from "@/lib/known";
import { notificationsApi as api, notificationsPath, type Delivery, type EmailTo, type Follows, type NewPlace, type NotificationsView, type NotifyOwner, type NotifyPlace, type PlaceKind, type Topic } from "@/lib/notifications-api";
import { useFollowScope } from "@/lib/org-scope";
import { managesOrg, type Org } from "@/lib/orgs-api";
import { useProblems } from "@/lib/problems";
import { toDo } from "@/lib/reauth";
import { ApiError } from "@/lib/roll-api";
import { useSigninHref } from "@/lib/signin-href";
import { confirmAction } from "../confirm-dialog";
import { LoadFailed } from "../loading";
import { Portrait } from "../repo/avatar";
import { useShownOnce } from "../resource/here";
import { hearing } from "../resource/service/settings-save";
import { AddForm, Field, OneOf, Text, Toggle } from "../resource/service/settings-parts";
import { refusalOf, stamp } from "../resource/service/words";
import { KeptNote, Line, Lines, Pick, Setting, useKept } from "../resource/settings";
import { Connecting, EmptyPanel } from "../ui";
import { byKey, known, placeOf, places } from "../workspace/settings/news";
import { Browser } from "../workspace/settings/notifications";
import { Once, Place, Several, wentWrong } from "../workspace/settings/parts";
import "../workspace/settings/settings.css";
import "./notifications.css";

/**
 * An account's notifications (docs/notifications.md): what's wrong now, and where that's told. An
 * org's at `/dashboard/orgs/<org>/notifications`, the signed-in person's own at
 * `/dashboard/settings/notifications`. An org's members read it and turn their own email off; its
 * owners and admins say where it goes. What happens in a project's apps has places of its own,
 * in the project's settings.
 */
export function NotificationsPage({ owner }: { owner: NotifyOwner }) {
  const session = useSession();
  const signin = useSigninHref();
  const signedOut = owner === "me" && (session.status === "anonymous" || session.status === "offline");
  const wait = owner === "me" && session.status !== "signed_in";
  const heard = useKnown<NotificationsView>(wait ? null : notificationsPath(owner), { every: 30_000 });
  const org = useKnown<Org>(owner === "me" ? null : `/v1/orgs/${encodeURIComponent(owner.org)}`);
  useFollowScope(owner === "me" ? (wait ? null : "me") : (org.value?.id ?? null));
  const face = owner === "me" ? null : <Portrait name={org.value?.name ?? owner.org} size={36} org />;
  const head = { face, lead: owner === "me" ? "What goes wrong in your own account, told where you want it." : `What goes wrong in ${org.value?.display_name || owner.org}, told where you want it.` };
  if (signedOut)
    return (
      <Frame {...head}>
        <EmptyPanel>
          <Link href={signin} className="text-accent hover:underline">
            Sign in
          </Link>{" "}
          to see your notifications.
        </EmptyPanel>
      </Frame>
    );
  const error = heard.error ?? org.error;
  if (!heard.value || (owner !== "me" && !org.value)) {
    const missing = error instanceof ApiError && error.status === 404;
    return (
      <Frame {...head}>
        {error ? (
          <LoadFailed what="Notifications" error={missing ? "roll couldn't find this org. It may be gone, or you're not in it any more." : refusalOf(error)} onRetry={() => (void heard.again(), void org.again())} />
        ) : (
          <Connecting label="Loading notifications…" />
        )}
      </Frame>
    );
  }
  return (
    <Frame {...head}>
      <Ready owner={owner} view={heard.value} may={owner === "me" || managesOrg(org.value!.role)} />
    </Frame>
  );
}

function Frame({ face, lead, children }: { face: ReactNode; lead: string; children: ReactNode }) {
  return (
    <div className="nt" data-agents>
      <header className="flex items-center gap-3">
        {face}
        <div className="min-w-0">
          <h1 className="text-[22px] leading-[1.3] font-semibold tracking-[-0.035em]">Notifications</h1>
          <p className="mt-1 text-[13.5px] text-muted">{lead}</p>
        </div>
      </header>
      {children}
    </div>
  );
}

type Kept = ReturnType<typeof useKept>;
type Of = { owner: NotifyOwner; view: NotificationsView; may: boolean; kept: Kept };

function Ready({ owner, view, may }: Omit<Of, "kept">) {
  const kept = useKept();
  const path = notificationsPath(owner);
  const email = (on: boolean) => {
    const put = (my_email: boolean) => setKnown<NotificationsView>(path, (v) => ({ ...v, my_email }));
    const go = async (now: boolean) => {
      put(now);
      await saving(path, () => toDo("Change what's mailed to you", () => api.myEmail(owner, now)));
    };
    void kept.save(() => go(on), { say: on ? "You get email again" : "roll doesn't email you about this any more", undo: () => go(!on), back: () => put(!on) });
  };
  return (
    <>
      <Wrong view={view} may={may} />
      <section aria-label="Where it goes">
        <h2>Where it goes</h2>
        <Places owner={owner} view={view} may={may} kept={kept} />
      </section>
      <section aria-label="Only for you">
        <h2>Only for you</h2>
        {view.mail && view.my_email !== null && <Toggle name="Email to you" hint={owner === "me" ? "At your account's address." : "At your account's address. Nobody else's changes."} may on={view.my_email} set={email} />}
        <Browser />
      </section>
      <p className="mt-10 text-[13px] text-muted">What happens in a project's apps, like a failed deploy, is told where that project's own settings say.</p>
      <KeptNote kept={kept} />
    </>
  );
}

/** What's wrong now, and what was lately. Only who can end a problem is sent to it. */
function Wrong({ view, may }: { view: NotificationsView; may: boolean }) {
  const [more, setMore] = useState(false);
  const mine = useProblems().value;
  const open = view.problems.filter((p) => p.closed_at === null);
  const over = view.problems.filter((p) => p.closed_at !== null);
  return (
    <section aria-label="What's wrong now">
      <h2>What's wrong now</h2>
      {open.map((p) => (
        <div key={p.id} className="nt-problem" data-critical={p.severity === "critical" || undefined}>
          <CircleAlert aria-hidden />
          <div>
            <strong>{p.title}</strong>
            <p>{p.text}</p>
            <small>Since {stamp(p.opened_at)}</small>
          </div>
          {(may || mine?.some((m) => m.id === p.id)) && (
            <Link href={p.path} className="ls-button">
              Fix it
            </Link>
          )}
        </div>
      ))}
      {!open.length && (
        <p className="nt-fine">
          <CircleCheck aria-hidden /> Nothing is wrong.
        </p>
      )}
      {over.length > 0 && (
        <Lines>
          {over.slice(0, more ? undefined : 3).map((p) => (
            <Line key={p.id}>
              <span data-wide title={p.title}>
                {p.title}
              </span>
              <span className="ls-gap" />
              <span>Solved {stamp(p.closed_at!)}</span>
            </Line>
          ))}
        </Lines>
      )}
      {over.length > 3 && !more && (
        <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
          Show all {over.length}
        </button>
      )}
    </section>
  );
}

const MAILED: readonly (readonly [EmailTo, string])[] = [
  ["involved", "Whoever it's about"],
  ["admins", "Admins and owners"],
  ["members", "Everybody in the org"],
];

/** Two of the same tell each other apart by their name, or by when they were added. */
function nameOf(p: NotifyPlace, all: readonly NotifyPlace[]): string {
  const kind = placeOf(p.kind)?.name ?? p.kind;
  if (p.name) return p.kind === "webhook" ? p.name : `${kind}, ${p.name}`;
  const name = p.kind === "webhook" ? p.host : kind;
  return all.some((x) => x.id !== p.id && !x.name && x.kind === p.kind && x.host === p.host) ? `${name}, added ${stamp(p.created_at)}` : name;
}

const sent = (d: Delivery) => (d.over ? `Solved: ${d.title}` : d.title);

/** What one gets and whether the last of it arrived, on its row. */
function gets(p: NotifyPlace, topics: readonly Topic[]): ReactNode {
  if (p.last?.status === "failed") return <span data-failing>The last message didn't arrive. {wentWrong(p.last)}</span>;
  const what = p.follows === "usual" ? "What goes wrong" : p.follows === "all" ? "Everything" : p.follows.length === 1 ? (topics.find((t) => t.id === p.follows[0])?.name ?? "One kind of news") : `${p.follows.length} kinds of news`;
  return p.kind === "email" && p.to && p.to !== "involved" ? `${what}, to ${MAILED.find(([v]) => v === p.to)![1].toLowerCase()}` : what;
}

function Places({ owner, view, may, kept }: Of) {
  const path = notificationsPath(owner);
  const [open, setOpen] = useState<{ id: string; /** It was just added. */ fresh?: boolean }>();
  /** Shown once: gone when somebody has it, and when the page is left. */
  const [secret, show] = useShownOnce<{ id: string; value: string }>("its secret");
  const all = view.places;
  const set = (change: (was: NotifyPlace[]) => NotifyPlace[]) => setKnown<NotificationsView>(path, (v) => ({ ...v, places: change(v.places) }));
  const add = async (body: NewPlace) => {
    const { secret: value, ...p } = await saving(path, () => toDo(`Add ${placeOf(body.kind)!.name}`, () => api.add(owner, body)));
    set((was) => [...was, p]);
    return { p, value };
  };
  const gone = async (p: NotifyPlace) => {
    await saving(path, () => toDo(`Remove ${nameOf(p, all)}`, () => api.remove(owner, p.id)));
    set((was) => was.filter((x) => x.id !== p.id));
    show((s) => (s?.id === p.id ? undefined : s));
  };
  const remove = async (p: NotifyPlace) => {
    const name = nameOf(p, all);
    // Only where it goes is lost with it: an email can be said again.
    if (p.kind !== "email" && !(await confirmAction(`Remove ${name}? To add it again you need its ${byKey(p.kind) ? "key" : "address"}, roll never shows it.`, { action: "Remove", danger: true }))) return;
    void kept.save(() => gone(p), { say: `${name} gets nothing any more`, undo: p.kind === "email" ? async () => void (await add({ kind: "email", name: p.name, follows: p.follows, to: p.to })) : undefined });
  };
  return (
    <>
      {all.length > 0 ? (
        <div className="ps-places">
          {all.map((p) => (
            <Place key={p.id} name={nameOf(p, all)} says={secret?.id === p.id ? "Its secret is only shown now" : gets(p, view.topics)} open={open?.id === p.id} toggle={() => setOpen(open?.id === p.id ? undefined : { id: p.id })}>
              <Told owner={owner} view={view} may={may} kept={kept} p={p} name={nameOf(p, all)} fresh={open?.fresh} remove={() => void remove(p)}>
                {secret?.id === p.id && (
                  <Once value={secret.value} done={() => show(undefined)}>
                    <b>Its secret.</b> Each message is signed with it.
                  </Once>
                )}
              </Told>
            </Place>
          ))}
        </div>
      ) : (
        <Setting hint="Nobody is told when something goes wrong." />
      )}
      {may && all.length < 20 && (
        <Add
          mail={view.mail && !all.some((p) => p.kind === "email" && owner === "me")}
          org={owner !== "me"}
          add={async (body) => {
            const { p, value } = await add(body);
            setOpen({ id: p.id, fresh: true });
            if (value) show({ id: p.id, value }, { name: nameOf(p, all), unseen: "its secret", end: () => gone(p) });
            kept.keep(`${nameOf(p, all)} gets what goes wrong`, () => void kept.save(() => gone(p), { say: "Undone" }));
          }}
        />
      )}
    </>
  );
}

type Much = "usual" | "all" | "some";
const MUCHES: readonly (readonly [Much, string])[] = [
  ["usual", "What goes wrong"],
  ["all", "Everything"],
  ["some", "Only some"],
];

type ToldProps = Of & { p: NotifyPlace; name: string; fresh?: boolean; remove: () => void; /** What stands above its test. */ children: ReactNode };
/** What's set for one, and what it was sent. */
function Told({ owner, view, may, kept, p, name, fresh, remove, children }: ToldProps) {
  const path = notificationsPath(owner);
  const { topics } = view;
  const [some, pick] = useState(false);
  const picked = Array.isArray(p.follows) ? p.follows : topics.filter((t) => p.follows === "all" || t.usual).map((t) => t.id);
  const much: Much = some || Array.isArray(p.follows) ? "some" : (p.follows as Much);
  const change = (to: Partial<Pick<NotifyPlace, "name" | "follows" | "to">>, say?: string) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, p[k as keyof typeof to]])) as typeof to;
    const put = (x: Partial<NotifyPlace>) => setKnown<NotificationsView>(path, (v) => ({ ...v, places: v.places.map((o) => (o.id === p.id ? { ...o, ...x } : o)) }));
    const go = async (x: typeof to) => {
      put(x);
      put(await saving(path, () => toDo(`Change what ${name} gets`, () => api.change(owner, p.id, x))));
    };
    void kept.save(() => go(to), { say, undo: () => go(was), back: () => put(was), refused: hearing() });
  };
  return (
    <>
      <OneOf
        name="What it gets"
        may={may}
        value={much}
        options={MUCHES}
        set={(m) => {
          pick(m === "some");
          if (m !== "some") change({ follows: m }, `${name} gets ${m === "all" ? "everything" : "what goes wrong"}`);
        }}
      >
        {much === "some" && <Topics may={may} topics={topics} on={picked} save={(follows) => (pick(true), change({ follows }))} />}
      </OneOf>
      {p.kind === "email" && owner !== "me" && <OneOf name="Who gets it" hint={(p.to ?? "involved") === "involved" && "Whoever connected the account that stopped, say. The owners and admins when that's nobody here, or when it stops everybody."} may={may} value={p.to ?? "involved"} options={MAILED} set={(to) => change({ to })} />}
      {p.kind !== "email" && <Text name="Its name" hint="The channel's, say." may={may} value={p.name} none="None" words save={(v) => change({ name: v ?? "" })} />}
      {children}
      <Sent owner={owner} may={may} p={p} name={name} fresh={fresh} />
      {may && (
        <button type="button" className="ls-button ps-stop" onClick={remove}>
          Remove {p.kind === "email" ? "this email" : name}
        </button>
      )}
    </>
  );
}

/** Every kind of news there is, by what it's about. */
function Topics({ may, topics, on, save }: { may: boolean; topics: readonly Topic[]; on: readonly string[]; save: (follows: Follows) => void }) {
  return (
    <Lines>
      {[...new Set(topics.map((t) => t.group))].map((group) => {
        const of = topics.filter((t) => t.group === group).map((t) => [t.id, t.name] as const);
        const ticked = of.map(([id]) => id).filter((id) => on.includes(id));
        const says = (n: number) => (!n ? "None" : n < of.length ? `${n} of ${of.length}` : "All");
        return (
          <Line key={group}>
            <b>{group}</b>
            <span className="ls-gap" />
            {may ? (
              <Several plain all label={group} every={`All of ${of.length}`} of={of} on={ticked} says={(now) => says(now.length)} stays={on.length === ticked.length} save={(now) => save([...on.filter((id) => !ticked.includes(id)), ...now])} />
            ) : (
              <span title={of.filter(([id]) => ticked.includes(id)).map(([, name]) => name).join(", ")}>{says(ticked.length)}</span>
            )}
          </Line>
        );
      })}
    </Lines>
  );
}

/** What one was sent lately, and a try. */
function Sent({ owner, may, p, name, fresh }: { owner: NotifyOwner; may: boolean; p: NotifyPlace; name: string; fresh?: boolean }) {
  const heard = useKnown<Delivery[]>(api.deliveriesPath(owner, p.id), { every: 20_000 });
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [said, say] = useState<{ ok: boolean; text: string }>();
  const list = heard.value ?? [];
  const test = async () => {
    // The button keeps the focus, so it isn't disabled.
    if (busy) return;
    setBusy(true);
    say(undefined);
    try {
      const got = await toDo(`Send ${name} a test`, () => api.test(owner, p.id));
      say(got.ok ? { ok: true, text: p.kind === "email" ? "The test is on its way to you" : "The test arrived" } : { ok: false, text: `The test didn't arrive. ${wentWrong(got)}` });
    } catch (e) {
      say({ ok: false, text: refusalOf(e) });
    }
    setBusy(false);
  };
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
            <button type="button" className="ls-button" autoFocus={fresh} aria-busy={busy} onClick={() => void test()}>
              {busy ? "One moment…" : "Send a test"}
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
              <b data-wide title={sent(d)}>
                {sent(d)}
              </b>
              {d.status === "failed" && (
                <span data-wrong data-wide title={d.error ?? undefined}>
                  {wentWrong(d)}
                </span>
              )}
              <span className="ls-gap" />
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
function Add({ mail, org, add }: { mail: boolean; org: boolean; add: (body: NewPlace) => Promise<void> }) {
  const offered = places.filter((p) => p.kind !== "email" || mail);
  const [kind, pick] = useState<PlaceKind>("slack");
  const [to, setTo] = useState<EmailTo>("involved");
  const [region, setRegion] = useState<"us" | "eu">("us");
  useEffect(() => {
    if (kind === "email" && !mail) pick("slack");
  }, [kind, mail]);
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
        const name = said("name");
        await add({ kind, ...(name && { name }), ...(byKey(kind) ? { key: v, region } : { url: v }) });
      }}
    >
      <Pick label="Where to" value={kind} options={offered.map((p) => [p.kind as PlaceKind, p.name] as const)} onChange={pick} next={() => document.querySelector<HTMLInputElement>('input[name="where"]')} />
      {kind === "email" ? (
        org && <Pick label="Who gets it" value={to} options={MAILED} onChange={setTo} />
      ) : (
        <>
          <Field key={byKey(kind) ? kind : "url"} name="where" says={place.example} aria-label={byKey(kind) ? place.example : `${place.name}'s address`} type={byKey(kind) ? "password" : "text"} autoFocus required wide onInput={(e) => pick((known(e.currentTarget.value.trim()) as PlaceKind | undefined) ?? kind)} />
          <Field name="name" says="Name, like #ops (optional)" maxLength={60} />
        </>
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
