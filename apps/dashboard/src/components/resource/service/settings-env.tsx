import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Link as RouterLink } from "@tanstack/react-router";
import { Eye, EyeOff, Pencil } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type Environment, type EnvironmentDiff, type EnvironmentPut, type LinkKind } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { Face } from "../face";
import { AskAdmins } from "../people";
import { Folded, Line, Lines, Pick, Refused, Setting } from "../settings";
import { CopyValue, ShownValue, useShown } from "../values";
import { fieldName, runsNext, valueOf } from "./model";
import { useCopies, WholeCopy } from "./settings-copies";
import type { Settings } from "./settings-save";
import { AddForm, AddHours, Copied, Field, InPlace, Is, OneOf, sayHours, Toggle, Unread, useWait } from "./settings-parts";
import { goesOn } from "./stopped";
import { envName, sentence } from "./words";
import { useShownOnce } from "../here";

type Props = { s: Settings };

/** What's this environment's alone: its data, what it reads while it runs, and the ways to it from outside. */
export function Its({ s }: Props) {
  const { env, service, may, put } = s;
  const where = envName(env.name);
  const own = { may: may.deploy };
  const web = service.run.type === "web" && !service.run.tcp && !service.run.udp;
  const days = env.log_retention_days ?? 7;
  const scheduled = service.run.type === "cron" || !!service.run.schedules?.length;
  return (
    <>
      {env.ephemeral ? <Preview s={s} /> : env.name !== PRODUCTION && <Data s={s} />}
      {!env.ephemeral && (
        <OneOf
          {...own}
          name="Keep its logs for"
          value={days}
          options={[[7, "7 days"], [30, "30 days"], [90, "90 days"]]}
          set={async (n) => {
            if (n < days && !(await confirmAction(`Keep ${where}'s logs for ${n} days? Older lines are deleted and can't be brought back.`, { action: `Keep ${n} days`, danger: true }))) return;
            void put({ log_retention_days: n as 7 | 30 | 90 }, `${where}'s logs are kept for ${n} days`, { was: { log_retention_days: days as 7 | 30 | 90 }, gone: n < days });
          }}
        />
      )}
      <Rests s={s} />
      {scheduled && <Toggle {...own} name="Run on its schedule" hint="Off, it only runs when somebody starts it." on={env.scheduled !== false} set={(on) => put({ scheduled: on }, on ? "It runs on its schedule" : "It doesn't run by itself", { shown: { scheduled: on ? undefined : false } })} />}
      <Folded title="Values it reads while it runs" says={env.config_version == null ? "None" : undefined}>
        <Live s={s} />
      </Folded>
      <Hook s={s} />
      {!env.ephemeral && <Badge s={s} />}
      <Folded title="What's measured">
        <Toggle {...own} name="Traces" hint="How long each step of a request took, from the next deploy. The app needs OpenTelemetry." on={!!env.traces} set={(traces) => put({ traces })} />
        {web && <Toggle {...own} name="Page speed" hint={<>How fast its pages are for the people who open them.{env.vitals && <button type="button" className="an-link an-after" onClick={() => s.desk.visit("numbers", { show: "speed" })}>See them</button>}</>} on={!!env.vitals} set={(vitals) => put({ vitals })} />}
      </Folded>
      {service.environments.length > 1 && (
        <Folded title="Compare with another environment">
          <Compare s={s} />
        </Folded>
      )}
    </>
  );
}

function Preview({ s }: Props) {
  return (
    <Setting
      name="A preview"
      hint="What previews get, and how long they stay, is set for the whole project."
      control={
        <RouterLink className="ls-button" to="/dashboard/projects/$id/previews" params={{ id: s.desk.project.id }}>
          Preview settings
        </RouterLink>
      }
    />
  );
}

const COPIES: readonly LinkKind[] = ["postgres", "redis", "nosql", "bucket", "stream", "queue", "search"];
/** Whether what's tried here can reach what customers see. */
function Data({ s: { env, service, may, desk } }: Props) {
  const { inventory } = useWorkspace();
  const { busy, no, run } = useWait();
  const where = envName(env.name);
  const links = (service.links ?? []).filter((l) => l.kind !== "service");
  const { data } = env;
  const it = data ? data.branches : [];
  const some = links.some((l) => COPIES.includes(l.kind));
  const copies = useCopies(desk, service, env, !data && may.manage && some);
  const about = (l: (typeof links)[number]): [text: string, wrong?: boolean, why?: string] => {
    if (!data) return [copies.says(l) ?? "Production's own"];
    const same = (x: { kind: string; ref: string }) => x.kind === l.kind && x.ref === l.ref;
    const [copy, failed, out] = [it.find(same), data.failed.find(same), data.left_out.find(same)];
    if (copy?.empty) return ["Its own, and it started empty: Production's is protected"];
    const kept = copy?.masks_kept?.length ? `Hidden as in the database itself: ${copy.masks_kept.join(", ")}.` : undefined;
    if (copy) return [copy.masked ? "A copy, with people's data masked" : "A copy of everything in it", false, kept];
    if (failed) return ["It has no copy", true, sentence(failed.error)];
    if (out) return ["Left out here", false, sentence(out.why)];
    return [COPIES.includes(l.kind) ? "Copied with the next deploy" : "Can't be copied, so it isn't here"];
  };
  /** What runs holds the way to the data it had, so it starts again with the new one. */
  const to = (to: "branch" | "none") =>
    run(async () => {
      await (to === "none" ? toDo(`Use Production's data in ${where}`, () => appsApi.putEnvironment(service.id, env.name, { data: to })) : copies.make());
      if (env.active) await appsApi.redeploy(service.id, env.name);
      await desk.again();
    });
  const open = it.some((b) => !b.masked && !b.empty) || !!data?.failed.length;
  return (
    <Setting
      name="Its data"
      hint={
        data
          ? `${links.length ? "Copies of its own. " : "What you connect gets a copy here. "}Nothing ${where} does reaches what customers see.${open ? " A copy isn't masked, so only admins change things here." : ""}`
          : `Production's own. What's tried here changes what customers see.${some ? " With copies it starts again and uses those." : links.length ? " What it uses can't be copied yet." : ""}`
      }
      control={
        !may.manage ? (
          <Is>{data ? "Copies" : "Production's"}</Is>
        ) : data ? (
          <button type="button"
            className="ls-button"
            disabled={busy}
            onClick={async () => {
              if (await confirmAction(`Use Production's data in ${where}? Its copies are deleted, with everything that was written into them. It starts again, and from then on what ${where} does changes what customers see.`, { action: "Use Production's", danger: true })) void to("none");
            }}
          >
            {busy ? "One moment…" : "Use Production's…"}
          </button>
        ) : (
          (some || !links.length) && (
            <button type="button" className="ls-button" disabled={busy || copies.looking} onClick={() => void to("branch")}>
              {busy ? "Making them…" : "Give it copies"}
            </button>
          )
        )
      }
    >
      {(links.length > 0 || no) && (
        <>
          {no && <Refused {...no} />}
          {busy && !data && <p className="ls-under">This can take a few minutes. You can go on meanwhile.</p>}
          {links.length > 0 && (
            <Lines>
              {links.map((l) => {
                const view = inventory.get(`${l.kind}:${l.ref}`);
                const [text, wrong, why] = about(l);
                const guard = copies.asksFor(l);
                return (
                  <Line key={l.kind + l.ref}>
                    <Face kind={l.kind} logo={view?.logo} size={18} />
                    <b>{view?.name ?? KIND_LABEL[l.kind]}</b>
                    <span className="ls-gap" />
                    <span data-wide data-wrong={wrong || undefined} title={why}>
                      {text}
                      {why && `. ${why}`}
                    </span>
                    {guard && <WholeCopy of={copies} it={guard} busy={busy} />}
                  </Line>
                );
              })}
            </Lines>
          )}
        </>
      )}
    </Setting>
  );
}

/** Friday evening to Monday morning: nobody waits for it then. */
const WEEKEND = ["fri", "19:00", "mon", "07:00"] as const;
/** Off by the clock, as a staging nobody needs at night. */
function Rests({ s: { env, may, put } }: Props) {
  const { pause_schedule: at } = env;
  const all = at?.windows ?? [];
  const set = (windows: typeof all, say: string, timezone = at?.timezone) => put({ pause_schedule: windows.length ? { windows, timezone } : null }, say);
  return (
    <Setting name="Pause it at certain times" hint="It stops, so it costs nothing and nobody gets an answer until it starts again by itself." control={!may.deploy && !all.length && <Is>Off</Is>}>
      {(all.length > 0 || may.deploy) && (
        <>
          {all.length > 0 && (
            <Lines>
              {all.map((w) => (
                <Line key={w.from + w.to} remove={may.deploy ? () => set(all.filter((x) => x !== w), "It runs in those hours again") : undefined} label="Remove these hours">
                  <b>{sayHours(w)}</b>
                  <span className="ls-gap" />
                  <span className="ls-less">{at?.timezone ?? "UTC"}</span>
                </Line>
              ))}
            </Lines>
          )}
          {may.deploy && all.length < 14 && <AddHours first={WEEKEND} add={(w, timezone) => set([...all, w], `It rests from ${sayHours(w)}`, at?.timezone ?? timezone)}>Add hours</AddHours>}
        </>
      )}
    </Setting>
  );
}

type Config = Record<string, unknown>;
const KEY = /^[A-Za-z0-9_.-]{1,128}$/;
/** What was typed: a number, a switch or a list where it reads as one, words otherwise. */
const typed = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
};
const textOf = (v: unknown) => (typeof v === "string" && typed(v) === v ? v : JSON.stringify(v, null, 2));

/** Its live values. Stored contents: read when this is opened by who may, kept nowhere but here, and shown one at a time. */
function Live({ s }: Props) {
  const { service, env, may, written, desk } = s;
  const [now, set] = useState<Config | "failed">();
  const [changing, change] = useState<string>();
  const shown = useShown();
  const { busy, no, run } = useWait();
  const path = envPath(service.id, env.name);
  const opens = may.values;
  const read = useCallback(() => (opens ? callQuiet<Environment>(path).then((e) => set(e.config ?? {}), () => set("failed")) : undefined), [path, opens]);
  useEffect(() => void read(), [read]);
  if (!opens)
    return (
      <Setting hint="The app reads these while it runs, so a change counts at once.">
        <p className="ap-only">
          Only admins open them. <AskAdmins environment={{ name: env.name }} />
        </p>
      </Setting>
    );
  if (!now) return <Setting hint="One moment…" />;
  if (now === "failed") return <Unread name="Its values" again={read} />;
  const names = Object.keys(now).sort();
  const save = (all: Config, say: string) => {
    shown.hide();
    void written(({ config }: { config: Config | null }) => set(config ?? {}), { config: Object.keys(all).length ? all : null }, { config: names.length ? now : null }, say);
  };
  const renew = async () => {
    if (await goesOn(env.name, "Make a new address for Production's values? The app hears it at its next deploy. The one it has works until then.", "Make a new one")) await run(() => toDo("Make a new address for its values", () => appsApi.rotateConfig(service.id, env.name)).then(() => desk.again()));
  };
  const first = env.config_version == null;
  const old = !!env.config_rotated_at && !!env.active && env.active.created_at < env.config_rotated_at;
  return (
    <>
      <Setting
        hint={
          <>
            As a switch or a banner: the app asks <code>$ROLL_CONFIG_URL</code> for them, so a change counts at once, without a deploy.{first && " The first ones need a deploy, so the app knows where to ask."}
          </>
        }
      >
        {names.length > 0 && (
          <Lines>
            {names.map((k) =>
              changing === k ? (
                <li key={k} className="ap-inline">
                  <Value name={k} was={textOf(now[k])} save={(v) => save({ ...now, [k]: v }, `${k} changed`)} close={() => change(undefined)} />
                </li>
              ) : (
                <Row key={k} name={k}>
                  <button type="button" className="sk-button sk-icon" title={shown.now?.at === k ? "Cover it" : "Show it"} aria-label={`${shown.now?.at === k ? "Cover" : "Show"} ${k}`} aria-pressed={shown.now?.at === k} onClick={() => (shown.now?.at === k ? shown.hide() : shown.show(k, textOf(now[k])))}>
                    {shown.now?.at === k ? <EyeOff /> : <Eye />}
                  </button>
                  <CopyValue label={`Copy ${k}`} load={async () => textOf(now[k])} />
                  {may.deploy && (
                    <button type="button" className="sk-button sk-icon" title="Change it" aria-label={`Change ${k}`} onClick={() => (shown.hide(), change(k))}>
                      <Pencil />
                    </button>
                  )}
                  {may.deploy && (
                    <button type="button"
                      className="ls-button"
                      data-quiet
                      onClick={() => {
                        const { [k]: _, ...rest } = now;
                        save(rest, `${k} is gone`);
                      }}
                    >
                      Remove
                    </button>
                  )}
                  <ShownValue of={shown} at={k} />
                </Row>
              ),
            )}
          </Lines>
        )}
        {may.deploy && names.length < 200 && (
          <AddForm
            label={names.length ? "Add another" : "Add one"}
            under="true, 12 and lists are read as what they are. Anything else is text."
            save={(said) => {
              const k = said("key");
              if (!KEY.test(k)) return "Letters, numbers, dots, dashes and underscores";
              if (k in now) return `There's a ${k} already`;
              save({ ...now, [k]: typed(said("value")) }, `${k} is there`);
            }}
          >
            <Field name="key" says="new_checkout" aria-label="Its name" autoFocus />
            <Field name="value" says="true" aria-label="What it is" />
          </AddForm>
        )}
      </Setting>
      {!first && may.deploy && (
        <Setting
          name="The address it asks"
          hint={old ? `There's a new one. What runs still uses the one before, which works until the next deploy.${runsNext(desk.app.pending.value)}` : "It's secret, and only the app has it. If somebody else saw it, make a new one."}
          control={
            <button type="button" className="ls-button" disabled={busy || !!desk.app.acting} onClick={() => void (old ? desk.act.again() : renew())}>
              {busy ? "One moment…" : old ? "Deploy again" : "Make a new one"}
            </button>
          }
        >
          {no && <Refused {...no} />}
        </Setting>
      )}
    </>
  );
}
const Row = ({ name, children }: { name: string; children: ReactNode }) => (
  <li className="ls-line ap-kept">
    <code data-wide>{name}</code>
    <span className="ls-gap" />
    {children}
  </li>
);
const Value = ({ name, was, save, close }: { name: string; was: string; save: (v: unknown) => void; close: () => void }) => (
  <InPlace
    verb="Save"
    close={close}
    save={(said) => {
      if (said("value") !== was) save(typed(said("value")));
    }}
  >
    <code>{name}</code>
    <textarea name="value" aria-label={`What ${name} is`} rows={Math.min(10, was.split("\n").length + 1)} defaultValue={was} autoFocus autoComplete="off" spellCheck={false} />
  </InPlace>
);

/** An address that deploys it, for what can't sign in. It's told once. */
function Hook({ s: { service, env, may, desk, kept } }: Props) {
  const [made, set] = useShownOnce<string>("the new address");
  const { busy, no, run } = useWait();
  if (!may.manage) return null;
  const where = envName(env.name);
  const { kind } = service.source;
  const make = async () => {
    if (env.hook && !(await confirmAction("Make a new address? The one before stops working at once, so whatever calls it has to be told.", { action: "Make a new one", danger: true }))) return;
    void run(async () => {
      const url = await toDo(`Make ${where}'s deploy address`, () => appsApi.createHook(service.id, env.name));
      set(url, { name: `${where}'s deploy address`, end: () => appsApi.removeHook(service.id, env.name).then(() => desk.again()) });
      await desk.again();
    });
  };
  return (
    <Setting
      name="Deploy address"
      hint={kind === "git" ? `As the repository's push webhook it deploys ${where} at once, instead of within five minutes.` : `Whoever calls it deploys ${where}, as a CI or a registry does. No account is needed, so it's a secret.`}
      control={
        <>
          {env.hook && (
            <button type="button"
              className="ls-button"
              data-quiet
              disabled={busy}
              onClick={async () => {
                if (!(await confirmAction("Remove the address? Whatever calls it can't deploy any more.", { action: "Remove it", danger: true }))) return;
                void run(async () => {
                  await appsApi.removeHook(service.id, env.name);
                  set(undefined);
                  await desk.again();
                  kept.keep("The address is gone");
                });
              }}
            >
              Remove
            </button>
          )}
          <button type="button" className="ls-button" disabled={busy} onClick={() => void make()}>
            {busy ? "One moment…" : env.hook ? "Make a new one" : "Make one"}
          </button>
        </>
      }
    >
      {no && <Refused {...no} />}
      {made && (
        <div className="ap-once">
          <Copied text={made} />
          <p>Copy it now, it isn't shown again.</p>
        </div>
      )}
    </Setting>
  );
}

function Badge({ s: { service, env, may, put } }: Props) {
  const url = env.badge_url;
  return (
    <>
      <Toggle may={may.deploy} name="Badge" hint="A small picture of how its last deploy went, for a README. Anyone can see it." on={!!url} set={(badge) => put({ badge }, badge ? "The badge is there" : "The badge is gone", { was: { badge: !badge }, shown: { badge_url: badge ? "" : undefined } })} />
      {url && (
        <Setting>
          <div className="ap-badge">
            <img src={url} alt={`${service.name} in ${envName(env.name)}`} />
            <Copied text={`![${service.name}](${url})`} />
          </div>
        </Setting>
      )}
    </>
  );
}

/** A list is how many there are of it, a page whose it is. */
function say(field: string, v: unknown, other: unknown): string {
  if (field.startsWith("pages.")) return v ? "your own" : "roll's";
  if (typeof v === "boolean" || (v == null && typeof other === "boolean")) return v ? "on" : "off";
  const all = field === "redirects" && typeof v === "string" ? v.split("\n").filter((l) => l.trim()) : v;
  if (Array.isArray(all)) return all.length ? String(all.length) : "none";
  return v == null ? "none" : (valueOf(field, v) ?? "set");
}
/** What isn't the same in two of them. A page somebody wrote comes with it, so it's held here and nowhere else. */
function Compare({ s }: Props) {
  const { service, env, may, own, put, act, desk } = s;
  const others = service.environments.filter((e) => e.name !== env.name).map((e) => e.name);
  const [from, pick] = useState(others.includes(PRODUCTION) ? PRODUCTION : others[0]);
  const [diff, set] = useState<EnvironmentDiff | "failed">();
  const read = useCallback(() => {
    set(undefined);
    return appsApi.diff(service.id, env.name, from).then(set, () => set("failed"));
  }, [service.id, env.name, from]);
  useEffect(() => void read(), [read]);
  const theirs = envName(from);
  const take = async ({ field, from: x, put: to }: EnvironmentDiff["settings"][number]) => {
    const said = `${fieldName(field)}: as in ${theirs}`;
    const [, run] = field.split(/^run\./);
    // The server hands over the page itself, which isn't here to put back.
    if (field.startsWith("pages.")) await act(() => appsApi.putEnvironment(service.id, env.name, to), said, `Change "${fieldName(field)}" in ${envName(env.name)}`);
    else if (run) await put(to, said, { was: { run: { [run]: own[run as keyof typeof own] ?? null } } as EnvironmentPut, shown: { run: { ...own, [run]: x ?? undefined } as typeof env.run } });
    else if (field === "hsts") await put(to, said, { was: { hsts: env.hsts === null ? false : (env.hsts ?? null) }, shown: { hsts: (x as typeof env.hsts) ?? null } });
    else await put(to, said);
    void read();
  };
  const vars = typeof diff === "object" ? diff.variables.missing.length + diff.variables.extra.length + (diff.variables.differ?.length ?? 0) : 0;
  return (
    <Setting control={others.length > 1 && <Pick label="Compare with" value={from} options={others.map((e) => [e, envName(e)] as const)} onChange={pick} />} hint={`Where it isn't the same as ${theirs}.`}>
      {diff === "failed" ? (
        <Unread name="" again={read} />
      ) : !diff ? (
        <p className="ls-under">One moment…</p>
      ) : (
        <Lines>
          {!diff.settings.length && !vars && (
            <Line>
              <span>Its settings and variables are the same.</span>
            </Line>
          )}
          {vars > 0 && (
            <Line>
              <b>Variables</b>
              <span data-wide>{vars === 1 ? "one isn't the same" : `${vars} aren't the same`}</span>
              <span className="ls-gap" />
              <button type="button" className="ls-button" data-quiet onClick={() => desk.visit("variables")}>
                See them
              </button>
            </Line>
          )}
          {diff.settings.map((x) => (
            <Line key={x.field}>
              <b data-wide>{fieldName(x.field)}</b>
              <span data-wide>
                {say(x.field, x.to, x.from)} here, {say(x.field, x.from, x.to)} there
              </span>
              <span className="ls-gap" />
              {(x.field === "approvals" ? may.manage : may.deploy) && (
                <button type="button" className="ls-button" data-quiet onClick={() => void take(x)}>
                  Use {theirs}'s
                </button>
              )}
            </Line>
          ))}
        </Lines>
      )}
    </Setting>
  );
}
