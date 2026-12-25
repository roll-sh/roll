import { ChevronDown } from "lucide-react";
import { useState, type ReactNode } from "react";
import { appsApi, type LogDrain, type Service } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { useWorkspace } from "@/lib/workspace-store";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../../agents/ui/menu";
import { confirmAction } from "../../confirm-dialog";
import type { Address } from "../../resource/address";
import { Pick, Setting } from "../../resource/settings";
import { reworded } from "../../resource/doing";
import { hearing } from "../../resource/service/settings-save";
import { AddForm, Field, InPlace, Is, Toggle, Unread } from "../../resource/service/settings-parts";
import { refusalOf, stamp } from "../../resource/service/words";
import type { May } from "../may";
import { byKey, headersOf, lacks, lostOf, nameOf, ours, read, regionOf, saysOf, sent, serviceOf, sources, wayOf, ways, whyOf, within, type Read, type Way } from "./drains";
import { From, Once, Place, Several, wentWrong, type Of } from "./parts";
import { some } from "./words";
import { useShownOnce } from "../../resource/here";

type New = Parameters<typeof appsApi.addDrain>[1];
type Change = Parameters<typeof appsApi.updateDrain>[2];
/** As many as a project can have (`MAX_DRAINS`, crates/apps-control/src/drains.rs). */
const most = 5;
/** Where in a bucket they go, unless somebody says another. */
const FOLDER = "logs";

type LogsProps = Of & { address: Address; services?: readonly Service[]; rights?: May };
/** Where else a copy of the apps' logs goes. */
export function Logs({ project, may, kept, address, services: told, rights }: LogsProps) {
  const services = told ?? [];
  const path = `/v1/apps/projects/${encodeURIComponent(project.id)}/drains`;
  const { inventory, status, kinds, unread } = useWorkspace();
  const heard = useKnown<LogDrain[]>(path);
  const [picked, setOpen] = useState<{ id: string; /** It was just added. */ fresh?: boolean } | null>();
  /** Shown once: gone when somebody has it, and when the page is left. */
  const [secret, show] = useShownOnce<{ id: string; value: string }>("its secret");
  const all = heard.value;
  if (!all) return heard.error ? <Unread name="Where a copy goes" again={() => void heard.again()} /> : <Setting name="Where a copy goes" />;
  // One that stopped says why without being asked, until somebody opens or closes one.
  const open = picked === undefined ? all.find((d) => d.stopped) : picked;
  const apps = new Map(services.map((s) => [s.id, s.name]));
  const search = (ref: string) => inventory.get(`search:${ref}`)?.name;
  const called = (d: LogDrain, among = all) => nameOf(d, among, search);
  const add = async (body: New, name?: string) => {
    const { secret, ...d } = await saving(path, () => toDo("Send a copy of the logs", () => appsApi.addDrain(project.id, body))).catch((e) => {
      throw new Error((e instanceof Error ? e.message : String(e)).replace(/^url: /, "roll can't send there: "));
    });
    setKnown<LogDrain[]>(path, (was) => [...was, d]);
    setOpen({ id: d.id, fresh: true });
    // Only an address of somebody's own checks who sent it.
    if (secret && !ours(d) && !serviceOf(d.host) && (d.format === "ndjson" || d.format === "otlp")) show({ id: d.id, value: secret }, { name: `The copy to ${name ?? called(d, [])}`, unseen: "its secret", end: () => gone(d) });
    kept.keep(`${name ?? called(d, [])} gets what apps write`, () => void kept.save(() => gone(d), { say: "Undone" }));
  };
  const gone = async (d: LogDrain) => {
    await saving(path, () => toDo(`Stop sending logs to ${within(called(d))}`, () => appsApi.removeDrain(project.id, d.id)));
    setKnown<LogDrain[]>(path, (was) => was.filter((x) => x.id !== d.id));
    show((s) => (s?.id === d.id ? undefined : s));
  };
  const remove = async (d: LogDrain) => {
    const name = within(called(d));
    const again = d.stopped ? " If it comes back to this project, nothing goes to it." : ours(d) ? "" : d.headers.length ? " To send to it again you need its address and key, roll never shows them." : " To send to it again you need its address, roll never shows it.";
    if (await confirmAction(d.stopped === "gone" ? `Stop sending to ${name} for good? It isn't there any more, so nothing is lost.` : `Stop sending to ${name}${d.stopped ? " for good" : ""}? What arrived stays there.${again}`, { action: "Stop", danger: true })) void kept.save(() => gone(d), { say: `Nothing goes to ${name} any more` });
  };
  /** One that stopped goes into another of the project's, with everything it was set to. */
  const instead = (d: LogDrain, to: Near) => {
    let said = `It goes to ${to.name} from now on`;
    return kept.save(
      async () => {
        const now = await saving(path, () => toDo(`Send the logs to ${to.name}`, () => appsApi.moveDrain(project.id, d.id, to.kind === "search" ? { search: to.ref } : { bucket: to.ref }))).catch(async (e) => {
          const { status } = e as { status?: number };
          if (status === 503) throw reworded(e, "roll couldn't ask whether it's still stopped, so nothing changed.");
          // It came back by itself, or somebody else was quicker.
          const it = status === 409 ? (await appsApi.drains(project.id).catch(() => [])).find((x) => x.id === d.id) : undefined;
          if (!it || it.stopped) throw e;
          said = `It goes to ${within(called(it, []))} already, so nothing changed`;
          return it;
        });
        setKnown<LogDrain[]>(path, (was) => was.map((x) => (x.id === d.id ? now : x)));
        setOpen({ id: d.id, fresh: true });
      },
      { say: () => said },
    );
  };
  // Neither knows whose it is yet, so the server only takes those of a project that's nobody's own.
  const near = project.owner ? [] : project.resources.flatMap(({ kind, ref, home }) => {
    const it = home === "elsewhere" ? undefined : inventory.get(`${kind}:${ref}`);
    // OpenSearch has no key that can only add.
    return it && (kind === "bucket" || (kind === "search" && !it.sub.startsWith("OpenSearch"))) ? [{ kind, ref, name: it.name }] : [];
  });
  /** What's sent there is written there, so whoever sends it needs to be allowed that. */
  const fits = near.filter((n) => rights?.on(`${n.kind}:${n.ref}`, "write") ?? true);
  const writes = rights?.arranges ?? may;
  const full = all.length >= most;
  /** Where the same as one that stopped was sent can go: null until that's known, and where there's only what they may not write to. */
  const others = (d: LogDrain): Near[] | null => {
    const kind = d.format === "search" ? "search" : "bucket";
    const at = (n: Near) => n.kind === kind && n.ref !== d.cluster;
    const it = fits.filter(at);
    return it.length || (!near.some(at) && status === "ready" && kinds.has(kind) && !unread?.has(kind)) ? it : null;
  };
  return (
    <Setting name="Where a copy goes" hint={all.length ? "What can't be delivered after three tries is dropped." : "The logs are only in roll."}>
      {all.length > 0 && (
        <div className="ps-places">
          {all.map((d) => (
            <Place key={d.id} name={called(d)} says={secret?.id === d.id ? "Its secret is only shown now" : saysOf(d, apps)} open={open?.id === d.id} toggle={() => setOpen(open?.id === d.id ? null : { id: d.id })}>
              {d.stopped ? (
                <Stopped why={whyOf(d, d.stopped, search)} d={d} lost={d.services.length > 0 && !d.services.some((id) => apps.has(id))} others={may && writes && told && !project.owner ? others(d) : null} send={(to) => instead(d, to)} remove={writes ? () => void remove(d) : undefined} />
              ) : (
                <Goes project={project} may={may} writes={writes} kept={kept} address={address} path={path} d={d} name={called(d)} services={services} fresh={picked?.fresh} remove={() => void remove(d)}>
                  {secret?.id === d.id && (
                    <Once value={secret.value} done={() => show(undefined)}>
                      <b>Its secret.</b> What it's sent is signed with it.
                    </Once>
                  )}
                </Goes>
              )}
            </Place>
          ))}
        </div>
      )}
      {may && (!full ? <Add near={fits} leads={writes} add={add} /> : <p className="ps-full">A project can have {most}.</p>)}
    </Setting>
  );
}

type StoppedProps = { why: string; d: LogDrain; /** Every app it was for is deleted: the same again would be every app's. */ lost: boolean; others: readonly Near[] | null; send: (to: Near) => Promise<void>; remove?: () => void };
/** One that's sent nothing: a test and what it's sent would say no more than why. */
function Stopped({ why, d, lost, others, send, remove }: StoppedProps) {
  const [busy, set] = useState(false);
  const what = d.format === "search" ? "search" : "bucket";
  const go = async (to: Near) => {
    // The button keeps the focus, so it isn't disabled.
    if (busy) return;
    set(true);
    await send(to);
    set(false);
  };
  return (
    <>
      <Setting name="Stopped" hint={`${why} Nothing is sent to it.${d.stopped === "gone" ? "" : " If it comes back to this project, sending goes on by itself, without what was written in between."}`} />
      {others &&
        (lost ? (
          <Setting name="Send it somewhere else" hint="Every app it was for is deleted. Stop it for good, and send a new copy." />
        ) : !others.length ? (
          <Setting name="Send it somewhere else" hint={`Add another ${what} to this project, and it can go there.`} />
        ) : (
          <Setting
            name="Send it somewhere else"
            hint="With the same settings. What arrived so far stays where it is."
            control={
              others.length === 1 ? (
                <button type="button" className="ls-button" aria-busy={busy} onClick={() => void go(others[0])}>
                  {busy ? "One moment…" : `Send it to ${others[0].name}`}
                </button>
              ) : (
                <Menu>
                  <MenuTrigger className="ls-pick">
                    {busy ? "One moment…" : `Pick a ${what}`}
                    <ChevronDown />
                  </MenuTrigger>
                  <MenuPopup align="end">
                    {others.map((n) => (
                      <MenuItem key={n.ref} onClick={() => void go(n)}>
                        {n.name}
                      </MenuItem>
                    ))}
                  </MenuPopup>
                </Menu>
              )
            }
          />
        ))}
      {remove && (
        <button type="button" className="ls-button ps-stop" onClick={remove}>
          Stop for good
        </button>
      )}
    </>
  );
}

type GoesProps = Of & { writes: boolean; address: Address; path: string; d: LogDrain; name: string; services: readonly Service[]; fresh?: boolean; remove: () => void; /** What stands above its test. */ children: ReactNode };
/** One of them: what it's sent, whether that arrives, and how to stop it. */
function Goes({ project, may, writes, kept, address, path, d, name, services, fresh, remove, children }: GoesProps) {
  const { inventory } = useWorkspace();
  const [asks, ask] = useState<boolean>();
  const put = (x: Partial<LogDrain>) => setKnown<LogDrain[]>(path, (now) => now.map((o) => (o.id === d.id ? { ...o, ...x } : o)));
  const send = (x: Change) => saving(path, () => toDo(`Change what ${within(name)} is sent`, () => appsApi.updateDrain(project.id, d.id, x))).then(put);
  /** One that's deleted is refused, and it can't have sent anything since. */
  const there = (x: Change): Change => (x.services ? { ...x, services: x.services.filter((id) => services.some((s) => s.id === id)) } : x);
  const change = (to: Change) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, d[k as keyof LogDrain] ?? false])) as Change;
    const go = (x: Change) => (put(x as Partial<LogDrain>), send(there(x)));
    void kept.save(() => go(to), { undo: () => go(was), back: () => put(was as Partial<LogDrain>), refused: hearing() });
  };
  const way = d.format === "search" ? undefined : d.format;
  const keyed = way && !!(way === "s3" || byKey(d.host, way));
  const added = `Added ${stamp(d.created_at)}.`;
  return (
    <>
      {way ? (
        <Setting name="Address" hint={`${wayOf[way]} ${added}`} control={<Is code>{d.host}</Is>} />
      ) : (
        <Setting
          name="In the search"
          hint={d.stream ? `Each line is a document in ${d.stream}${d.retention_days ? `, kept for ${some(d.retention_days, "day")}` : ""}. ${added}` : added}
          control={
            d.cluster && inventory.has(`search:${d.cluster}`) ? (
              <button type="button" className="ls-button" onClick={() => address.open(`search:${d.cluster}`)}>
                Open {name}
              </button>
            ) : (
              <Is>{name}</Is>
            )
          }
        />
      )}
      <Setting
        name="What's sent"
        control={may ? <Several all stays label="What's sent" every="Everything" of={sources} on={d.sources} says={sent} save={(sources) => change({ sources })} /> : <Is>{sent(d.sources)}</Is>}
      />
      <From may={may} services={services} on={d} save={change} />
      <Toggle name="Previews too" hint="What a pull request's preview writes." may={may} on={d.previews} set={(previews) => change({ previews })} />
      {!way && <Toggle name="How busy the apps are" hint="Requests, response times, CPU and memory, every minute." may={may} on={!!d.metrics} set={(metrics) => change({ metrics })} />}
      {way && way !== "syslog" && !ours(d) && (may || d.headers.length > 0) && (
        <Setting
          name={keyed ? "Its key" : "Headers"}
          hint={d.headers.length ? `Never shown again${may && !keyed ? ", and only replaced together" : ""}.` : "It's sent none of its own."}
          control={
            !asks && (
              <>
                {!keyed && d.headers.length > 0 && <Is code>{d.headers.join(", ")}</Is>}
                {may && (
                  <button type="button" className="ls-button" autoFocus={asks === false} onClick={() => ask(true)}>
                    {d.headers.length ? "Replace" : "Add"}
                  </button>
                )}
              </>
            )
          }
        >
          {asks && (
            <InPlace
              verb={d.headers.length ? "Replace" : "Add"}
              close={() => ask(false)}
              save={async (said) => {
                const headers = headersOf(said, d.host, way);
                if (typeof headers === "string") return headers;
                if (!Object.keys(headers).length) return "It needs at least one header";
                await send({ headers });
                kept.keep(keyed ? "It has the new key" : "It has the new headers");
              }}
            >
              <Keys host={d.host} way={way} first />
            </InPlace>
          )}
        </Setting>
      )}
      {children}
      {writes ? <Try name={within(name)} lost={d.dropped && lostOf(d.dropped)} fresh={fresh} run={() => appsApi.testDrain(project.id, d.id)} /> : d.dropped && <Setting name="Does it arrive?" hint={lostOf(d.dropped)} />}
      {writes && (
        <button type="button" className="ls-button ps-stop" onClick={remove}>
          Stop sending to {ours(d) && way ? "it" : within(name)}
        </button>
      )}
    </>
  );
}

/** A line sent now, and what came of it. */
function Try({ name, lost, fresh, run }: { name: string; /** What it never got. */ lost?: string; /** Just added: a test is what's next. */ fresh?: boolean; run: () => ReturnType<typeof appsApi.testDrain> }) {
  const [busy, set] = useState(false);
  const [said, say] = useState<{ ok: boolean; text: string }>();
  const test = async () => {
    // The button keeps the focus, so it isn't disabled.
    if (busy) return;
    set(true);
    say(undefined);
    const got = await toDo(`Send ${name} a test`, run).catch((e) => ({ ok: false, code: null, error: refusalOf(e) }));
    say(got.ok ? { ok: true, text: "The test arrived" } : { ok: false, text: `The test didn't arrive. ${wentWrong(got)}` });
    set(false);
  };
  return (
    <Setting
      name="Does it arrive?"
      hint={lost ?? (!said && "Sends one line now.")}
      control={
        <button type="button" className="ls-button" autoFocus={fresh} aria-busy={busy} onClick={() => void test()}>
          {busy ? "One moment…" : "Send a test"}
        </button>
      }
    >
      {said && (
        <p className="ps-went" role="status" data-wrong={!said.ok || undefined}>
          {said.text}
        </p>
      )}
    </Setting>
  );
}

/** What signs in with it. Whose address is known asks for its key, and knows where that goes. */
function Keys({ host, way, first }: { host: string; way: Way; first?: boolean }) {
  const [writes, write] = useState(false);
  if (way === "syslog") return null;
  if (way === "s3")
    return (
      <div className="ps-keys">
        <Field name="id" says="Access key ID" autoFocus={first} required />
        <Field name="secret" says="Secret access key" type="password" required />
        {!regionOf(host) && <Field name="region" says="Its region, if it has one" />}
      </div>
    );
  const service = byKey(host, way);
  if (!service || writes) return <textarea name="headers" rows={2} autoFocus={first || writes} aria-label="Headers, one a line" placeholder={"Headers it wants, one a line\nAuthorization: Bearer …"} autoComplete="off" spellCheck={false} />;
  return (
    <div className="ps-keys">
      <Field name="key" says={`${service.name}'s key`} type="password" autoFocus={first} required wide />
      <button type="button" className="ls-button" data-quiet onClick={() => write(true)}>
        Write the headers
      </button>
    </div>
  );
}

type Near = { kind: string; ref: string; name: string };
/** Where to, and what that takes: everything else is as most want it, and can be changed after. */
function Add({ near, leads, add }: { near: readonly Near[]; leads: boolean; add: (body: New, name?: string) => Promise<void> }) {
  return (
    <AddForm
      label="Send a copy somewhere"
      leads={leads}
      save={async (said) => {
        const at = near.find((n) => `${n.kind}:${n.ref}` === said("to"));
        if (at) return add(at.kind === "search" ? { search: at.ref } : { bucket: at.ref, prefix: said("folder") }, at.name);
        const it = read(said("url"));
        if (!it) return "That isn't an address. It's one such as https://logs.example.com/v1/logs";
        const way = said("way") as Way;
        const wrong = lacks(it, way);
        if (wrong) return wrong;
        const headers = headersOf(said, it.host, way);
        if (typeof headers === "string") return headers;
        await add({ url: it.url, ...(way !== "ndjson" && { format: way }), ...(Object.keys(headers).length && { headers }) });
      }}
    >
      <Where near={near} />
    </AddForm>
  );
}
/** What's in that form, for as long as it's open. */
function Where({ near }: { near: readonly Near[] }) {
  const [to, pick] = useState("");
  const [it, typed] = useState<Read>();
  const [as, sendAs] = useState<Way>();
  const service = it && serviceOf(it.host);
  // A syslog address can't be anything else, and nothing else can be one. A service that takes one way gets that.
  const fixed = it?.way === "syslog" || !!service?.only;
  const way = fixed ? it!.way : (as ?? it?.way ?? "ndjson");
  const under = to.startsWith("search:")
    ? "Each line is a document there, kept for 30 days."
    : to
      ? wayOf.s3
      : !it
        ? "The address your log service gives you, or a syslog server's name and port."
        : (byKey(it.host, way)?.under ?? (way === "syslog" || way === "s3" ? wayOf[way] : service?.unsure ? `${service.name} doesn't say that it takes logs the way roll sends them. After a test, look there whether it can be read.` : service ? undefined : "What's sent is signed. The secret is shown once it's added."));
  return (
    <>
      <input type="hidden" name="to" value={to} />
      <input type="hidden" name="way" value={way} />
      {near.length > 0 && <Pick label="Where to" value={to} options={[["", "An address"], ...near.map((n) => [`${n.kind}:${n.ref}`, `${n.name}, ${n.kind === "search" ? "the search" : "the bucket"}`] as const)]} onChange={pick} />}
      {to.startsWith("bucket:") && <Field name="folder" says="In which folder" defaultValue={FOLDER} pattern="[\w.\/\-]*" title="Letters, numbers, - _ . and /" />}
      {!to && (
        <>
          <Field name="url" says="https://…" aria-label="The address" inputMode="url" autoFocus required wide onInput={(e) => typed(read(e.currentTarget.value))} />
          {it && !fixed && <Pick label="How it's sent" value={way} options={ways} onChange={sendAs} />}
          {it && <Keys key={`${byKey(it.host, way)?.name}${way}`} host={it.host} way={way} />}
        </>
      )}
      {!to && it?.moved && <small className="ps-under">{`That's where you read them. They go to ${it.host}, where ${it.moved} takes logs.`}</small>}
      {under && <small className="ps-under">{under}</small>}
    </>
  );
}
