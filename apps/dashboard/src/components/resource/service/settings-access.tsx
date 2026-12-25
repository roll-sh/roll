import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type EnvironmentPut, type Sso, type Visitor } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { lastInputWasKeyboard } from "@/lib/input-modality";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { AddButton, AddLine, Folded, Line, Lines, Pick, Refused, Setting } from "../settings";
import { accessOf, fits, keptOf, linkTo, named, newToken, peopleIn, PROVIDERS, shownOf, waysOf, WHO, type Kept, type Way } from "./access";
import { AddForm, Copied, Field, InPlace, Is, Names, OneOf, Text, Toggle, Unread, useWait } from "./settings-parts";
import { useServices } from "./settings-live";
import type { Settings } from "./settings-save";
import { ago, envName, stamp } from "./words";
import { useShownOnce } from "../here";

type Props = { s: Settings };
type Access = NonNullable<EnvironmentPut["access"]>;
const PATH = /^\/[^\s*]*\*?$/;
const ENDS: Partial<Record<Way | "bypass", string>> = { password: "The password stops working, and whoever typed it is out.", link: "The link stops working for everybody who has it.", bypass: "The bypass secret stops working, so tests that send it don't get in." };
const SECRET: Record<"password" | "link" | "bypass", [field: Kept, it: string]> = { password: ["password", "the password"], link: ["token", "the link"], bypass: ["bypass_sha256", "the bypass secret"] };

/** Who can open it. It's asked before the app is, so nobody else even wakes it. */
export function GetsIn({ s }: Props) {
  const { env, service, may, put, desk, kept } = s;
  const where = envName(env.name);
  const own = may.deploy;
  const others = useServices(desk);
  const { busy, no, run } = useWait();
  const [chosen, choose] = useState<Way>();
  const [link, setLink] = useShownOnce<string>("the new link");
  // Without this it lands on the first person's "Don't let them in".
  const [picker, typed] = [useRef<HTMLSpanElement>(null), useRef(false)];
  useLayoutEffect(() => {
    if (typed.current && !chosen && lastInputWasKeyboard()) picker.current?.querySelector("button")?.focus({ preventScroll: true });
    typed.current = !!chosen;
  }, [chosen, picker, typed]);
  const ways = waysOf(env);
  const [now, ...beside] = ways;
  /** The server says which ways there are, and leaves the ones it's told to. */
  const knows = env.link !== undefined;
  /** What another way ends that roll keeps no copy of, so nobody can put it back. An automation goes on, unless anyone may come in. */
  const ending = ways.flatMap((w) => ENDS[w] ?? []);
  const loses = ending.join(" ") || undefined;
  /** What stays beside another way. */
  const along: Access = { ...(env.callers?.length && { callers: env.callers }), ...(env.bypass && { keep: ["bypass_sha256"] }) };

  if (service.run.public === false)
    return (
      <Setting name="Open to nobody outside" hint="It has no address of its own. Only the project's other apps reach it, by its name." control={<button type="button" className="ls-button" onClick={() => desk.visit("settings", { item: "start" })}>Give it one</button>} />
    );

  /** Carried out before it's said, as there's no way back to a password or a link that's gone. A form waits for it, and says itself why not. */
  const change = async (access: Access | null, say: string) => {
    await toDo(`Change who can open ${where}`, () => appsApi.putEnvironment(service.id, env.name, { access }));
    await desk.again();
    kept.keep(say);
  };
  /** Undo can bring back what's known, and what the server keeps. */
  const set = (access: Access | null, say: string) => {
    setLink(undefined);
    if (knows ? keptOf(env).some((k) => !access?.keep?.includes(k)) : ending.length) return change(access, say);
    void put({ access }, say, { was: { access: accessOf(env) }, shown: shownOf(access, knows) });
  };
  const makeLink = async (instead: Access | null, say: string) => {
    const token = newToken();
    choose(undefined);
    await run(async () => {
      await change({ ...instead, token }, say);
      setLink(linkTo(env.url!, token));
    });
  };
  /** One of the ways beside the first, by itself. */
  const end = async (what: Way | "bypass") => {
    if (what === "password" || what === "link" || what === "bypass") {
      const [field, it] = SECRET[what];
      if (await confirmAction(`End ${it}? ${ENDS[what]}`, { action: "End it", danger: true })) void run(() => change(accessOf(env, field), "That way in is closed"));
    } else void run(async () => set({ ...accessOf(env), signed_in: undefined }, "The project's people don't get in any more"));
  };
  const pick = async (to: Way) => {
    if (to === now) return choose(undefined);
    if (to === "named" || to === "password" || to === "apps") return choose(to);
    const says = { anyone: `Let anyone open ${where}?`, project: "Let only this project's people in?", link: `Let only people with a link into ${where}?` }[to];
    const gone = [loses, to === "anyone" && env.bypass && ENDS.bypass].filter(Boolean).join(" ");
    if (gone && !(await confirmAction(`${says} ${gone}`, { action: "Change it", danger: true }))) return;
    if (to === "link") return void makeLink(knows ? along : null, "Only its link lets people in");
    choose(undefined);
    void run(async () => set(to === "project" ? { signed_in: true, ...along } : null, to === "project" ? "People in this project sign in first" : "Anyone can open it"));
  };
  const hint: Record<Way, string> = {
    anyone: "Whoever has its address.",
    project: "They sign in to roll first.",
    named: "They sign in first, and don't need an account here.",
    password: "They type it on a page before the app, and again after 7 days.",
    link: "It lets in whoever has it, so also anybody it's passed on to.",
    apps: "Nobody can open it in a browser.",
  };
  const options = (Object.keys(WHO) as Way[]).filter((w) => w === now || (w === "apps" ? others.length : w === "link" ? env.url : true)).map((w) => [w, WHO[w]] as const);
  return (
    <>
      <Setting
        name="Open to"
        hint={!chosen && now === "link" && env.link === false ? "Nobody gets in until there's a new link." : hint[chosen ?? now]}
        control={
          own ? (
            <span ref={picker}>
              <Pick label="Open to" value={chosen ?? now} options={options} onChange={(w) => void pick(w)} />
            </span>
          ) : (
            <Is>{WHO[now]}</Is>
          )
        }
      >
        {chosen === "named" && <Name close={() => choose(undefined)} under={loses} save={(sso) => set({ ...along, sso }, "They sign in first")} />}
        {chosen === "password" && (
          <InPlace
            verb="Use it"
            under={loses ?? "roll keeps no copy of it. You can't read it here again."}
            close={() => choose(undefined)}
            save={(said) => {
              const no = short(said("password"));
              if (no) return no;
              return change({ ...along, password: said("password") }, "The password lets people in");
            }}
          >
            <Field name="password" says="At least 8 letters or numbers" aria-label="The password" autoFocus wide />
          </InPlace>
        )}
        {chosen === "apps" && <Let others={others} env={env.name} under={loses} close={() => choose(undefined)} save={(caller) => set({ ...along, callers: [caller] }, `Only ${caller.split("/")[0]} gets in`)} />}
        {!chosen && !knows && beside.length > 0 && <p className="ls-under">Also: {beside.map((w) => WHO[w].toLowerCase()).join(", ")}. Choosing another way here ends that too.</p>}
        {busy && (
          <p className="ls-under" role="status">
            One moment…
          </p>
        )}
        {own && !knows && now !== "anyone" && now !== "link" && <p className="ls-under ap-ends">If a link or a bypass secret was also made from a terminal, any change to who gets in ends it. This page can't see whether there is one.</p>}
        {!chosen && now === "named" && <Named s={s} change={(sso, say) => put({ access: { ...accessOf(env), sso } }, say, { was: { access: accessOf(env) }, shown: { sso } })} known={knows || !ending.length} />}
        {!chosen && knows && (beside.length > 0 || env.bypass) && (
          <>
            <p className="ls-under">These get in too:</p>
            <Lines>
              {[...beside, ...(env.bypass ? (["bypass"] as const) : [])].map((w) => {
                const who = w === "bypass" ? "Automations with the bypass secret" : WHO[w];
                return (
                  <Line key={w} remove={own ? () => void end(w) : undefined} label={`Don't let in: ${who.toLowerCase()}`}>
                    <b data-wide>{who}</b>
                    <span className="ls-gap" />
                  </Line>
                );
              })}
            </Lines>
          </>
        )}
        {!chosen && own && ways.includes("password") && (
          <AddForm
            label="Change the password"
            verb="Change it"
            under="Whoever typed the old one has to type the new one."
            save={(said) => {
              const no = short(said("password"));
              if (no) return no;
              return change({ ...accessOf(env, "password"), password: said("password") }, "It's the new password now");
            }}
          >
            <Field name="password" says="The new password" autoFocus wide />
          </AddForm>
        )}
        {!chosen && own && ways.includes("link") && env.url && (
          <button type="button"
            className="ls-button"
            disabled={busy}
            onClick={async () => {
              if (await confirmAction("Make a new link? The one before stops working at once, so whoever still needs to get in has to be sent the new one.", { action: "Make a new one", danger: true })) void makeLink(accessOf(env, "token"), beside.length || now !== "link" ? "The new link lets people in" : "Only its link lets people in");
            }}
          >
            {busy ? "One moment…" : "Make a new link"}
          </button>
        )}
        {no && <Refused {...no} />}
        {link && (
          <div className="ap-once">
            <Copied text={link} />
            <p>Send it to whoever may come in. Copy it now, it isn't shown again.</p>
          </div>
        )}
      </Setting>
      {now !== "anyone" && (knows || now !== "link") && !chosen && (others.length > 0 || !!env.callers?.length) && <Callers s={s} others={others} alone={now === "apps"} password={!knows && ways.includes("password")} set={set} change={change} />}
      {(env.sso || env.signed_in) && (
        <Folded title="Who's signed in now">
          <Inside s={s} />
        </Folded>
      )}
      {env.private && (
        <Folded title="Pages elsewhere that call it" says={env.preflight?.length ? String(env.preflight.length) : undefined}>
          <Names
            may={own}
            name="Paths other sites may ask about"
            hint="A browser asks before a page on another site calls it, and that question can't sign in. On these paths it gets an answer. The call itself still has to get in."
            all={env.preflight ?? []}
            add="Add a path"
            example="/api/*"
            most={20}
            wrong={(v) => (PATH.test(v) ? undefined : "A path such as /api/*, with * only at its end")}
            set={(all) => put({ preflight: all.length ? all : null })}
          />
        </Folded>
      )}
      <Closed s={s} />
    </>
  );
}
const short = (password: string) => (password.length < 8 ? "At least 8 letters or numbers" : password.length > 200 ? "200 letters is the most there is" : undefined);

/** Who may come in, and who says that it's them. */
function Name({ save, close, under }: { save: (sso: Sso) => Promise<void> | void; close: () => void; under?: string }) {
  const [provider, by] = useState<Sso["provider"]>("google");
  return (
    <InPlace
      verb="Let them in"
      under={under}
      close={close}
      save={(said) => {
        const allow = peopleIn(said("who"), provider);
        if (typeof allow === "string") return allow;
        return save({ provider, allow });
      }}
    >
      <Field name="who" says={EXAMPLE[provider]} aria-label="Who" autoFocus wide />
      <span>with</span>
      <Pick label="They sign in with" value={provider} options={PROVIDERS} onChange={by} />
    </InPlace>
  );
}
const EXAMPLE: Record<Sso["provider"], string> = { google: "ada@acme.com, @acme.com", github: "ada@acme.com, org:acme", sso: "@acme.com, group:design@acme.com" };
function Named({ s: { env, may }, change, known }: Props & { change: (sso: Sso, say: string) => void; /** Nothing else would be lost by it. */ known: boolean }) {
  const { provider, allow } = env.sso!;
  const own = may.deploy && known;
  const all = PROVIDERS.filter(([p]) => p === provider || allow.every((x) => fits(x, p)));
  return (
    <>
      <Lines>
        {allow.map((x) => (
          <Line key={x} remove={own && allow.length > 1 ? () => change({ provider, allow: allow.filter((y) => y !== x) }, `${named(x)} doesn't get in any more`) : undefined} label={`Don't let ${named(x)} in`}>
            <b data-wide title={x}>
              {named(x)}
            </b>
            <span className="ls-gap" />
          </Line>
        ))}
      </Lines>
      {own && allow.length < 100 && (
        <AddLine
          hint={EXAMPLE[provider]}
          check={(v) => {
            const more = peopleIn(v, provider);
            return typeof more === "string" ? more : more.every((x) => allow.includes(x)) ? "They get in already" : undefined;
          }}
          add={(v) => change({ provider, allow: [...new Set([...allow, ...(peopleIn(v, provider) as string[])])] }, "They can sign in now")}
        >
          Let somebody else in
        </AddLine>
      )}
      <OneOf name="They sign in with" may={own && all.length > 1} value={provider} options={all} set={(p) => change({ provider: p, allow }, `They sign in with ${PROVIDERS.find(([x]) => x === p)![1]}`)} />
    </>
  );
}

/** A server from before `keep` drops a password that isn't sent with the rest. */
const AGAIN = "roll keeps no copy of the password. What you type here is the password from now on.";
function Let({ others, env, under, close, save, again }: { others: readonly string[]; env: string; under?: string; close: () => void; save: (caller: string, password: string) => Promise<void> | void; /** The password has to be said again to stay. */ again?: boolean }) {
  const [app, pick] = useState(others[0]);
  const [only, set] = useState<"one" | "all">("one");
  return (
    <InPlace
      verb="Let it in"
      under={again ? AGAIN : under}
      close={close}
      save={(said) => {
        const no = again && short(said("password"));
        if (no) return no;
        return save(only === "one" ? `${app}/${env}` : app, said("password"));
      }}
    >
      <Pick label="App" value={app} options={others.map((n) => [n, n] as const)} onChange={pick} />
      <span>from</span>
      <Pick label="From which environment" value={only} options={[["one", `its ${envName(env)}`], ["all", "every environment"]]} onChange={set} />
      {again && <Field name="password" says="The password, once more" />}
    </InPlace>
  );
}
type CallersProps = Props & { others: readonly string[]; /** Nobody else gets in. */ alone: boolean; /** There's one the server drops unless it's said again. */ password: boolean; set: (a: Access | null, say: string) => Promise<void> | void; change: (a: Access | null, say: string) => Promise<void> };
/** Other apps of the project, which show who they are instead of signing in. */
function Callers({ s: { env, service, may }, others, alone, password, set, change }: CallersProps) {
  const [open, setOpen] = useState<boolean>();
  /** Who's to be taken out, once the password is said again. */
  const [out, takeOut] = useState<string>();
  const all = env.callers ?? [];
  const say = (c: string) => {
    const [app, where] = c.split("/");
    return `${app}${where ? ` in ${envName(where)}` : ""}`;
  };
  const without = (c: string) => ({ ...accessOf(env), callers: all.filter((x) => x !== c) });
  return (
    <Setting name={alone ? "Apps that get in" : "Apps that get in too"} hint={all.length ? "They send the token roll gives them as x-roll-caller, made for:" : "An app of this project calls it without signing in."} control={!may.deploy && !all.length && <Is>None</Is>}>
      {all.length > 0 && (
        <>
          <Copied text={`roll-apps:${service.id}/${env.name}`} />
          <Lines>
            {all.map((c) => (
              // The last one is all that lets anybody in.
              <Line key={c} remove={may.deploy && !(alone && all.length === 1) ? () => (password ? takeOut(c) : set(without(c), `${say(c)} doesn't get in any more`)) : undefined} label={`Don't let ${say(c)} in`}>
                <b>{say(c)}</b>
                <span className="ls-gap" />
              </Line>
            ))}
          </Lines>
          {out && (
            <InPlace
              verb={`Take ${say(out)} out`}
              under={AGAIN}
              close={() => takeOut(undefined)}
              save={(said) => {
                const no = short(said("password"));
                if (no) return no;
                return change({ ...without(out), password: said("password") }, `${say(out)} doesn't get in any more`);
              }}
            >
              <Field name="password" says="The password, once more" autoFocus wide />
            </InPlace>
          )}
        </>
      )}
      {may.deploy &&
        !out &&
        all.length < 20 &&
        (open ? (
          <Let
            others={others}
            env={env.name}
            again={password}
            close={() => setOpen(false)}
            save={(c, typed) => {
              const next = { ...accessOf(env), callers: [...new Set([...all, c])] };
              return password ? change({ ...next, password: typed }, `${say(c)} gets in`) : set(next, `${say(c)} gets in`);
            }}
          />
        ) : (
          others.length > 0 && (
            <AddButton autoFocus={open === false} onClick={() => setOpen(true)}>
              Let an app in
            </AddButton>
          )
        ))}
    </Setting>
  );
}

const HOW: Record<Visitor["how"], string> = { github: "GitHub", google: "Google", sso: "their company", roll: "roll" };
/** Read when somebody opens it, and held nowhere but here. */
function Inside({ s: { service, env, may, desk, kept } }: Props) {
  const [all, set] = useState<Visitor[] | "failed">();
  const path = `${envPath(service.id, env.name)}/visitors`;
  const read = useCallback(() => callQuiet<Visitor[]>(path).then(set, () => set("failed")), [path]);
  useEffect(() => void read(), [read]);
  const { no, run } = useWait();
  if (!all) return <Setting hint="One moment…" />;
  if (all === "failed") return <Unread name="Who's signed in now" again={read} />;
  if (!all.length) return <Setting hint="Nobody right now." />;
  const out = (v: Visitor, name: string) =>
    run(async () => {
      await appsApi.endVisit(service.id, env.name, v.id);
      set((was) => (Array.isArray(was) ? was.filter((x) => x.id !== v.id) : was));
      kept.keep(`${name} is signed out`);
    });
  return (
    <Setting hint="Signed out, they can sign in again for as long as they're let in.">
      <Lines>
        {all.map((v) => {
          const name = v.how === "roll" ? desk.who(v.who).name || "Somebody" : v.who;
          return (
            <Line key={v.id}>
              <b data-wide>{name}</b>
              <span title={`Until ${stamp(v.until)}${v.entry ? `. Let in as ${named(v.entry)}` : ""}`}>
                through {HOW[v.how]}
                {v.since && `, ${ago(v.since)}`}
              </span>
              <span className="ls-gap" />
              {may.deploy && (
                <button type="button" className="ls-button" data-quiet onClick={() => void out(v, name)}>
                  Sign out
                </button>
              )}
            </Line>
          );
        })}
      </Lines>
      {all.length === 500 && <p className="ls-under">The newest 500.</p>}
      {no && <Refused {...no} />}
    </Setting>
  );
}

/** Nobody gets the app until it's opened again. */
function Closed({ s: { env, may, put } }: Props) {
  const on = !!env.maintenance;
  return (
    <>
      <Toggle
        may={may.deploy}
        name="Closed for maintenance"
        hint={on ? "Visitors get a page that says so. Deploys go on, and their own addresses still answer." : "Visitors get a page that says so until you open it again."}
        on={on}
        set={async (to) => {
          if (to && env.name === PRODUCTION && !(await confirmAction("Close Production? Visitors get a page instead of the app until somebody opens it again.", { action: "Close it", danger: true }))) return;
          void put({ maintenance: to }, to ? "Visitors read that it's closed" : "It's open again", { was: { maintenance: on && { message: env.maintenance!.message } }, shown: { maintenance: to ? { message: null } : null } });
        }}
      />
      {on && (
        <Text
          may={may.deploy}
          words
          name="What the page says"
          none="This service is down for maintenance. It'll be back soon."
          value={env.maintenance!.message ?? undefined}
          wrong={(v) => (v.length > 500 ? "500 letters is the most there is" : undefined)}
          save={(message) => put({ maintenance: { message } }, undefined, { was: { maintenance: { message: env.maintenance!.message } }, shown: { maintenance: { message } } })}
        />
      )}
    </>
  );
}
