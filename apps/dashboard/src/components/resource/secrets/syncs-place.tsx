import { useDeferredValue, useState, type ReactNode } from "react";
import { Plus, Search, X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { Sync, SyncKind } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { CopyText, Fact, Fold, Typed, Unread } from "../values";
import { idOf, pathOf, read, useApi, useFolders, versionOf, type Sent } from "./data";
import { Empty } from "./empty";
import { Once } from "./let-in";
import { Firsts, Title } from "./line";
import { Row } from "./machines";
import { MarkOf } from "./marks";
import type { Room } from "./several";
import { Trusts } from "./sync-trust";
import { Sending } from "./sync-form";
import { asksOf, calledThere, changedSince, findKind, goesTo, groupOf, groups, keysOf, kindName, markOf, sent, stateOf, theirs, what, type State } from "./syncs";
import { useWho } from "./who";
import { WhyOff } from "./why-off";
import { Raw } from "./raw";
import { first, listed, many, when } from "./words";
import { useWrite } from "./write";
import { GoneWith, useShownOnce } from "../here";

/** What's sent elsewhere, and whether it's there. */
export function Syncs({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const path = `${pathOf(project.id)}/syncs`;
  // While one is on its way its row follows; otherwise there's nothing to see that often.
  const [soon, setSoon] = useState(false);
  const all = useKnown<Sent>(path, { every: soon ? 2_000 : 30_000, read: () => read(path) });
  const { syncs = [], kinds = [] } = all.value ?? {};
  const api = useApi(project.id);
  const moving = syncs.some((s) => !s.paused_at && (s.queued || s.status === "pending"));
  if (moving !== soon) setSoon(moving);
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query);
  const [secret, setSecret] = useShownOnce<{ id: string; is: string }>("its signing secret");
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const state = (s: Sync) => stateOf(s, kinds);
  // Where one stood when it was first seen: one that's put right doesn't jump away from under the hand.
  const [stood] = useState(() => new Map<string, number>());
  const rank = (s: Sync) => {
    if (!stood.has(s.id)) stood.set(s.id, state(s).is === "bad" ? 0 : 1);
    return stood.get(s.id)!;
  };
  const list = syncs
    .filter((s) => typed.toLowerCase().split(/\s+/).every((q) => `${goesTo(s)} ${kindName(s.kind, kinds)} ${nameOf(s.environment)} ${s.path}`.toLowerCase().includes(q)))
    .sort((a, b) => rank(a) - rank(b) || goesTo(a).localeCompare(goesTo(b)) || a.created_at - b.created_at);
  const adding = can.manage && asked.item?.startsWith("new") ? asked.item.slice(4) : undefined;
  const kind = kinds.find((k) => k.kind === adding);
  const close = () => go({ item: null }, true);
  // The header and the list count the same ones, so they hear of it together.
  const again = async () => (of.changed(), await all.again());
  const made = (s: Sync & { signing_secret?: string }) => {
    if (s.signing_secret) setSecret({ id: s.id, is: s.signing_secret }, { name: `The sync to ${goesTo(s)}`, unseen: "its signing secret", end: () => api.deleteSync(s.id).then(again) });
    void again();
    go({ item: s.id }, true);
  };
  if (!all.value) return <div className="sk-log sk-let">{all.error ? <Unread what="where they're sent" error={all.error} again={all.again} /> : null}</div>;
  if (kind)
    return (
      <div className="sk-log sk-let sk-syncs">
        <Sending
          room={{ of, project, can }}
          kind={kind}
          kinds={kinds}
          back={() => go({ item: "new" }, true)}
          done={made}
        />
      </div>
    );
  if (adding !== undefined) return <Where kinds={kinds} pick={(k) => go({ item: `new-${k}` })} close={close} />;
  return (
    <div className="sk-log sk-let sk-syncs">
      {(syncs.length > 6 || (syncs.length > 0 && can.manage)) && (
        <Firsts>
          {syncs.length > 6 && <Find value={query} set={setQuery} label="Find a sync" />}
          {can.manage && (
            <button className="sk-button sk-outline" onClick={() => go({ item: "new" })}>
              <Plus />
              Send them somewhere
            </button>
          )}
        </Firsts>
      )}
      {!syncs.length && (
        <Empty says="They aren't sent anywhere yet" more={can.manage ? "roll can keep them the same at Vercel, GitHub, AWS and others." : <>Only an admin can start it. <AskAdmins /></>}>
          {can.manage && (
            <button className="sk-button sk-outline" onClick={() => go({ item: "new" })}>
              <Plus />
              Send them somewhere
            </button>
          )}
        </Empty>
      )}
      {list.map((s) => {
        const now = state(s);
        const open = asked.item === s.id;
        return (
          <Row key={s.id} open={open} toggle={() => go({ item: open ? null : s.id }, true)} mark={<MarkOf mark={markOf(s.kind)} />} name={goesTo(s)} says={now.says} bad={now.is === "bad"} small={kindName(s.kind, kinds)} where={s.path === "/" ? nameOf(s.environment) : `${s.path.slice(1)} in ${nameOf(s.environment)}`} last={sent(s, now)}>
            <Opened room={{ of, project, can }} s={s} now={now} kinds={kinds} again={again} made={(m) => (stood.set(m.id, stood.get(s.id)!), made(m))} secret={secret?.id === s.id ? secret.is : undefined} forget={() => setSecret((m) => (m?.id === s.id ? undefined : m))} />
          </Row>
        );
      })}
      {typed && syncs.length > 0 && !list.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}

export function Find({ value, set, label, auto }: { value: string; set: (v: string) => void; label: string; auto?: boolean }) {
  return (
    <label className="sk-find">
      <Search />
      <input
        value={value}
        autoFocus={auto}
        onChange={(e) => set(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Escape" || !value) return;
          e.preventDefault();
          e.stopPropagation();
          set("");
        }}
        placeholder="Find"
        aria-label={label}
        autoComplete="off"
        spellCheck={false}
      />
      {value && (
        <button type="button" aria-label="Clear" onClick={() => set("")}>
          <X />
        </button>
      )}
    </label>
  );
}

/** Every place they can be sent to. */
function Where({ kinds, pick, close }: { kinds: readonly SyncKind[]; pick: (kind: string) => void; close: () => void }) {
  const [query, setQuery] = useState("");
  const found = kinds.filter((k) => findKind(k, query));
  return (
    <div
      className="sk-log sk-let sk-to"
      onKeyDown={(e) => {
        if (e.key === "Enter" && found.length && e.target instanceof HTMLInputElement) return pick(found[0].kind);
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <Title>New sync</Title>
      <Firsts>
        <Find value={query} set={setQuery} label="Find a place" auto />
      </Firsts>
      {groups.map((g) => {
        const these = found.filter((k) => groupOf(k.kind) === g);
        return (
          these.length > 0 && (
            <section key={g}>
              <h2>{g}</h2>
              <div>
                {these.map((k) => (
                  <button key={k.kind} onClick={() => pick(k.kind)}>
                    <MarkOf mark={markOf(k.kind)} size={18} />
                    {kindName(k.kind, kinds)}
                  </button>
                ))}
              </div>
            </section>
          )
        );
      })}
      {!found.length && <p className="sk-none">{kinds.length ? "Nothing by that name. A webhook reaches anything of your own" : "This server can't send them anywhere"}</p>}
    </div>
  );
}

function Opened({ room, s, now, kinds, again, made, secret, forget }: { room: Room; s: Sync; now: State; kinds: readonly SyncKind[]; again: () => Promise<void>; made: (s: Sync) => void; secret?: string; forget: () => void }) {
  const { of, project, can } = room;
  const { go } = usePageAddress();
  const api = useApi(project.id);
  const who = useWho();
  const known = useFolders(of, [s.path]);
  const [changing, setChanging] = useState<"it" | "anew" | false>(false);
  const [busy, setBusy] = useState(false);
  const kind = kinds.find((k) => k.kind === s.kind);
  const name = kindName(s.kind, kinds);
  const to = goesTo(s);
  // One a product made is sent on by whoever may see the values (`sync_needs` in syncs.rs).
  const may = can.manage || (!kind && of.opens(s.environment) && !s.paused_why);
  const since = now.is === "same" || now.is === "sending" || !s.last_synced_at ? [] : changedSince(s, of.secrets);
  const keys = keysOf(s);
  const run = async (say: string, act: () => Promise<unknown>, done?: Parameters<typeof showNotice>[0], failed = `Couldn't ${say.charAt(0).toLowerCase()}${say.slice(1)}`) => {
    setBusy(true);
    try {
      await toDo(say, act);
      if (done) showNotice(done);
    } catch (e) {
      noticeFailed(failed, e);
    }
    await again();
    setBusy(false);
  };
  const send = () => run(`Send them to ${to}`, () => api.runSync(s.id));
  const resume = async () => {
    // Its folder is empty now, so going on deletes there what it once sent.
    if (now.why?.is === "folder" && !s.keep_removed && !(await confirmAction(`Start sending to ${to} again? ${names.length ? `Of the ${many(s.synced, "value")} at ${name}, those that aren't here any more are deleted.` : `Nothing is left in ${s.path.slice(1)}, so the ${many(s.synced, "value")} at ${name} ${s.synced === 1 ? "is" : "are"} deleted.`}`, { action: "Start it again", danger: true }))) return;
    await run(`Go on sending to ${to}`, () => api.setSyncPaused(s.id, false), { text: `Sending to ${to} again` });
  };
  const pause = () => run(`Pause ${to}`, () => api.setSyncPaused(s.id, true), { text: `${to} is paused. It keeps what it has`, action: { label: "Undo", run: () => void resume() } });
  const remove = async (there: boolean) => {
    const ask = there ? `Stop sending to ${to}, and delete the certificate there? ${name} forgets it and its private key first.` : `Stop sending to ${to}? What's there stays, and isn't updated any more.`;
    if (!(await confirmAction(ask, { action: there ? "Stop and delete" : "Stop", danger: there }))) return;
    await run(`Stop sending to ${to}`, async () => (await api.deleteSync(s.id, there), go({ item: null }, true)), { text: `Nothing is sent to ${to} any more` });
  };
  if (changing && kind)
    return (
      <Sending
        room={room}
        kind={kind}
        kinds={kinds}
        {...(changing === "anew" ? { from: s } : { editing: s })}
        back={() => setChanging(false)}
        done={(next) => {
          setChanging(false);
          if (changing === "it") return void again();
          // The old one never sends again, so it goes once the new one stands.
          void toDo(`Stop the old sync to ${to}`, () => api.deleteSync(s.id))
            .catch((e) => noticeFailed("It's made again, but the old one is still here", e))
            .then(() => made(next));
        }}
      />
    );
  const t = now.trouble;
  const names = s.keys ?? of.secrets.filter((x) => x.path === s.path && x.cells[s.environment] && !keys.includes(x.key)).map((x) => x.key);
  return (
    <>
      {secret && <GoneWith drop={forget} />}
      {secret && (
        <Once copy={secret}>
          It signs what it sends with this. Put it there now, it isn't shown again. <code>X-Roll-Signature-256</code> is <code>sha256=</code> and the HMAC of <code>{"<X-Roll-Timestamp>.<body>"}</code>.
        </Once>
      )}
      {now.why && ["cut", "restored", "other"].includes(now.why.is) && <WhyOff of={of} why={now.why} at={s.paused_at!} again={now.why.is === "restored" && now.why.empty ? "make it again" : "start it again"} />}
      {now.why?.is === "credential" && <p className="sk-stopped">{`${first(who(now.why.by))} changed ${now.why.key}, and may not decide where these are sent. Start it again if that was right.`}</p>}
      <There s={s} now={now} name={name} since={since} lost={now.why?.is === "folder" ? now.why.path.slice(1) : undefined} />
      {may && t?.fix === "token" && t.key && <Token room={room} s={s} name={t.key} done={again} />}
      {!!t?.left?.length && (
        <ul className="sk-left">
          {t.left.map((l) => (
            <li key={l.key}>
              <code>{l.key}</code>
              <span>{theirs(l.why) ? "is there already, and roll didn't make it. Delete it there, then send them again" : /another roll sync/.test(l.why) ? "is there already, from another sync" : <>wasn't taken <Raw text={l.why} /></>}</span>
            </li>
          ))}
        </ul>
      )}
      {s.subject && <Trusts s={s} open={now.is !== "same"} project={project} />}
      <div className="sk-facts">
        <Fact name={kind?.certificate ? "Certificate" : kind && !kind.values ? "Hears of" : "Sends"}>
          <b title={names.join(", ")}>{s.keys ? what(s) : names.length ? `Everything, ${many(names.length, "name")}` : known ? "Nothing, the folder is empty" : "Everything in the folder"}</b>
        </Fact>
        {(s.prefix || s.template) && names[0] && (
          <Fact name="Called there">
            <b className="sk-called">
              <code>{calledThere(s, names[0])}</code>
            </b>
          </Fact>
        )}
        {s.keep_removed && (
          <Fact name="Deleted here">
            <b>Stays there</b>
          </Fact>
        )}
        {keys.length > 0 && (
          <Fact name="Signs in with">
            <b>
              {keys.map((k) => {
                const has = of.secrets.some((x) => x.id === idOf(s.path, k));
                return has ? (
                  <button key={k} className="sk-link" onClick={() => go({ place: null, item: idOf(s.path, k), env: s.environment })}>
                    <code>{k}</code>
                  </button>
                ) : (
                  <code key={k}>{k}</code>
                );
              })}
            </b>
          </Fact>
        )}
        {(kind?.fields ?? []).map((f) => {
          const v = s.target[f.name];
          const ask = asksOf(kind!).find((a) => a.id === f.name);
          const text = (Array.isArray(v) ? v : v == null || v === "" ? [] : [v]).map(String);
          return text.length > 0 && !f.name.endsWith("_key") && text[0] !== to && f.name !== "url" ? (
            <Fact key={f.name} name={ask?.label ?? f.label}>
              <b>{listed(text.map((x) => ask?.options?.find(([o]) => o === x)?.[1] ?? x))}</b>
            </Fact>
          ) : null;
        })}
        {s.remote_id && (
          <div className="sk-fact">
            <span>Its id there</span>
            <span className="sk-its-id">
              <code title={s.remote_id}>{s.remote_id}</code>
              <CopyText text={s.remote_id} label="Copy its id" />
            </span>
          </div>
        )}
        <Fact name="Set up by">
          <b>
            {s.created_by ? `${first(who(s.created_by))}, ` : ""}
            {when(s.created_at)}
          </b>
        </Fact>
      </div>
      {!may && now.is === "bad" && (
        <p className="sk-note">
          Only an admin can put it right. <AskAdmins environment={{ name: s.environment }} />
        </p>
      )}
      {may && (
        <div className="sk-actions">
          {t?.fix === "remake" ? (
            can.manage && kind && <Do run={() => setChanging("anew")}>Make it again</Do>
          ) : t?.fix === "mine" ? (
            <Do busy={busy} run={() => run(`Make the sync to ${to} yours`, () => api.editSync(s.id, { target: s.target, keys: s.keys ?? undefined, prefix: s.prefix || undefined, template: s.template, keep_removed: s.keep_removed }).then(() => (s.paused_at ? api.setSyncPaused(s.id, false) : undefined)), { text: `It's yours now, and sends to ${to} again` })}>
              Make it yours
            </Do>
          ) : s.paused_at ? (
            <Do busy={busy} run={resume}>
              Start it again
            </Do>
          ) : (
            <Do busy={busy || now.is === "sending"} run={send}>
              {now.is === "sending" ? "Sending" : now.is === "bad" ? "Try again now" : "Send them again"}
            </Do>
          )}
          {kind && can.manage && t?.fix !== "remake" && (
            <button className="sk-button" onClick={() => setChanging("it")}>
              Change it
            </button>
          )}
          {!s.paused_at && (
            <button className="sk-button" disabled={busy} onClick={() => void pause()}>
              Pause
            </button>
          )}
          <button className="sk-button" data-danger onClick={() => void remove(false)}>
            Stop
          </button>
          {kind?.certificate && s.remote_id && (
            <button className="sk-button" data-danger onClick={() => void remove(true)}>
              Stop, and delete it there
            </button>
          )}
        </div>
      )}
    </>
  );
}

const Do = ({ children, run, busy }: { children: ReactNode; run: () => void; busy?: boolean }) => (
  <button className="sk-button sk-outline" disabled={busy} onClick={() => void run()}>
    {children}
  </button>
);

/** Whether waiting helps. After a day of failing roll stops by itself (`FAILING_PAUSE_MS` in syncs.rs). */
function next(t: State["trouble"]) {
  if (!t || t.left || t.fix === "mine") return "";
  return t.fix === "token" ? ` roll goes on once there's a new ${t.key ?? "token"}.` : " roll tries again by itself for a day, then stops.";
}

/** Whether both sides are the same, and what differs. */
function There({ s, now, name, since, lost }: { s: Sync; now: State; name: string; since: string[]; /** Its folder, if that's gone. */ lost?: string }) {
  const raw = s.subject && now.trouble?.fix === "trust" ? undefined : now.trouble?.raw;
  const names = since.length > 6 ? `${since.slice(0, 5).join(", ")} and ${since.length - 5} more` : listed(since);
  const has = s.last_synced_at ? `${name} has the ${s.synced === 1 ? "value" : "values"} from ${when(s.last_synced_at)}.` : "Nothing was sent yet.";
  return (
    <div className="sk-stopped" role="status">
      <p>
        {now.is === "same"
          ? `The same there as here since ${when(s.last_synced_at ?? s.created_at)}. What's changed there by hand stays until it changes here, or until you send them again.`
          : now.is === "sending"
            ? "On its way."
            : now.trouble?.left
              ? `The others are there since ${when(s.last_synced_at ?? s.created_at)}.`
              : lost
              ? `${lost} was deleted here ${when(s.paused_at!)}. ${has}${s.keep_removed || !s.last_synced_at ? "" : " Starting it again deletes them there too."}`
              : `${has}${since.length ? ` Changed here since: ${names}.` : ""}`}
        {now.is === "bad" && !s.paused_at && next(now.trouble)}
      </p>
      {raw && <Raw text={raw} />}
    </div>
  );
}

/** A new token in its place, and off it goes again. */
function Token({ room: { of, project }, s, name, done }: { room: Room; s: Sync; name: string; done: () => Promise<void> }) {
  const api = useApi(project.id);
  const { write, busy } = useWrite(project.id, of);
  const [v, set] = useState("");
  useLeaveGuard(!!v);
  const save = async () => {
    if (!v || busy) return;
    const cell = of.secrets.find((x) => x.id === idOf(s.path, name))?.cells[s.environment];
    // Your own value isn't the one it signs in with, so the list doesn't have that one's version.
    const one = cell?.personal ? await api.secret(s.environment, name, s.path, "shared").catch(() => undefined) : cell;
    const how = await write([{ env: s.environment, path: s.path, ops: [{ op: "set", key: name, value: v, ...(one?.link && { link: null }), if_version: cell?.personal ? (one?.version ?? 0) : versionOf(cell) }] }], { done: `Saved ${name}`, failed: `Couldn't save ${name}` });
    if (!how) return;
    set("");
    if (how === "asked") return;
    await toDo(`Send them to ${goesTo(s)}`, () => (s.paused_at ? api.setSyncPaused(s.id, false) : api.runSync(s.id))).catch((e) => noticeFailed("Saved, but couldn't send them", e));
    await done();
  };
  return (
    <form
      className="sk-token"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <Typed value={v} set={set} label={`A new ${name}`} placeholder={`New ${name}`} enter={() => void save()} />
      <button className="ls-button" disabled={!v || busy}>
        Save and send
      </button>
    </form>
  );
}
