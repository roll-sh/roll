import { useState } from "react";
import { appsApi, type Push, type PushState, type Reset, type Run, type Sidecar } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { Face } from "../face";
import { read } from "../pasted";
import { AddButton, Folded, Line, Lines, Pick, Setting } from "../settings";
import type { Desk } from "./desk";
import type { Settings } from "./settings-save";
import { At } from "./parts";
import { Ask, Field, InPlace, Is } from "./settings-parts";
import { ago, envName, memory, sentence, stamp } from "./words";

type Props = { s: Settings };
const count = new Intl.NumberFormat("en-US");
/** What Kafka takes as a topic or a group. */
const KAFKA = /^[A-Za-z0-9._-]{1,249}$/;
const VARIABLE = /^[A-Za-z_][A-Za-z0-9_]*$/;
type Kind = "stream" | "queue" | "redis";

/** What's on the project's canvas that work can come from, by name. */
function usePlaced({ project }: Desk, ...kinds: Kind[]) {
  const { inventory } = useWorkspace();
  return project.resources.flatMap((r) => (kinds.some((k) => k === r.kind) ? [{ kind: r.kind as Kind, ref: r.ref, name: inventory.get(`${r.kind}:${r.ref}`)?.name ?? KIND_LABEL[r.kind as Kind] }] : []));
}

/** What gives it something to do, besides somebody asking. */
export function Work({ s }: Props) {
  return s.service.run.type === "worker" ? <Follows s={s} /> : <Pushes s={s} />;
}

type Scale = NonNullable<Run["scale"]>;
const JOBS = [["sidekiq", "Sidekiq"], ["bullmq", "BullMQ"], ["celery", "Celery"], ["list", "A list"]] as const;
/** What a worker follows, in the words its form has. */
function followed(x: Scale, placed: ReturnType<typeof usePlaced>) {
  const at = (kind: Kind, ref: string) => ({ kind, name: placed.find((p) => p.kind === kind && p.ref === ref)?.name ?? KIND_LABEL[kind] });
  if (x.stream) return { ...at("stream", x.stream), of: `group ${x.group}` };
  if (x.vhost) return { ...at("queue", x.vhost), of: `queue ${x.queue}` };
  const job = JOBS.find(([k]) => x[k]);
  if (x.redis && job) return { ...at("redis", x.redis), of: `${job[0] === "list" ? "list" : job[1]} ${x[job[0]]}${x.due ? ", with what's due" : ""}` };
  return { kind: undefined, name: x.metric ?? "", of: x.sum ? "added up" : "" };
}

/** A worker that grows with what waits for it. */
function Follows({ s }: Props) {
  const { service, env, may, start, desk } = s;
  const [open, set] = useState(false);
  const placed = usePlaced(desk, "stream", "queue", "redis");
  const { scale, min_instances: min } = service.run;
  const it = scale && followed(scale, placed);
  const waits = env.scaling?.backlog;
  return (
    <Setting
      name="More of them when more waits"
      hint={scale ? "Within what's set under Size." : "It can follow a stream, a queue or a number of its own, and start more instances while there's work left."}
      control={may.service ? !scale && !open && <button type="button" className="ls-button" onClick={() => set(true)}>Follow something</button> : !scale && <Is>Off</Is>}
    >
      {it && !open && (
        <>
          <Lines>
            <Line remove={may.service ? () => start({ scale: null, ...(!min && { min_instances: 1 }) }, `It always runs ${min || 1}`) : undefined} label="Stop following it">
              {it.kind && <Face kind={it.kind} size={18} />}
              <b data-wide>{it.name}</b>
              <span data-wide>{it.of}</span>
              <span className="ls-gap" />
              <span className="ls-less">one for every {count.format(scale.per_instance ?? 1000)}</span>
              {may.service && (
                <button type="button" className="ls-button" data-quiet aria-label="Change what it follows" onClick={() => set(true)}>
                  Change
                </button>
              )}
            </Line>
          </Lines>
          {waits != null && <p className="ls-under">{waits ? `${count.format(waits)} ${waits === 1 ? "waits" : "wait"} now, which is work for ${env.scaling!.wanted}.` : "Nothing waits now."}</p>}
        </>
      )}
      {open && <Follow placed={placed} was={scale} close={() => set(false)} save={(next) => start({ scale: next, ...(next.metric && !min && { min_instances: 1 }) }, "It follows its work")} />}
    </Setting>
  );
}
function Follow({ placed, was, close, save }: { placed: ReturnType<typeof usePlaced>; was: Scale | undefined; close: () => void; save: (to: Scale) => void }) {
  const [at, pick] = useState(was?.stream ? `stream:${was.stream}` : was?.vhost ? `queue:${was.vhost}` : was?.redis ? `redis:${was.redis}` : was || !placed.length ? "own" : `${placed[0].kind}:${placed[0].ref}`);
  const [job, kind] = useState<(typeof JOBS)[number][0]>(JOBS.find(([k]) => was?.[k])?.[0] ?? "sidekiq");
  const [from, ref] = at.split(/:(.*)/) as [Kind | "own", string];
  return (
    <InPlace
      verb={was ? "Save" : "Follow it"}
      close={close}
      under={from === "own" && "It needs one instance that always runs, to report it."}
      save={(said) => {
        const [name, per_instance] = [said("name"), Number(said("per"))];
        if (!name) return "Say which one";
        if (from === "stream" && !KAFKA.test(name)) return "A group has letters, numbers, dots, dashes and underscores";
        save({ ...(from === "stream" ? { stream: ref, group: name } : from === "queue" ? { vhost: ref, queue: name } : from === "redis" ? { redis: ref, [job]: name, ...(job === "sidekiq" && said("due") && { due: true }) } : { metric: name, ...(said("sum") && { sum: true }) }), per_instance });
      }}
    >
      <Ask what="What it follows">
        <Pick label="What it follows" value={at} options={[...placed.map((p) => [`${p.kind}:${p.ref}`, `${p.name}, ${KIND_LABEL[p.kind]}`] as const), ["own", "A number it reports"] as const]} onChange={pick} />
      </Ask>
      {from === "redis" && (
        <Ask what="Its jobs are">
          <Pick label="Its jobs are" value={job} options={JOBS} onChange={kind} />
        </Ask>
      )}
      <Ask what={from === "stream" ? "Group" : from === "own" ? "Its name" : job === "list" && from === "redis" ? "Key" : "Queue"}>
        <Field key={from + job} name="name" says={{ stream: "billing", queue: "jobs", redis: "default", own: "queue_depth" }[from]} defaultValue={from === "stream" ? was?.group : from === "queue" ? was?.queue : from === "redis" ? was?.[job] : was?.metric} />
      </Ask>
      <Ask what="One for every">
        <Field key={from} name="per" says="1000" type="number" min={1} max={1e9} defaultValue={was?.per_instance ?? (from === "own" ? 10 : 1000)} required />
      </Ask>
      {from === "redis" && job === "sidekiq" && (
        <label className="ap-check">
          <input type="checkbox" name="due" value="1" defaultChecked={was?.due} />
          Count scheduled and retried jobs whose time has come
        </label>
      )}
      {from === "own" && (
        <label className="ap-check">
          <input type="checkbox" name="sum" value="1" defaultChecked={was?.sum} />
          Add up what each instance reports
        </label>
      )}
    </InPlace>
  );
}

/** A stream's records, sent to a path of it. */
function Pushes({ s }: Props) {
  const { service, env, may, start, desk } = s;
  const all = service.run.push ?? [];
  const [open, set] = useState<number>();
  const placed = usePlaced(desk, "stream");
  const { value: states } = useKnown<PushState[]>(all.length ? `${envPath(service.id, env.name)}/push` : null, { every: 15_000, read: () => appsApi.pushStates(service.id, env.name) });
  const lasting = service.environments.filter((e) => !e.ephemeral).map((e) => e.name);
  const put = (next: Push[], say: string) => start({ push: next.length ? next : null }, say);
  const save = (i: number) => (rule: Push) => put(all[i] ? all.map((x, j) => (j === i ? rule : x)) : [...all, rule], `${rule.path} gets ${rule.topic}`);
  const form = (i: number) => <Send key={i} placed={placed} was={all[i]} here={env.name} environments={lasting} close={() => set(undefined)} save={save(i)} />;
  return (
    <Setting
      name="A stream's records"
      hint={placed.length || all.length ? "Each new one is sent to a path of the app. It answers 200 when it took it, and gets it again when it didn't." : "With a stream in this project, each new record can be sent to a path of the app."}
      control={!all.length && (!may.service || !placed.length) && <Is>None</Is>}
    >
      {(all.length > 0 || (may.service && placed.length > 0)) && (
        <>
          {all.length > 0 && (
            <Lines>
              {all.map((x, i) => {
                const where = x.environment ?? PRODUCTION;
                const state = where === env.name ? states?.find((y) => y.stream === x.stream && y.topic === x.topic && y.group === x.group && y.path === x.path) : undefined;
                if (open === i)
                  return (
                    <li key={i} className="ap-inline">
                      {form(i)}
                    </li>
                  );
                return (
                  <Line key={i} remove={may.service ? () => put(all.filter((y) => y !== x), `${x.path} doesn't get ${x.topic} any more`) : undefined} label={`Stop sending ${x.topic}`}>
                    <Face kind="stream" size={18} />
                    <b data-wide>{x.topic}</b>
                    <span>to</span>
                    <code data-wide>{x.path}</code>
                    <span className="ls-gap" />
                    {where !== env.name ? <span className="ap-delivered">In {envName(where)}</span> : state && <Stands of={state} />}
                    {may.service && (
                      <button type="button" className="ls-button" data-quiet aria-label={`Change where ${x.topic} goes`} onClick={() => set(i)}>
                        Change
                      </button>
                    )}
                  </Line>
                );
              })}
            </Lines>
          )}
          {may.service && all.length < 4 && placed.length > 0 && (open === all.length ? form(all.length) : <AddButton onClick={() => set(all.length)}>Send a topic</AddButton>)}
        </>
      )}
    </Setting>
  );
}
function Stands({ of: { off, failing_since, last_error, lag, delivered, last_delivered_at: last, dead_lettered } }: { of: PushState }) {
  if (off) return <span className="ap-delivered">Off: {off}</span>;
  if (failing_since)
    return (
      <span className="ap-delivered" data-wrong title={last_error}>
        Not taken since {stamp(failing_since)}
        {last_error && `. ${sentence(last_error)}`}
      </span>
    );
  // Without a count of what waits, nobody could tell.
  const waits = lag != null && (lag ? `${count.format(lag)} ${lag === 1 ? "waits" : "wait"}` : "Nothing waits");
  return (
    <span className="ap-delivered" title="The counts begin again when roll's server restarts.">
      {[waits, dead_lettered > 0 && `${count.format(dead_lettered)} put aside`, delivered > 0 && `${count.format(delivered)} sent`].filter(Boolean).join(", ")}
      {last && (
        <>
          , the last <At ms={last}>{ago(last)}</At>
        </>
      )}
    </span>
  );
}
const SIGNED = [["key", "CRON_SECRET, as a bearer token"], ["oidc", "roll's identity for this app"]] as const;
function Send({ placed, was, here, environments, close, save }: { placed: ReturnType<typeof usePlaced>; was: Push | undefined; here: string; environments: string[]; close: () => void; save: (rule: Push) => void }) {
  const [stream, pick] = useState(was?.stream ?? placed[0]?.ref ?? "");
  const [where, go] = useState(was?.environment ?? (was || !environments.includes(here) ? PRODUCTION : here));
  const [auth, sign] = useState<"key" | "oidc">(was?.auth ?? "key");
  // One whose stream isn't on the canvas any more is still what it says.
  const streams = placed.some((p) => p.ref === stream) ? placed : [...placed, { ref: stream, name: KIND_LABEL.stream }];
  return (
    <InPlace
      verb={was ? "Save" : "Send it"}
      close={close}
      save={(said) => {
        const [topic, group, path, dead] = ["topic", "group", "path", "dead"].map(said);
        if (![topic, group, ...(dead ? [dead] : [])].every((x) => KAFKA.test(x))) return "Topics and groups have letters, numbers, dots, dashes and underscores";
        if (!/^\/\S*$/.test(path)) return "A path starts with /";
        if (dead === topic) return "What isn't taken goes to another topic than this one";
        const { dead_letter: _, max_attempts, auth: _auth, environment: _where, ...rest } = was ?? ({} as Partial<Push>);
        save({ ...rest, stream, topic, group, path, ...(where !== PRODUCTION && { environment: where }), ...(dead && { dead_letter: dead, ...(max_attempts && { max_attempts }) }), ...(auth === "oidc" && { auth }) });
      }}
    >
      {streams.length > 1 && (
        <Ask what="Stream">
          <Pick label="Stream" value={stream} options={streams.map((p) => [p.ref, p.name] as const)} onChange={pick} />
        </Ask>
      )}
      <Ask what="Topic">
        <Field name="topic" says="orders" defaultValue={was?.topic} autoFocus />
      </Ask>
      <Ask what="Goes to">
        <Field name="path" says="/events" defaultValue={was?.path} />
      </Ask>
      <Ask what="Read as group">
        <Field name="group" says="web" defaultValue={was?.group} />
      </Ask>
      {environments.length > 1 && (
        <Ask what="In">
          <Pick label="In" value={where} options={environments.map((e) => [e, envName(e)] as const)} onChange={go} />
        </Ask>
      )}
      <Ask what="If it's refused">
        <Field name="dead" says="Tried until it's taken, or a topic to put it in" defaultValue={was?.dead_letter} />
      </Ask>
      <Ask what="Signed with">
        <Pick label="Signed with" value={auth} options={SIGNED} onChange={sign} />
      </Ask>
    </InPlace>
  );
}

/** Other containers that start and stop with each instance, as a proxy to a database. */
export function Besides({ s }: Props) {
  const { service, may, start } = s;
  const all = service.run.sidecars ?? [];
  const [open, set] = useState<number>();
  const put = (next: Sidecar[], say: string) => start({ sidecars: next.length ? next : null } as Reset<Run>, say);
  const form = (i: number) => <Beside key={i} was={all[i]} taken={all.filter((_, j) => j !== i).map((x) => x.name)} close={() => set(undefined)} save={(x) => put(all[i] ? all.map((y, j) => (j === i ? x : y)) : [...all, x], `${x.name} runs beside it from the next deploy`)} />;
  return (
    <Folded title="What runs beside it" says={all.length ? undefined : "Nothing"}>
      <Setting hint="Another container in each instance, as a proxy or a collector. The app reaches it at localhost.">
        {all.length > 0 && (
          <Lines>
            {all.map((x, i) =>
              open === i ? (
                <li key={x.name} className="ap-inline">
                  {form(i)}
                </li>
              ) : (
                <Line key={x.name} remove={may.service ? () => put(all.filter((y) => y !== x), `${x.name} is gone from the next deploy`) : undefined} label={`Remove ${x.name}`}>
                  <b>{x.name}</b>
                  <code data-wide title={x.image}>
                    {x.image}
                  </code>
                  <span className="ls-gap" />
                  <span className="ls-less">
                    {x.cpu ?? 0.25} CPU, {memory(x.memory_mb ?? 128)}
                  </span>
                  {may.service && (
                    <button type="button" className="ls-button" data-quiet aria-label={`Change ${x.name}`} onClick={() => set(i)}>
                      Change
                    </button>
                  )}
                </Line>
              ),
            )}
          </Lines>
        )}
        {may.service && all.length < 4 && (open === all.length ? form(all.length) : <AddButton onClick={() => set(all.length)}>Add one</AddButton>)}
      </Setting>
    </Folded>
  );
}
function Beside({ was, taken, close, save }: { was: Sidecar | undefined; taken: string[]; close: () => void; save: (x: Sidecar) => void }) {
  return (
    <InPlace
      verb={was ? "Save" : "Add"}
      close={close}
      under="Everybody who can look here sees its settings. Keep a secret as a variable, and name it here."
      save={(said) => {
        const [name, image, command] = [said("name").toLowerCase(), said("image"), said("command")];
        const variables = said("variables").split(/[\s,]+/).filter(Boolean);
        const { given, wrong } = read(said("env"));
        if (!/^[a-z0-9-]{1,20}$/.test(name)) return "A name has small letters, numbers and dashes, up to 20";
        if (taken.includes(name)) return `There's a ${name} already`;
        if (!image || /\s/.test(image)) return "An image such as otel/opentelemetry-collector:0.115.0";
        const odd = variables.find((v) => !VARIABLE.test(v));
        if (odd) return `${odd} isn't a variable's name`;
        if (wrong.length) return wrong[0] + ", in its settings";
        if (given.some((g) => g.value.includes("\n"))) return "A setting is one line";
        save({ name, image, ...(command && { command }), ...(given.length && { env: Object.fromEntries(given.map((g) => [g.key, g.value])) }), ...(variables.length && { variables }), cpu: Number(said("cpu")), memory_mb: Number(said("memory")) });
      }}
    >
      <Ask what="Name">
        <Field name="name" says="db-proxy" defaultValue={was?.name} autoFocus />
      </Ask>
      <Ask what="Image">
        <Field name="image" says="otel/opentelemetry-collector:0.115.0" defaultValue={was?.image} />
      </Ask>
      <Ask what="Command">
        <Field name="command" says="The image's own" defaultValue={was?.command} />
      </Ask>
      <Ask what="Variables it gets">
        <Field name="variables" says="DATABASE_URL, REDIS_URL" defaultValue={was?.variables?.join(", ")} />
      </Ask>
      <Ask what="Settings">
        <textarea name="env" rows={Math.max(2, Object.keys(was?.env ?? {}).length)} aria-label="Settings" placeholder="LOG_LEVEL=info" defaultValue={Object.entries(was?.env ?? {}).map(([k, v]) => `${k}=${v}`).join("\n")} autoComplete="off" spellCheck={false} />
      </Ask>
      <Ask what="CPU">
        <Field name="cpu" says="0.25" type="number" min={0.1} max={2} step={0.05} defaultValue={was?.cpu ?? 0.25} required />
      </Ask>
      <Ask what="Memory in MB">
        <Field name="memory" says="128" type="number" min={64} max={4096} defaultValue={was?.memory_mb ?? 128} required />
      </Ask>
    </InPlace>
  );
}
