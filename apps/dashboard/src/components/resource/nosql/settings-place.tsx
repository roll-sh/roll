import { useMemo, useState, type ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { Switch } from "@/components/agents/ui/switch";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { IDLE_OPTIONS, nosqlApi, validName, type NosqlInfo, type PatchNosqlReq } from "@/lib/nosql-api";
import { DIALECT_LABEL } from "@/lib/nosql-databases";
import { workspace } from "@/lib/workspace-store";
import { local } from "../moment";
import { reworded } from "../doing";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { useHere } from "../here";
import { OpenCard, useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { AddLine, Choice, DeleteForGood, Folded, Line, Lines, Pick, Setting, SettingsPage, TextField, useKept } from "../settings";
import { money } from "../spend";
import { Protecting } from "../protecting";
import { AppsThatCan, KeysThatCan, useReach, WhoCan } from "../who-can";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { accessOf, below, calledIn, inFull, inWords, removeEach, RESETTING, useNosql, useSchema, why } from "./data";
import { Find } from "./find";
import { Keep } from "./keep";
import { when } from "./moment";
import { Opened } from "./opened";
import { guards, hideable, masksFor, restarts, settingOf, settingText } from "./settings";
import "./settings.css";

const DAY = 86_400;
/** As the server counts a month. */
const MONTH = 730;
const names = (of: readonly string[]) => new Intl.ListFormat("en-US").format(of);
const useInfo = () => useKnown<NosqlInfo>("/v1/nosql", { read: nosqlApi.info }).value;

/** The Enter that saved a field would go on to press whatever has the focus next: the question it brings up, or a button. */
const released = () => new Promise((go) => setTimeout(go));

type Kept = ReturnType<typeof useKept>;
/** Saves a change of the page's branch, with the way back to what it was. */
function useSave({ save }: Kept) {
  const { db, change } = useNosql();
  return (patch: Omit<PatchNosqlReq, "masking" | "masking_version">, say: string, also?: { done: () => void; undone: () => void }) => {
    const { settings, ...rest } = patch;
    const was: PatchNosqlReq = Object.fromEntries(Object.keys(rest).map((k) => [k, db[k as keyof typeof rest]]));
    if (settings) was.settings = Object.fromEntries(Object.keys(settings).map((k) => [k, db.settings[k] ?? null]));
    const set = (d: typeof db, to: PatchNosqlReq, then?: () => void, back?: () => void) => {
      const sent = change(d, to);
      then?.();
      return sent.catch((e) => {
        back?.();
        // A setting's name stands beside it already, and never gets a capital.
        throw settings && e instanceof Error ? reworded(e, e.message.replace(/^[a-z_\d]+: /, "").replace(/^(?=[a-z]+_[a-z_\d]+ )/, "The setting ")) : e;
      });
    };
    void save(() => set(db, patch, also?.done, also?.undone), { say, undo: () => set({ ...db, ...rest }, was, also?.undone, also?.done) });
  };
}

/** Each branch has settings of its own, so the branch stands over them. */
export function Settings() {
  const kept = useKept();
  const { can } = useOpenCard();
  const { all, db, doing } = useNosql();
  const resetting = doing[db.id]?.says === RESETTING;
  const still = (children: ReactNode) => (
    <fieldset className="ns-still" disabled={resetting}>
      {children}
    </fieldset>
  );
  return (
    <div className="ns-place">
      {all.length > 1 && <PlaceTools of={<BranchMenu />} />}
      {resetting && (
        <p className="ns-waits" role="status">
          {db.name} is being reset. You can change its settings once that's done.
        </p>
      )}
      <SettingsPage
        kept={kept}
        sections={[
          { id: "writing", title: "How it runs", children: still(<Runs key={db.id} kept={kept} />) },
          { id: "history", title: "History", children: still(<History />) },
          { id: "who", title: "Who can use it", children: still(<Who key={db.id} kept={kept} />) },
          { id: "engine", title: "Engine", children: still(<Engine key={db.id} kept={kept} />) },
          { id: "about", title: "About", children: still(<About key={db.id} kept={kept} />) },
          ...(can.manage ? [{ id: "delete", title: "Delete", last: true, children: <Delete /> }] : []),
        ]}
      />
    </div>
  );
}

const says = (text: ReactNode) => <span className="ns-goes">{text}</span>;

function Runs({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, all } = useNosql();
  const save = useSave(kept);
  const info = useInfo();
  const name = calledIn(all, db);
  const never = !db.idle_timeout;
  const rests = IDLE_OPTIONS.map((o) => [o.value, o.value ? inWords(o.value) : "Never"] as const);
  if (!rests.some(([s]) => s === db.idle_timeout)) rests.push([db.idle_timeout, inWords(db.idle_timeout)]);
  /** Letting apps write again is an admin's, stopping them isn't. */
  const turns = db.read_only ? can.manage : can.change;
  return (
    <>
      <Setting
        name="Who can write"
        hint={db.read_only ? `Nobody. Every write to ${name} is refused.` : "Everybody and everything that can connect."}
        control={
          turns ? (
            <Choice label="Who can write" value={db.read_only ? "nobody" : "apps"} options={[["apps", "Everyone"], ["nobody", "Nobody"]]} onChange={(v) => save({ read_only: v === "nobody" }, v === "nobody" ? `${name} is read only` : `${name} takes writes again`)} />
          ) : (
            says(db.read_only ? "Nobody" : "Everyone")
          )
        }
      />
      <Setting
        name="When a write counts"
        hint={db.durability === "sync" ? "Each write waits until it's kept for good. Slower, and nothing is lost if a machine dies." : "A write answers at once, and is kept for good about a second later. If the machine dies in that second, it's lost."}
        control={
          can.change ? (
            <Choice label="When a write counts" value={db.durability} options={[["async", "At once"], ["sync", "Once it's kept"]]} onChange={(durability) => save({ durability }, durability === "sync" ? "Each write waits until it's kept" : "Writes answer at once")} />
          ) : (
            says(db.durability === "sync" ? "Once it's kept" : "At once")
          )
        }
      />
      <Setting
        name="Falls asleep after"
        hint={never ? "It's awake, and paid for, all the time." : "Without a connection. Asleep, only what it stores costs anything, and the next connection wakes it."}
        control={
          can.change ? (
            <Pick label="Falls asleep after" value={db.idle_timeout} options={rests} onChange={(s) => save({ idle_timeout: s }, s ? `${name} falls asleep after ${inWords(s)}` : `${name} never sleeps`)} />
          ) : (
            says(never ? "Never" : inWords(db.idle_timeout))
          )
        }
      >
        {never && info?.pricing && (
          <p className="ls-under">
            <span>{money(info.pricing.usd_per_active_hour * MONTH)} a month for being awake. Reads, writes and what it stores come on top.</span>
          </p>
        )}
      </Setting>
      {!can.change && (
        <Setting
          hint={
            <>
              Only admins can change these. <AskAdmins />
            </>
          }
        />
      )}
    </>
  );
}

function History() {
  const { db } = useNosql();
  const { go } = usePageAddress();
  return (
    <Setting name="How far back you can go" hint={db.history_retention ? "It can be brought back to any second in it, or opened as it was then in a branch." : "Nothing of what it was is kept."} control={<Keep named />}>
      {!!db.history_retention && (
        <button type="button" className="ls-add" onClick={() => go({ place: "backups" })}>
          <ArrowRight />
          Go back in time
        </button>
      )}
    </Setting>
  );
}

/** A branch is a database with an id of its own, so who can is asked about the one that's picked, not the card's. */
function OfThis({ children }: { children: ReactNode }) {
  const open = useOpenCard();
  const { db } = useNosql();
  return <OpenCard.Provider value={{ ...open, card: { ...open.card, ref: db.id } }}>{children}</OpenCard.Provider>;
}

/** Whether this page has the Protected switch. */
const SWITCH: boolean = false;

/** Whether developers work with it as they do with what isn't production. */
function Protected({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, all, change } = useNosql();
  const save = useSave(kept);
  // The people below and the keys: one answer, and another one once this is changed or taken back.
  const { again } = useReach("reveal");
  const [asking, ask] = useState(false);
  const name = calledIn(all, db);
  const others = db.logins_shared ?? 0;
  const letIn = async () => {
    // Who may open this one would have the protected one's password with it, so the server parts them first.
    const parts = db.parent_id && !db.own_logins_at && all.some((d) => d.id !== db.id && d.protected);
    if (!(await confirmAction(`Let developers into ${inFull(all, db)}? They see its rows, can change them and get its password.${parts ? " It gets a new password, so that this one doesn't open a branch that only admins open: whatever is connected to it now needs the new one." : ""}${SWITCH ? "" : " You can't take that back here for now."}`, { action: "Let them in", danger: false }))) return;
    const say = `Developers can open ${name} now`;
    if (SWITCH) save({ protected: false }, say, { done: () => void again(), undone: () => void again() });
    else void kept.save(() => change(db, { protected: false }).finally(() => void again()), { say });
  };
  if (!SWITCH)
    return (
      <Setting
        name="Developers"
        hint="They can't open its rows, change it or get its password. Admins can."
        control={
          <button type="button" className="ls-button" onClick={() => void letIn()}>
            Let them in
          </button>
        }
      />
    );
  return (
    <>
      <Setting
        name="Protected"
        hint={db.protected ? "Only admins open its rows, change it and get its password." : "Developers open its rows, change them and get its password too."}
        control={
          <Switch
            checked={!!db.protected}
            disabled={!can.manage}
            aria-label="Protected"
            onCheckedChange={(v) => (v ? ask(true) : void letIn())}
          />
        }
      >
        {others > 0 && (
          <p className="ls-under">
            <span>
              {others === 1 ? "One branch" : `${others} branches`} that {db.protected ? (others === 1 ? "is" : "are") + " open to developers" : (others === 1 ? "is" : "are") + " protected"} {others === 1 ? "has" : "have"} the same password.{db.protected && " A new password for this one keeps them out."}
            </span>
          </p>
        )}
      </Setting>
      <Protecting
        of={{ kind: "nosql", ref: db.id, name: db.name }}
        open={asking}
        close={() => ask(false)}
        protect={(along) => {
          const set = (to: boolean) => change(db, { protected: to }).then(() => along(to)).finally(() => void again());
          void kept.save(() => set(true), { say: `Only admins open ${name} now`, undo: () => set(false) });
        }}
      />
    </>
  );
}

function Who({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db } = useNosql();
  return (
    <>
      <OfThis>
        {(SWITCH ? db.protected !== undefined : db.protected && can.manage) && <Protected kept={kept} />}
        <WhoCan name="Open rows, run CQL and get its password" others="its tables, their columns, sizes and numbers" />
      </OfThis>
      <AppsThatCan />
      <OfThis>
        <KeysThatCan />
      </OfThis>
      <Opened />
      {can.manage && can.contents && <Password />}
      <Hidden kept={kept} />
    </>
  );
}

function Password() {
  const { usedBy } = useOpenCard();
  const { db, all } = useNosql();
  const [state, set] = useState<"" | "asking" | "changed">("");
  const [wrong, say] = useState("");
  const apps = [...new Set(usedBy.map((u) => u.name))];
  // Each branch has a part of its own here, so choosing another one while this is changed or copied is leaving it.
  const here = useHere(() => {});
  const change = async () => {
    const use = apps.length ? ` Deploy ${names(apps)} again afterwards, so that ${apps.length === 1 ? "it starts" : "they start"} with the new one.` : "";
    if (!(await confirmAction(`Give ${inFull(all, db)}${db.id === all[0].id ? "," : ""} a new password? What's connected stays connected. New connections with the old one are refused.${use}`, { action: "New password", danger: true }))) return;
    set("asking");
    say("");
    try {
      await nosqlApi.rotatePassword(db.id);
      set("changed");
      if (!here()) showNotice({ text: `${inFull(all, db)} has a new password` });
    } catch (e) {
      say(why(e));
      set("");
      if (!here()) noticeFailed(`${inFull(all, db)} didn't get a new password`, e);
    }
  };
  const copied = async () => {
    const { credentials } = await accessOf(db.id);
    if (!here()) throw new Error("They left");
    say("");
    return credentials.password;
  };
  return (
    <Setting
      id="password"
      name={all.length > 1 ? `Password of ${calledIn(all, db)}` : "Password"}
      hint={state === "changed" ? `Changed. The old one doesn't work for new connections any more.${apps.length ? ` ${names(apps)} ${apps.length === 1 ? "gets" : "get"} it when deployed again.` : ""}` : `Of the user ${db.credentials.role}. Whatever is connected stays connected when it changes.`}
      control={
        state === "changed" ? (
          <CopyButton className="ls-button" label="Copy it" secret={copied} refused={(e) => here() && say(e)} />
        ) : (
          <button type="button" className="ls-button" disabled={state === "asking"} onClick={() => void change()}>
            {state === "asking" ? "Changing it…" : "New password"}
          </button>
        )
      }
    >
      {wrong && (
        <p className="ls-under" role="alert">
          {wrong}
        </p>
      )}
    </Setting>
  );
}

const PATH = /^[^.\s]+\.[^.\s]+\.[^.\s]+$/;
/** Columns whose values nobody sees, apps neither. */
function Hidden({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, hide } = useNosql();
  const schema = useSchema(db);
  const columns = useMemo(() => schema.value && hideable(schema.value), [schema.value]);
  const types = useMemo(() => new Map(columns?.map((c) => [c.name, c.type])), [columns]);
  const hidden = Object.entries(db.masking);
  if (!hidden.length && !can.manage) return null;
  const set = (column: string, as: string | null, say: string) => {
    let was: string | null = null;
    void kept.save(async () => void (was = await hide(db, column, as)), { say, undo: () => hide(db, column, was, as) });
  };
  const add = (column: string) => set(column, "mask_default()", `${column} is hidden`);
  const showAgain = async (column: string) => {
    if (await confirmAction(`Show ${column} again? Whoever reads it gets what's really stored in it then, apps too.`, { action: "Show it", danger: false })) set(column, null, `${column} is shown again`);
  };
  return (
    <Setting name="Hidden columns" hint="Everyone who reads one gets something else instead, apps too. Branches made from it hide the same ones.">
      <Lines>
        {hidden.map(([column, as]) => {
          const { value, options } = masksFor(types.get(column), as);
          return (
            <Line key={column} label={`Show ${column} again`} remove={can.manage ? () => void showAgain(column) : undefined}>
              <code data-wide title={column}>
                {column}
              </code>
              <span className="ls-gap" />
              {can.manage ? <Pick plain label={`What's shown instead of ${column}`} value={value} options={options} onChange={(v) => set(column, v, "Saved")} /> : <span>{options.find(([v]) => v === value)?.[1]}</span>}
            </Line>
          );
        })}
        {can.manage &&
          (columns ? (
            <Find label="Find a column" none={columns.length ? "No column has that name. Keys can't be hidden." : "It has no columns yet"} of={columns.filter((c) => !(c.name in db.masking)).map((c) => ({ name: c.name, says: c.type }))} pick={add}>
              Hide a column
            </Find>
          ) : (
            <AddLine hint="keyspace.table.column" add={add} check={(v) => (!PATH.test(v) ? "Write it as keyspace.table.column." : v in db.masking ? "It's hidden already." : undefined)}>
              Hide a column
            </AddLine>
          ))}
      </Lines>
    </Setting>
  );
}

/** What stands in its configuration file and isn't the default, and its files. */
function Engine({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, all, again } = useNosql();
  const save = useSave(kept);
  const info = useInfo();
  const [adding, add] = useState("");
  const [busy, work] = useState("");
  const [said, say] = useState("");
  const defaults = info?.settings[db.dialect] ?? {};
  const set = Object.entries(db.settings);
  const name = calledIn(all, db);
  const may = (key: string) => (guards(key) ? can.manage : can.change);
  const sure = async (key: string, to: string) => {
    const n = db.connections;
    const closes = restarts(key) && db.state === "running" ? `${name} starts again with it${n ? `, which closes ${n === 1 ? "the connection that's open" : `the ${n} open connections`}. Drivers connect again by themselves` : ""}.` : "";
    const opens = guards(key) ? (/AllowAll/i.test(to) ? "Everyone who can reach its address gets in then, without a password or without limits." : "It decides who can connect and what they may do.") : "";
    return !(closes || opens) || confirmAction(`Change ${key} of ${inFull(all, db)}? ${[opens, closes].filter(Boolean).join(" ")}`, { action: "Change it", danger: !!opens });
  };
  const change = async (key: string, to: string | null) => {
    await released();
    add("");
    if (to !== null && !to) return;
    if (await sure(key, to ?? settingText(defaults[key]))) save({ settings: { [key]: to === null ? null : settingOf(to) } }, to === null ? `${key} is back to its default` : "Saved");
  };
  const run = async (what: string, act: () => Promise<string>) => {
    work(what);
    say("");
    try {
      say(await act());
      void again();
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  const file = db.dialect === "cassandra" ? "cassandra.yaml" : "scylla.yaml";
  return (
    <>
      {(can.change || !!set.length) && (
        <Setting name="Changed settings" hint={`What you'd put in ${file}. ${set.length ? "Everything else is as it comes." : "Nothing is changed: everything is as it comes."}`}>
          <Lines>
            {[...set, ...(adding ? [[adding, ""] as const] : [])].map(([key, value]) => (
              <Line key={key} label={key === adding ? "Leave it as it is" : `Put ${key} back to its default`} remove={may(key) ? () => (key === adding ? add("") : void change(key, null)) : undefined}>
                <code data-wide title={key}>
                  {key}
                </code>
                <span className="ls-gap" />
                {may(key) ? (
                  <span className="ns-setting" ref={key === adding ? (el) => void (el && !el.contains(document.activeElement) && el.querySelector("input")?.focus()) : undefined}>
                    <TextField name={key} value={settingText(value)} placeholder={settingText(defaults[key]) || "Not set"} save={(v) => void change(key, v || null)} />
                  </span>
                ) : (
                  <b>{settingText(value)}</b>
                )}
              </Line>
            ))}
            {can.change && info && (
              <Find
                label="Find a setting"
                none="No setting has that name"
                of={info.settings.keys.filter((k) => !(k in db.settings) && may(k)).map((k) => ({ name: k, says: settingText(defaults[k]) }))}
                pick={add}
              >
                Change a setting
              </Find>
            )}
          </Lines>
        </Setting>
      )}
      {can.change && (
        <Setting name="Its files" hint="It takes care of them by itself. Saving writes what's still in memory now, tidying up joins each table's files into fewer.">
          <div className="ns-files">
            <button type="button" className="ls-button" disabled={!!busy || db.state === "idle"} title={db.state === "idle" ? "It's asleep, so everything is saved" : undefined} onClick={() => void run("save", async () => ((await nosqlApi.flush(db.id)).flushed ? "Saved." : "Everything was saved already."))}>
              {busy === "save" ? "Saving…" : "Save now"}
            </button>
            <button
              type="button"
              className="ls-button"
              disabled={!!busy}
              onClick={() =>
                void run("tidy", async () => {
                  // The engine's own tables are in the count, so it says little about somebody's.
                  return (await nosqlApi.compact(db.id)).compacted_tables ? "Tidied up." : "There was nothing to tidy up.";
                })
              }
            >
              {busy === "tidy" ? "Tidying up…" : db.state === "idle" ? "Wake it and tidy up" : "Tidy up"}
            </button>
            <span role="status">{said}</span>
          </div>
        </Setting>
      )}
      {!can.change && !set.length && <Setting hint="Everything is as it comes." />}
    </>
  );
}

const GOES = [[0, "Never"], [DAY, "In a day"], [3 * DAY, "In 3 days"], [7 * DAY, "In 7 days"], [30 * DAY, "In 30 days"]] as const;
/** When it's deleted by itself: one of the usual ways, or a minute somebody types. */
function Goes({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, all } = useNosql();
  const save = useSave(kept);
  const [typed, type] = useState<string>();
  const main = db.id === all[0].id;
  const at = db.expires_at;
  const may = main ? can.manage : can.change;
  const n = below(all, db).length;
  const stay = n ? ` ${n === 1 ? "The branch" : `The ${n} branches`} made from it ${n === 1 ? "isn't" : "aren't"} deleted with it.` : "";
  const set = async (to: number | null) => {
    await released();
    type(undefined);
    if (to === at) return;
    if (to && main && !(await confirmAction(`Delete ${inFull(all, db)}, on ${when(to)}? Everything stored in it is gone then, and that can't be undone.${stay} Until then you can take this back here.`, { action: "Delete it then", danger: true }))) return;
    save({ expires_at: to }, to ? `It's deleted on ${when(to)}` : "It stays until somebody deletes it");
  };
  const leave = () => {
    const to = typed ? Date.parse(typed) / 1000 : 0;
    if (to > Date.now() / 1000) void set(to);
    else type(undefined);
  };
  const options = at ? [[0, "Never"] as const, [at, when(at)] as const, ...GOES.slice(1)] : GOES;
  return (
    <Setting
      name="Deleted by itself"
      hint={at ? `With everything stored in it, on ${when(at)}.${stay}` : "It stays until somebody deletes it."}
      control={may ? <Pick label="When it's deleted by itself" value={at ?? 0} options={options} onChange={(s) => void set(s ? Math.floor(Date.now() / 1000 + s) : null)} /> : says(at ? when(at) : "Never")}
    >
      {!!at && may && (
        <label className="ns-exact">
          Or exactly at
          <input
            type="datetime-local"
            className="ls-text"
            value={typed ?? local(at)}
            min={local(Date.now() / 1000)}
            onChange={(e) => type(e.target.value)}
            onBlur={leave}
            onKeyDown={(e) => {
              if (e.key === "Enter") e.currentTarget.blur();
              if (e.key !== "Escape" || typed === undefined) return;
              e.preventDefault();
              e.stopPropagation();
              type(undefined);
            }}
          />
        </label>
      )}
    </Setting>
  );
}

const price = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 4 }).format;
function About({ kept }: { kept: Kept }) {
  const { can } = useOpenCard();
  const { db, all } = useNosql();
  const { go } = usePageAddress();
  const save = useSave(kept);
  const info = useInfo();
  const main = db.id === all[0].id;
  const taken = (v: string) => (!validName(v) ? "Small letters, digits and -, at most 40." : all.some((d) => d !== db && d.name === v) ? "A branch has that name." : undefined);
  const facts: (readonly [string, ReactNode, "copy"?])[] = [
    [DIALECT_LABEL[db.dialect], info?.version[db.dialect]],
    ["Made", when(db.created_at)],
    ["Datacenter and rack", `${db.datacenter}, ${db.rack}`],
    ["Cluster name", db.cluster_name],
    ["Id", db.id, "copy"],
  ];
  const prices = info && [
    ["A million reads", price(info.pricing.usd_per_million_reads)],
    ["A million writes", price(info.pricing.usd_per_million_writes)],
    ["An hour awake", price(info.pricing.usd_per_active_hour)],
    ["1 GB stored for a month", price(info.pricing.usd_per_gb_month_s3)],
    ["1 GB sent", price(info.pricing.usd_per_gb_out)],
  ];
  return (
    <>
      <Setting
        name="Name"
        hint={can.change ? "Its address and password stay the same when you change it." : undefined}
        control={
          can.change ? (
            <TextField
              name="Name"
              value={db.name}
              wrong={taken}
              save={(name) => {
                // The address has a branch by its name.
                const at = (is: string) => () => !main && go({ branch: is }, true);
                save({ name }, `It's called ${name} now`, { done: at(name), undone: at(db.name) });
              }}
            />
          ) : (
            says(db.name)
          )
        }
      />
      <Goes kept={kept} />
      <Setting>
        <Lines>
          {facts.map(
            ([k, v, copy]) =>
              v && (
                <Line key={k}>
                  <span>{k}</span>
                  <span className="ls-gap" />
                  {copy ? <CopyButton className="ls-copy" text={v as string} label={v as string} /> : <b>{v}</b>}
                </Line>
              ),
          )}
        </Lines>
        {prices && (
          <Folded title="Prices">
            <Lines>
              {prices.map(([k, v]) => (
                <Line key={k}>
                  <span>{k}</span>
                  <span className="ls-gap" />
                  <b>{v}</b>
                </Line>
              ))}
            </Lines>
          </Folded>
        )}
      </Setting>
    </>
  );
}

function Delete() {
  const { card, usedBy, close, remove } = useOpenCard();
  const { db, all, root, doing, remove: removeBranch } = useNosql();
  const under = below(all, root);
  const apps = [...new Set(usedBy.map((u) => u.name))];
  const listed = under.length > 6 ? `all ${under.length} branches` : `the ${under.length === 1 ? "branch" : "branches"} ${names(under.map((d) => d.name))}`;
  const now = doing[db.id];
  return (
    <>
      {db.id !== root.id && (
        <Setting
          name={`Delete ${db.name}`}
          hint={now?.failed ?? `Only this branch${below(all, db).length ? ", and those made from it stay" : ""}. What ${calledIn(all, root)} holds stays as it is.`}
          control={
            <button type="button" className="ls-button" data-danger disabled={!!now?.says} onClick={() => void removeBranch(db)}>
              {now?.says ? "Deleting…" : "Delete branch"}
            </button>
          }
        />
      )}
      <DeleteForGood
        name={root.name}
        what="database"
        says={`Everything stored in it and its history go${under.length ? `, and ${listed} too` : ""}.${apps.length ? ` ${names(apps)} ${apps.length === 1 ? "connects" : "connect"} to it, and can't any more.` : ""}`}
        done={async () => {
          // Those under it first: when one can't be deleted, another try goes on from there.
          await removeEach([...under, root]).catch((e) => {
            throw reworded(e, why(e));
          });
          close();
          // Its card stands for nothing now. The canvas takes it off its own way where this person may.
          if (remove) remove();
          else workspace.forget("nosql", card.ref);
        }}
      />
    </>
  );
}
