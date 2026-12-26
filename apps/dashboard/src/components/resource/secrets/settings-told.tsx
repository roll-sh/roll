import { Fragment, useState } from "react";
import { ExternalLink } from "lucide-react";
import { Picker } from "@/components/agents/ui/picker";
import { useShownOwner } from "@/components/agents/use-connection";
import { confirmAction } from "@/components/confirm-dialog";
import { usePeople } from "@/components/secrets/people";
import { codeApi, type LeakScan } from "@/lib/code-api";
import { blobHref, changesetHref } from "@/components/repo/paths";
import { useLeaveGuard } from "@/lib/drafts";
import { createIntegrationsApi, type ChatInstall, type ChatPlatform } from "@/lib/integrations-api";
import { useKnown } from "@/lib/known";
import { call } from "@/lib/roll-api";
import type { AuditVerification, SecretsNotification, Sink, SinkFormat } from "@/lib/secrets-api";
import { FAMILIES, type Family } from "@/lib/secrets-events";
import { kindsLabel, notifyBody, notifyProblem, type NotifyTarget } from "@/lib/secrets-notify";
import { agoMs } from "@/lib/time";
import { Switch } from "@/components/agents/ui/switch";
import { usePageAddress } from "../address";
import { AddButton, Line, Lines, Pick, Setting } from "../settings";
import { idOf, read } from "./data";
import { Once } from "./let-in";
import { Cancel, Form, Reading, type Desk } from "./settings-desk";
import { WhyLine } from "./raw";
import { brokenSays, plainly } from "./reason";
import { useWho } from "./who";
import { many, upper, when } from "./words";
import { useShownOnce } from "../here";

const why = (e: unknown) => (e instanceof Error ? e.message : String(e));
type Install = ChatInstall & { platform: ChatPlatform };
/** The chats this person's owner connected; none where that can't be read. */
function useInstalls(): Install[] {
  const owner = useShownOwner()?.owner;
  return (
    useKnown<Install[]>(owner ? `/v1/code/owners/${owner}/integrations#chats` : null, {
      read: async () => {
        const i = await createIntegrationsApi(call).list(owner!);
        return [...i.slack.installs.map((x) => ({ ...x, platform: "slack" as const })), ...i.discord.installs.map((x) => ({ ...x, platform: "discord" as const }))];
      },
    }).value ?? []
  );
}

/** Who hears of it when something happens. Names only, never a value. */
export function Told({ desk }: { desk: Desk }) {
  const { of, api, kept, base } = desk;
  const { me } = usePeople();
  const who = useWho();
  const installs = useInstalls();
  const told = useKnown<SecretsNotification[]>(`${base}/notifications`, { read: () => read(`${base}/notifications`) });
  const [adding, setAdding] = useState(false);
  const [families, setFamilies] = useState<Family[]>([]);
  const [env, setEnv] = useState("");
  const [where, setWhere] = useState("email");
  const [channel, setChannel] = useState("");
  const [wrong, setWrong] = useState("");
  const picked = installs.find((i) => i.id === where);
  const target: NotifyTarget = picked ? { kind: picked.platform, install: picked.id, channel } : { kind: "email" };
  const place = (n: SecretsNotification) => {
    const c = "slack" in n.channel ? n.channel.slack : "discord" in n.channel ? n.channel.discord : undefined;
    if (!c) return n.user === me ? "Your email" : `${who(n.user)}'s email`;
    return `${"slack" in n.channel ? "Slack" : "Discord"}, ${installs.find((i) => i.id === c.install)?.team_name ?? "another workspace"}`;
  };
  const close = () => (setAdding(false), setFamilies([]), setChannel(""), setWrong(""));
  const add = async () => {
    const choice = { families, environment: env || undefined, target };
    const no = notifyProblem(choice);
    if (no) return setWrong(no);
    try {
      const n = await api.notify(notifyBody(choice));
      close();
      kept.keep("Saved", () => void kept.save(() => api.stopNotification(n.id).finally(told.again), { say: "Undone" }));
    } catch (e) {
      setWrong(why(e));
    }
    void told.again();
  };
  return (
    <Setting name="When something happens" hint="It says what and where, never a value.">
      <Lines>
        <Reading of={told} what="who is told" />
        {told.value?.map((n) => (
          <Line key={n.id} label={`Stop telling ${place(n)}`} remove={() => void kept.save(() => api.stopNotification(n.id).finally(told.again), { say: "Removed", undo: n.user === me ? () => api.notify({ ...(n.kinds.length && { kinds: n.kinds }), ...(n.environment && { environment: n.environment }), channel: n.channel } as Parameters<typeof api.notify>[0]).finally(told.again) : undefined })}>
            <b>{place(n)}</b>
            {n.state === "disabled" ? <em>{plainly(n.error ?? "", { who })?.says.replace(/\.$/, "") ?? "Stopped"}</em> : n.delivered_at ? <span className="ls-less">Last {agoMs(n.delivered_at)}</span> : null}
            <span className="ls-gap" data-parts />
            <span data-wide>
              {kindsLabel(n.kinds)}
              {n.environment && ` in ${of.envs.find((e) => e.slug === n.environment)?.name ?? n.environment}`}
            </span>
          </Line>
        ))}
      </Lines>
      {adding ? (
        <Form send={() => void add()} close={close}>
          <Picker className="sk-by" multiple label="What" placeholder="Everything" searchPlaceholder="Find" value={families} onChange={(f) => setFamilies(f as Family[])} options={FAMILIES.map((f) => ({ id: f.id, label: f.label }))} />
          <Pick label="Where it happens" value={env} options={[["", "Everywhere"], ...of.envs.map((e) => [e.slug, `In ${e.name}`] as const)]} onChange={setEnv} />
          <Pick label="Who is told" value={where} options={[["email", "Your email"], ...installs.map((i) => [i.id, `${i.platform === "slack" ? "Slack" : "Discord"}, ${i.team_name}`] as const)]} onChange={(w) => (setWhere(w), setWrong(""))} />
          {picked && <input autoFocus value={channel} onChange={(e) => (setChannel(e.target.value), setWrong(""))} placeholder="Channel's id, like C0123ABCD" aria-label="Channel's id" aria-invalid={!!wrong} aria-describedby={wrong ? "sk-told-wrong" : undefined} autoComplete="off" spellCheck={false} />}
          <button className="ls-button">Add</button>
          <Cancel close={close} />
          {wrong && <p id="sk-told-wrong">{wrong}</p>}
        </Form>
      ) : (
        <AddButton onClick={() => setAdding(true)}>Tell somebody</AddButton>
      )}
    </Setting>
  );
}

const formats: readonly (readonly [SinkFormat | "canvas", string, string, string])[] = [
  ["roll", "Your own address", "https://logs.example.com/roll", ""],
  ["splunk", "Splunk", "https://splunk.example.com:8088/services/collector/event", "HEC token"],
  ["datadog", "Datadog", "https://http-intake.logs.datadoghq.com/api/v2/logs", "API key"],
  ["bearer", "An address with a token", "https://logs.example.com/ingest", "Token"],
  ["canvas", "Something in this project", "bucket:audit", ""],
];
const HERE = /^(bucket:[a-z0-9][a-z0-9.-]{1,62}|search:[^\s/]+\/[a-z0-9][a-z0-9._-]{0,254}|stream:[^\s/]+\/[A-Za-z0-9._-]{1,249})$/;
const hostOf = (url: string) => {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
};
/** Which of two on one host it is. */
const shortOf = (url: string) => {
  try {
    const u = new URL(url);
    return u.host ? u.host + u.pathname.replace(/\/$/, "") : url;
  } catch {
    return url;
  }
};
const doing = (s: Sink) =>
  s.status === "new" ? "Nothing sent yet" : s.status === "paused" ? "Paused" : s.status === "closing" ? "Sending what's left" : s.status === "error" ? s.failing_since ? `Since ${when(s.failing_since)}` : "" : s.delivered_at ? `Sent ${agoMs(s.delivered_at)}` : "Ready";

/** Every line of Activity, sent on as it's written. */
export function SentOn({ desk }: { desk: Desk }) {
  const { api, kept, base } = desk;
  const path = `${base}/audit/sinks`;
  const sinks = useKnown<Sink[]>(path, { every: 30_000, read: () => read(path) });
  const [adding, setAdding] = useState(false);
  const [format, setFormat] = useState<SinkFormat | "canvas">("roll");
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [start, setStart] = useState(false);
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const [made, setMade] = useShownOnce<{ host: string; secret: string }>("its signing secret");
  const [, , example, key] = formats.find(([f]) => f === format)!;
  useLeaveGuard(!!key && !!token);
  const close = () => (setAdding(false), setUrl(""), setToken(""), setStart(false), setWrong(""));
  const add = async () => {
    const to = url.trim();
    if (format === "canvas" ? !HERE.test(to) : !/^https:\/\/[^\s/]+/.test(to)) return setWrong(format === "canvas" ? "Like bucket:audit, search:logs/secrets or stream:events/secrets" : "An address that starts with https://");
    if (key && !token.trim()) return setWrong(`${key} is missing`);
    setBusy(true);
    try {
      const s = await api.createSink(to, start, format === "canvas" ? "roll" : format, token.trim() || undefined);
      if (format === "roll") setMade({ host: hostOf(s.url), secret: s.secret }, { name: `The address ${hostOf(s.url)}`, unseen: "its signing secret", end: () => api.deleteSink(s.id).then(sinks.again) });
      close();
      kept.keep(`Sent to ${hostOf(s.url)} from now on`);
    } catch (e) {
      setWrong(why(e));
    }
    setBusy(false);
    void sinks.again();
  };
  const test = (s: Sink) =>
    void kept.save(
      async () => {
        const { ok, error } = await api.testSink(s.id);
        if (!ok) throw new Error(error ?? `${hostOf(s.url)} didn't take it`);
      },
      { say: `${hostOf(s.url)} got a test line` },
    );
  const act = (run: () => Promise<unknown>, say: string, undo?: () => Promise<unknown>) => void kept.save(() => run().finally(sinks.again), { say, undo: undo && (() => undo().finally(sinks.again)) });
  return (
    <Setting name="Send it to your logs" hint="Each line as it's written.">
      <Lines>
        <Reading of={sinks} what="where it's sent" />
        {sinks.value?.map((s) => {
          const host = hostOf(s.url);
          return (
            <Fragment key={s.id}>
            <Line label={`Stop sending to ${host}`} remove={s.status === "closing" ? undefined : () => void confirmAction(`Stop sending to ${host}? It gets what's still waiting, and nothing after that.`, { action: "Stop", danger: false }).then((yes) => yes && act(() => api.deleteSink(s.id), `${host} doesn't get it any more`))}>
              <b data-wide title={s.url}>
                {shortOf(s.url)}
              </b>
              {s.status === "error" ? <em>Failing</em> : null}
              <span className="ls-gap" data-parts />
              <span>{doing(s)}</span>
              {s.status !== "closing" && (
                <>
                  <button className="ls-button" data-quiet onClick={() => test(s)}>
                    Test
                  </button>
                  <button
                    className="ls-button"
                    data-quiet
                    onClick={() =>
                      s.status === "paused"
                        ? act(() => api.pauseSink(s.id, false), `${host} gets what it missed`)
                        : void confirmAction(`Pause ${host}? It gets nothing until you go on, and then what it missed.`, { action: "Pause" }).then((yes) => yes && act(() => api.pauseSink(s.id, true), "Paused", () => api.pauseSink(s.id, false)))
                    }
                  >
                    {s.status === "paused" ? "Go on" : "Pause"}
                  </button>
                </>
              )}
            </Line>
            {s.status === "error" && <WhyLine of={s.error} about={{ what: host }} />}
            </Fragment>
          );
        })}
      </Lines>
      {made && (
        <Once key={made.secret} copy={made.secret}>
          Every batch to {made.host} is signed with this. Copy it now, it isn't shown again.
        </Once>
      )}
      {adding ? (
        <Form send={() => void add()} close={close}>
          <Pick label="Where to" value={format} options={formats.map(([f, name]) => [f, name] as const)} onChange={(f) => (setFormat(f), setWrong(""))} />
          <input autoFocus key={format} value={url} onChange={(e) => (setUrl(e.target.value), setWrong(""))} placeholder={example} aria-label="Address" aria-invalid={!!wrong} aria-describedby={wrong ? "sk-sink-wrong" : undefined} autoComplete="off" spellCheck={false} />
          {key && <input type="password" value={token} onChange={(e) => (setToken(e.target.value), setWrong(""))} placeholder={key} aria-label={key} autoComplete="new-password" />}
          <Pick label="From when" value={start ? "all" : "now"} options={[["now", "From now on"], ["all", "From the first line"]]} onChange={(v) => setStart(v === "all")} />
          <button className="ls-button" disabled={busy}>
            {busy ? "One moment…" : "Start"}
          </button>
          <Cancel close={close} />
          {wrong && <p id="sk-sink-wrong">{wrong}</p>}
        </Form>
      ) : (
        <AddButton onClick={() => setAdding(true)}>Send it somewhere</AddButton>
      )}
    </Setting>
  );
}

/** Each line of the record is chained to the one before, so a changed one shows. */
export function Untouched({ desk }: { desk: Desk }) {
  const path = `${desk.base}/audit/verify`;
  const { value, error, again, at } = useKnown<AuditVerification>(path, { long: true, read: () => read(path) });
  const { go } = usePageAddress();
  return (
    <Setting
      name={!value ? "Was it changed afterwards?" : value.broken?.reason === "stale" ? "Was it changed afterwards?" : value.broken ? "Somebody changed it afterwards" : "Nobody changed it afterwards"}
      hint={value?.broken ? brokenSays(value.broken) : value ? `All ${value.rows.toLocaleString("en-US")} lines are as they were written. Checked ${agoMs(at)}.` : error ? `Couldn't check it. ${upper(error.message)}` : "Checking…"}
      control={
        <>
          <button className="ls-button" onClick={() => void again()}>
            Check now
          </button>
          <button className="ls-button" onClick={() => go({ place: "activity", item: null })}>
            Open Activity
          </button>
        </>
      }
    />
  );
}

/** What happens with a value that's found in code, and a look for one in the project's repositories. */
export function InCode({ desk }: { desk: Desk }) {
  const { of, project, can, api, change, show } = desk;
  const o = of.overview.value!;
  const repos = project.resources.filter((r) => r.kind === "repo").map((r) => r.ref);
  return (
    <>
      {can.manage && (
        <>
          <Setting
            name="Replace a key that got out"
            hint="At once, where roll made the key and can make another. What still uses the old one stops until it's deployed again."
            control={<Switch checked={o.leaks.rotate === "managed"} onCheckedChange={(on) => change<typeof o.leaks.rotate>((rotate) => show({ leaks: { rotate } }), api.setLeakRotate, on ? "managed" : "off", o.leaks.rotate)} aria-label="Replace a key that got out" />}
          />
          <Setting
            name="Ask if a found key still works"
            hint="roll tries it once a day at GitHub, Stripe, Slack, OpenAI or Anthropic, whoever made it. So you know which to replace first."
            control={<Switch checked={o.validity_checks === "on"} onCheckedChange={(on) => change<"on" | "off">((validity_checks) => show({ validity_checks }), api.setValidityChecks, on ? "on" : "off", o.validity_checks)} aria-label="Ask if a found key still works" />}
          />
        </>
      )}
      <Setting name="Look for values in your code" hint="A change that adds one can't land. This finds the ones that are in already.">
        {repos.length ? (
          <Lines>
            {repos.map((r) => (
              <Repo key={r} desk={desk} repo={r} />
            ))}
          </Lines>
        ) : (
          <Lines>
            <Line>
              <span>There's no repository in {project.name}</span>
            </Line>
          </Lines>
        )}
      </Setting>
    </>
  );
}

function Repo({ desk, repo }: { desk: Desk; repo: string }) {
  const { of } = desk;
  const { go } = usePageAddress();
  const [scan, setScan] = useState<LeakScan>();
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const look = async (history: number) => {
    setBusy(true);
    setWrong("");
    try {
      setScan(await codeApi.scanLeaks(repo, history));
    } catch (e) {
      setWrong(why(e));
    }
    setBusy(false);
  };
  const envName = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const n = scan ? scan.found.length + scan.history.length : 0;
  const secret = (folder: string, key: string) => (
    <button className="sk-link" onClick={() => go({ place: null, item: idOf(folder, key) })}>
      <code>{key}</code>
    </button>
  );
  return (
    <>
      <Line>
        <b data-wide>{repo}</b>
        <span className="ls-gap" />
        {wrong ? <em title={wrong}>{wrong}</em> : <span>{busy ? "Looking…" : !scan ? "" : !scan.head ? "It's empty" : n ? `${many(n, "value")} found` : `Nothing in ${many(scan.files, "file")}${scan.commits ? ` and ${many(scan.commits, "commit")}` : ""}`}</span>}
        <button className="ls-button" disabled={busy} onClick={() => void look(0)}>
          {scan || wrong ? "Look again" : "Look"}
        </button>
        <button className="ls-button" data-quiet disabled={busy} title="Its last 500 commits too: what was taken out since can still be read there" onClick={() => void look(500)}>
          In its history too
        </button>
      </Line>
      {scan?.found.map((f) => (
        <Line key={`${f.folder}${f.key}${f.environment}${f.path}${f.line}`}>
          {secret(f.folder, f.key)}
          <span>from {envName(f.environment)}</span>
          <span className="ls-gap" />
          <a className="sk-link" href={`${blobHref(repo, scan.head!, f.path)}#L${f.line}`}>
            {f.path}:{f.line}
            <ExternalLink />
          </a>
        </Line>
      ))}
      {scan?.history.map((h) => (
        <Line key={`${h.folder}${h.key}${h.environment}${h.changeset}${h.path}`}>
          {secret(h.folder, h.key)}
          <span>from {envName(h.environment)}</span>
          <span className="ls-gap" />
          <a className="sk-link" href={changesetHref(repo, h.changeset)} title={h.path}>
            in an old commit
            <ExternalLink />
          </a>
        </Line>
      ))}
      {!!scan?.skipped.length && (
        <Line>
          <span data-wide title={scan.skipped.join("\n")}>
            {many(scan.skipped.length, "file")} couldn't be read
          </span>
        </Line>
      )}
    </>
  );
}
