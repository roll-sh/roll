import { useId, useState } from "react";
import { Plus, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { setKnown } from "@/lib/known";
import type { User, VHost } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { CopyButton } from "../copy";
import { reworded } from "../doing";
import { AddLine, Choice, Folded, Line, Lines, Setting, type useKept } from "../settings";
import { Button, Heard } from "../states";
import { Came, inSight, Once, Quiet, upper, useDo, useMaker, useMay } from "../stream/parts";
import { all as root, bySecrets, dropLogin, endsLogins, less, loginAt, newLogin, renewLogin, othersPath, showLogin, useLogins, useOpenHost, useOthers, type Login, type Rights } from "./data";
import { patternOf } from "./pattern";
import { cameAlong, many, renewSays, takes, whyOf } from "./words";
import { useShownOnce } from "../here";

type Kept = ReturnType<typeof useKept>;
const none = (p: string) => p === "" || p === "^$";
const any = (p: string) => p === ".*" || p === "^.*$";
const all: Rights = { configure: ".*", write: ".*", read: ".*" };
const presets = {
  all: ["Everything", all],
  both: ["Sends and reads", { configure: "", write: ".*", read: ".*" }],
  write: ["Only sends", { configure: "", write: ".*", read: "" }],
  read: ["Only reads", { configure: "", write: "", read: ".*" }],
  own: ["Some, by name", all],
} satisfies Record<string, [string, Rights]>;
type Preset = keyof typeof presets;
export function presetOf(p: Rights): Preset {
  const like = (o: Rights) => (["configure", "write", "read"] as const).every((k) => (any(o[k]) ? any(p[k]) : none(p[k])));
  return (["all", "both", "write", "read"] as const).find((k) => like(presets[k][1])) ?? "own";
}
/** What a login may do here: "Reads stock.…". */
export function rightsOf(p: Rights) {
  const preset = presetOf(p);
  if (preset !== "own") return presets[preset][0];
  const said = [!none(p.read) && `reads ${any(p.read) ? "everything" : takes(p.read)}`, !none(p.write) && `sends to ${any(p.write) ? "everything" : takes(p.write)}`, !none(p.configure) && `makes ${any(p.configure) ? "everything" : takes(p.configure)}`].filter(Boolean).join(", ");
  return said ? said.replace(/^./, (c) => c.toUpperCase()) : "Nothing";
}
const tags = [
  ["management", "Open the management page"],
  ["policymaker", "Change rules there"],
  ["monitoring", "See every connection there"],
  ["administrator", "Everything, on every host"],
  ["impersonator", "Send under another login's name"],
] as const;
const userAt = (name: string) => `${root}/users/${encodeURIComponent(name)}`;
const rightsAt = (host: string, name: string) => `${root}/permissions/${encodeURIComponent(host)}/${encodeURIComponent(name)}`;
/** The address with another login in it. */
export const signedIn = (host: Pick<VHost, "amqp_url">, name: string, password: string) => host.amqp_url.replace(/^(\w+:\/\/)(?:[^@/]*@)?/, `$1${encodeURIComponent(name)}:${encodeURIComponent(password)}@`);
const secret = () => Array.from(crypto.getRandomValues(new Uint8Array(24)), (b) => b.toString(16).padStart(2, "0")).join("");

type Made = { user: string; password: string; url: string; /** What became of the apps that used the old one. */ apps?: string };
export function Logins({ kept }: { kept: Kept }) {
  const { id, host } = useOpenHost();
  const may = useMay();
  const heard = useLogins(host);
  const maker = useMaker();
  const others = useOthers(host, may.manage);
  const stray = (others.value ?? []).filter((u) => !u.permissions.length);
  const away = (others.value ?? []).filter((u) => u.permissions.length && !bySecrets(u.name));
  const [made, show] = useShownOnce<Made>("the new password");
  const add = (name: string) =>
    kept.save(
      async () => {
        const { user, password, urls } = await newLogin(host, name).catch((e) => {
          throw reworded(e, whyOf(e));
        });
        show({ user, password, url: urls.amqps ?? urls.amqp ?? signedIn(host, user, password) }, { name: `The login ${user}`, end: () => dropLogin(host, user) });
      },
      { say: `${name} was made` },
    );
  const remove = async ({ name, elsewhere, own }: Login) => {
    if (!(await confirmAction(elsewhere ? `Take ${host.name} away from ${name}? ${endsLogins(host) ? "Apps connected with it are disconnected at once." : "Apps that sign in with it are refused the next time they connect."} It still works on its other hosts.` : `Delete ${name}? Apps connected with it are cut off at once, and it can't be brought back.`, { action: elsewhere ? "Take it away" : "Delete it", danger: true }))) return;
    void kept.save(
      async () => {
        await call("DELETE", own ? loginAt(host, name) : elsewhere ? rightsAt(id, name) : userAt(name));
        showLogin(host, name);
        setKnown<User[]>(othersPath(host), (l) => l.filter((o) => o.name !== name));
        if (elsewhere) void others.again();
        show((m) => (m?.user === name ? undefined : m));
      },
      { say: elsewhere ? `${name} can't use it any more` : `${name} was deleted` },
    );
  };
  return (
    <Heard of={heard} what="its logins">
      {({ list, more }) => {
        const came = may.manage && cameAlong(list);
        return (
          <>
            <Setting hint="An app signs in with one.">
              {came && (
                <Came>
                  {came.says} {came.todo}
                </Came>
              )}
              <Lines>
                {list.map((u) => (
                  <Line key={u.name} remove={(u.link && !u.before) || !may.manage ? undefined : () => void remove(u)} label={`Delete ${u.name}`}>
                    <b data-wide>{u.name}</b>
                    <span className="ls-gap" />
                    {u.before && <span>From before the move</span>}
                    {(u.link || !u.before) && <span className="ls-less">{u.link ? "Made by Secrets" : maker(u.made_by, u.made_ms)}</span>}
                    {u.link || !may.manage ? <span>{rightsOf(u)}</span> : <Change login={u} kept={kept} show={may.keys ? show : undefined} />}
                  </Line>
                ))}
                {!list.length && (
                  <Line>
                    <span>None yet</span>
                  </Line>
                )}
              </Lines>
              {more > 0 && <p className="ls-under">{many(more, "login")} of several hosts can use it too. The people who run this roll see {more === 1 ? "that one" : "those"}.</p>}
              {made && <Ready key={made.user + made.password} made={made} close={() => show(undefined)} />}
              {may.keys && (
                <AddLine hint="Its name, as mailer" add={(v) => void add(v)} check={(v) => ([...list, ...stray].some((u) => u.name === v) ? `There's a login called ${v} already` : away.some((u) => u.name === v) ? `There's one called ${v} on another host. Let that one in, or choose another name` : /\s/.test(v) ? "Without spaces" : undefined)}>
                  New login
                </AddLine>
              )}
              {away.length > 0 && <LetIn from={away} kept={kept} />}
            </Setting>
            {stray.length > 0 && (
              <Setting name="On no host" hint="These can't use this host or any other. Give one something to do here, or delete it.">
                <Lines>
                  {stray.map((u) => (
                    <Line key={u.name} remove={bySecrets(u.name) ? undefined : () => void remove(strayOf(u))} label={`Delete ${u.name}`}>
                      <b data-wide>{u.name}</b>
                      <span className="ls-gap" />
                      {u.tags.length > 0 && <span className="ls-less">{upper(u.tags.join(", "))}</span>}
                      {bySecrets(u.name) ? <span className="ls-less">Made by Secrets</span> : <Change login={strayOf(u)} kept={kept} show={may.keys ? show : undefined} />}
                    </Line>
                  ))}
                </Lines>
              </Setting>
            )}
          </>
        );
      }}
    </Heard>
  );
}
const strayOf = (u: User): Login => ({ name: u.name, tags: u.tags, link: false, stray: true, configure: "", write: "", read: "" });
/** Lets a login of another host use this one too. Only whoever runs this roll is told of those. */
function LetIn({ from, kept }: { from: readonly User[]; kept: Kept }) {
  const [open, set] = useState(false);
  const [name, type] = useState("");
  const [picked, pick] = useState<User>();
  const list = useId();
  const it = from.find((u) => u.name === name.trim());
  const show = (open: boolean) => {
    set(open);
    type("");
    pick(undefined);
  };
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="ls-add">
        <Plus />
        Let one in from another host
      </PopoverTrigger>
      <PopoverPopup align="start" className="fl-pop">
        {picked ? (
          <Form login={{ ...strayOf(picked), ...all, elsewhere: true }} kept={kept} close={() => show(false)} />
        ) : (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              pick(it);
            }}
          >
            <label className="fl-field">
              <span>Which login</span>
              <input className="ls-text" autoFocus list={list} value={name} onChange={(e) => type(e.target.value)} placeholder="Its name" autoComplete="off" spellCheck={false} />
              <small>{it ? `It can use ${it.permissions.length === 1 ? it.permissions[0].vhost : many(it.permissions.length, "host")}, and goes on doing so.` : `${many(from.length, "login")} can use other hosts, but not this one.`}</small>
            </label>
            <datalist id={list}>
              {from.map((u) => (
                <option key={u.name} value={u.name} />
              ))}
            </datalist>
            <Button type="submit" data-main="" disabled={!it}>
              Next
            </Button>
          </form>
        )}
      </PopoverPopup>
    </Popover>
  );
}
/** A login's password, and the address with it in. It isn't shown again. */
function Ready({ made, close }: { made: Made; close: () => void }) {
  return (
    <div className="fl-made" role="status" ref={inSight}>
      <header>
        <strong>{made.user} is ready</strong>
        <button className="ls-remove" aria-label="Close" onClick={close}>
          <X />
        </button>
      </header>
      <p className="fl-quiet">Copy its password now. It isn&apos;t shown again.{made.apps && ` ${made.apps}`}</p>
      <Once value={made.password} what="password" />
      <div>
        <CopyButton plain className="ls-button" label="Copy the password" secret={async () => made.password} />
        <CopyButton plain className="ls-button" label="Copy the address with it" secret={async () => made.url} />
      </div>
    </div>
  );
}

function Change({ login, kept, show }: { login: Login; kept: Kept; show?: (made: Made) => void }) {
  const [open, set] = useState(false);
  return (
    <Popover open={open} onOpenChange={set}>
      <PopoverTrigger className="ls-pick" data-plain aria-label={`What ${login.name} may do`}>
        {rightsOf(login)}
      </PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <Form login={login} kept={kept} show={show} close={() => set(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function Form({ login, kept, show, close }: { login: Login; kept: Kept; show?: (made: Made) => void; close: () => void }) {
  const { id, host } = useOpenHost();
  const { name, elsewhere } = login;
  const [preset, pick] = useState(presetOf(login));
  const [own, set] = useState<Rights>({ configure: login.configure, write: login.write, read: login.read });
  const [has, tag] = useState(login.tags);
  const [renews, renewing] = useState(false);
  const [disconnect, cut] = useState(false);
  const [password, choose] = useState("");
  const { busy, wrong, run } = useDo();
  const ends = endsLogins(host);
  /** It's for other hosts so far. */
  const comes = elsewhere && login.stray;
  const next = preset === "own" ? own : presets[preset][1];
  const unread = (["read", "write", "configure"] as const).filter((k) => !patternOf(next[k]));
  const save = async () => {
    const once = ends && !login.stray && less(login, next);
    if (once && !(await confirmAction(`Change what ${name} may do? Apps connected with it are disconnected once, and come back with what it may do then.`, { action: "Change it" }))) return;
    void run("save", "Not saved", async () => {
      await call("PUT", rightsAt(id, name), next);
      if (has?.join() !== login.tags?.join()) await call("PUT", userAt(name), { tags: has });
      showLogin(host, name, { ...login, ...next, tags: has, stray: undefined });
      setKnown<User[]>(othersPath(host), (l) => l.filter((u) => u.name !== name));
      kept.keep(once ? `${name} was changed, and its apps were disconnected once` : comes ? `${name} can use this host now` : `${name} was changed`);
      close();
    });
  };
  const renew = () =>
    run("renew", "It has its old password", async () => {
      const made = await renewLogin(host, login, disconnect, password || secret(), !!password);
      const apps = made.disconnected ? "Apps that used the old one were disconnected." : disconnect ? "Apps that were connected still are: this server can't disconnect them." : undefined;
      show!({ user: name, password: made.password, url: made.urls?.amqps ?? made.urls?.amqp ?? signedIn(host, name, made.password), apps });
      if (login.before) showLogin(host, name, { ...login, before: false, made_by: undefined, made_ms: undefined });
      close();
    });
  if (renews)
    return (
      <form
        aria-label={`A new password for ${name}`}
        onSubmit={(e) => {
          e.preventDefault();
          void renew();
        }}
      >
        <div className="fl-field">
          <span>Give {name} a new password?</span>
          <small>{renewSays(login, ends, disconnect)}</small>
        </div>
        {login.tags && (
          <label className="fl-field">
            <span>The new one</span>
            <input className="ls-text" type="password" value={password} onChange={(e) => choose(e.target.value)} placeholder="Made for you" autoComplete="new-password" />
          </label>
        )}
        {ends && !login.before && (
          <div className="fl-switch">
            <div className="fl-field">
              <span>Disconnect apps that use the old one</span>
              <small>For a password that leaked.</small>
            </div>
            <Switch checked={disconnect} onCheckedChange={cut} aria-label="Disconnect apps that use the old one" />
          </div>
        )}
        {wrong && <Quiet bad>{wrong}</Quiet>}
        <div className="fl-ends">
          <Button
            autoFocus
            disabled={!!busy}
            onClick={() => {
              renewing(false);
              cut(false);
              choose("");
            }}
          >
            Go back
          </Button>
          <Button type="submit" data-main="" disabled={!!busy}>
            {busy === "renew" ? "Changing it…" : "New password"}
          </Button>
        </div>
      </form>
    );
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div className="fl-field">
        <span>What {name} may do</span>
        <div className="fl-ways" role="radiogroup" aria-label={`What ${name} may do`}>
          {(Object.keys(presets) as Preset[]).map((k) => (
            <button key={k} type="button" role="radio" aria-checked={k === preset} autoFocus={comes && k === preset} onClick={() => pick(k)}>
              {presets[k][0]}
            </button>
          ))}
        </div>
        {preset === "all" && <small>It makes queues and exchanges too, as most apps do when they start.</small>}
        {comes && <small>It keeps its password, and what it may do on its other hosts.</small>}
      </div>
      {preset === "own" &&
        (
          [
            ["read", "Reads"],
            ["write", "Sends to"],
            ["configure", "Makes and deletes"],
          ] as const
        ).map(([k, words]) => (
          <label className="fl-field" key={k}>
            <span>{words}</span>
            <input className="ls-text" value={own[k]} onChange={(e) => set({ ...own, [k]: e.target.value })} placeholder="Nothing" autoComplete="off" spellCheck={false} aria-invalid={unread.includes(k)} aria-describedby={unread.includes(k) ? `fl-login-${k}` : undefined} />
            {unread.includes(k) && (
              <small id={`fl-login-${k}`} data-bad="">
                This pattern can&apos;t be read
              </small>
            )}
          </label>
        ))}
      {preset === "own" && <Quiet>Each is a pattern for the names of queues and exchanges, as ^stock\..* for everything that starts with stock.</Quiet>}
      {has && (
        <Folded title="On the server itself" says={has.length || "Nothing"}>
          <div className="fl-fields">
            <Quiet>These count on every host of the server, not only on {host.name}.</Quiet>
            {tags.map(([t, words]) => (
              <div className="fl-switch" key={t}>
                <span>{words}</span>
                <Switch checked={has.includes(t)} onCheckedChange={(on) => tag(on ? [...has, t] : has.filter((x) => x !== t))} aria-label={words} />
              </div>
            ))}
          </div>
        </Folded>
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <div className="fl-ends">
        {show && (
          <Button disabled={!!busy} onClick={() => renewing(true)}>
            New password
          </Button>
        )}
        <Button type="submit" data-main="" disabled={!!unread.length || !!busy}>
          {busy === "save" ? "Saving…" : "Save"}
        </Button>
      </div>
    </form>
  );
}
