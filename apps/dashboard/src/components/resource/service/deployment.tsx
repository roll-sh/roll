import { useEffect, useState, type ReactNode } from "react";
import { ArrowUpRight, Download } from "lucide-react";
import { appsApi, FUNCTION_ROUTES, readProvenance, runFunctions, stepDurations, type DataRollback, type DeployCommits, type Deployment, type Explanation, type Provenance, type ProvenanceEnvelope, type ScanSummary, type Vulnerability } from "@/lib/apps-api";
import { hostOf } from "@/lib/apps-services";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useWorkspace } from "@/lib/workspace-store";
import { Folded } from "../settings";
import { Button, Failed, Wait } from "../states";
import { calledBy, type Deploy } from "./data";
import { keptOf, type Desk } from "./desk";
import { listed, titleOf, under } from "./model";
import { At, useNow } from "./parts";
import { ago, sentence, sha, span, stamp, whole, whyFailed } from "./words";

/** Asked for once somebody opens it, and again while it's on its way. Kept nowhere else. */
function useAsked<T>(ask: () => Promise<T>, by: unknown[], every?: number | null) {
  const [got, set] = useState<{ value?: T; error?: Error }>({});
  const [n, again] = useState(0);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `by` is what it asks by
  useEffect(() => {
    let gone = false;
    const run = () =>
      ask().then(
        (value) => !gone && set({ value }),
        (error: Error) => !gone && set((was) => ({ ...was, error })),
      );
    void run();
    const id = every ? setInterval(run, every) : undefined;
    return () => {
      gone = true;
      clearInterval(id);
    };
  }, [...by, every, n]);
  return { ...got, again: () => again(n + 1) };
}

const STEP: Record<string, string> = { Queued: "Waited", "Waiting for release": "Waited for its release", "Pre-deploy": "Command before it", Rollout: "Started", Ready: "Waited to go live" };
const HOW = { push: "A push", manual: "By hand", upload: "Files sent from a computer", api: "The API", settings: "New settings or variables", rollback: "Going back to it", promote: "From another environment" } as const;

/** One deployment, opened: how it went, what came with it, and all that can be done with it. */
export function OneDeploy({ desk, d }: { desk: Desk; d: Deploy }) {
  const { app, act, rights, visit, who } = desk;
  const { id, name } = app;
  const moving = under(d);
  const now = useNow(moving ? 1000 : null);
  const { value: full, error, again } = useAsked<Deployment>(() => appsApi.deployment(id, name, d.id), [id, name, d.id, d.status, d.pinned_at], moving ? 3000 : null);
  const { value: commits } = useAsked<DeployCommits | null>(() => (d.revision ? appsApi.commits(id, name, d.id) : Promise.resolve(null)), [id, name, d.id, d.revision, d.status]);
  if (!full) return <div className="ap-one">{error ? <Failed what="this deployment" error={error} again={async () => again()} /> : <Wait />}</div>;
  const steps = stepDurations(full, now);
  const more = d.message.split("\n").slice(1).join("\n").trim();
  const failed = d.status === "failed";
  const all = app.deploys.value ?? [];
  const since = all.find((x) => x.id === commits?.since?.id);
  const waits = full.release?.state === "waiting" ? full.release : undefined;
  const yes = full.approved_by?.map((a) => calledBy(who(a)) || "somebody else");
  const held = steps.find((s) => s.label === "Ready");
  const facts: [string, ReactNode][] = [
    ["Came from", HOW[d.trigger] + (full.git?.branch ? `, from ${full.git.branch}` : "") + (full.git?.dirty ? " with changes that weren't committed" : "")],
    ...(d.revision ? ([["Commit", <code>{d.revision}</code>]] as [string, ReactNode][]) : []),
    ["When", <At ms={d.created_at}>{whole(d.created_at)}</At>],
    // With another app in it, it isn't how long deploying took. The steps say each.
    ...(d.finished_at !== null && d.ready_ms !== null && !full.release ? ([["Took", span(d.finished_at - d.created_at)]] as [string, ReactNode][]) : []),
    ...(d.image_bytes && !failed ? ([["Size", d.image_bytes >= 2 ** 30 ? `${(d.image_bytes / 2 ** 30).toFixed(1)} GB` : `${Math.round(d.image_bytes / 2 ** 20)} MB`]] as [string, ReactNode][]) : []),
    ...(yes?.length ? ([held?.ms ? ["Waited", `${span(held.ms)} for ${listed(yes.map((n) => (n === "you" ? "your" : n + "'s")))} yes`] : ["Approved by", listed(yes)]] as [string, ReactNode][]) : []),
    ...(waits ? ([["Waits for", `${waits.leader_name} to go live with the same push`]] as [string, ReactNode][]) : []),
    ...(d.pruned_at ? ([["Can't go live", "It's older than what's kept here."]] as [string, ReactNode][]) : []),
  ];
  return (
    <div className="ap-one">
      {failed && <Why desk={desk} d={full} />}
      {more && <p className="ap-body">{more}</p>}
      {steps.length > 0 && (
        <ol className="ap-steps" aria-label="How long each step took" data-tone={moving ? "busy" : failed ? "bad" : undefined}>
          {steps.map((s, i) => (
            <li key={i} style={{ flexGrow: Math.max(1, s.ms ?? 0) }} hidden={s.ms === null}>
              <i />
              <span>{STEP[s.label] ?? s.label}</span>
              <small>{s.ms !== null && (s.ms < 1000 ? "under 1 s" : span(s.ms))}</small>
            </li>
          ))}
        </ol>
      )}
      <dl className="ap-facts">
        {facts.map(([k, v]) => (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
      {!!commits?.commits?.length && commits.since && (
        <section>
          <h3>
            {commits.commits.length}
            {commits.complete ? "" : "+"} {commits.commits.length === 1 ? "commit" : "commits"} that “{since ? titleOf(since, all).title : commits.since.revision.slice(0, 7)}” didn't have
          </h3>
          <ul className="ap-commits">
            {commits.commits.map((c) => (
              <li key={c.sha}>
                <code>{c.sha.slice(0, 7)}</code>
                <span>{c.summary}</span>
                <small>{c.author}</small>
              </li>
            ))}
          </ul>
        </section>
      )}
      <div className="ap-line">
        {full.url && (
          <a className="rp-button" href={full.url} target="_blank" rel="noreferrer" title={hostOf(full.url)}>
            Open this version
            <ArrowUpRight />
          </a>
        )}
        {d.started_at && !failed && <Button onClick={() => visit("logs", { show: "build", item: d.id })}>Its build</Button>}
        {d.ready_ms !== null && <Button onClick={() => visit("logs", { show: null, item: d.id })}>What it printed</Button>}
        {failed && rights.inside && d.image && !d.pruned_at && <Button onClick={() => visit("shell", { item: d.id, add: "one" })}>Look inside it</Button>}
        {rights.deploy && d.image && !d.pruned_at && !moving && (
          <Button disabled={!!app.acting} aria-pressed={!!d.pinned_at} title={d.pinned_at ? "It can go again when it's older than what's kept" : "It stays, however old it gets"} onClick={() => void act.pin(d)}>
            {app.acting === "pin:" + d.id ? "One moment…" : d.pinned_at ? "Stop keeping it" : "Keep it for good"}
          </Button>
        )}
      </div>
      {d.trigger === "rollback" && <DataBack desk={desk} d={d} />}
      <Under desk={desk} d={full} />
    </div>
  );
}

/** Why one failed: roll's own words, what the build said, and what the owner's model makes of it. */
function Why({ desk, d }: { desk: Desk; d: Deployment }) {
  const { app, rights, visit } = desk;
  const [says, setSays] = useState<Explanation>();
  const [asking, setAsking] = useState(false);
  const { why, fix } = whyFailed(d);
  // Node signs off with its version after every error, which says nothing of why. A build has it after its step.
  const printed = d.error_detail?.replace(/(^| \()its last output: Node\.js v[^\s)]+\)?$/, "");
  // The model that reads it is the one of a repository's owner.
  const explains = d.explainable ?? app.service.value?.source.kind === "repo";
  const ask = async (again: boolean) => {
    setAsking(true);
    try {
      setSays(await appsApi.explain(app.id, app.name, d.id, again));
    } catch (e) {
      noticeFailed("Couldn't find out", e);
    }
    setAsking(false);
  };
  return (
    <section className="ap-why">
      {why && <strong>{why}</strong>}
      {fix && <p>{fix}</p>}
      {printed && <pre>{printed}</pre>}
      {says && (
        <>
          <strong>{says.summary}</strong>
          <p>{says.cause}</p>
          {says.steps.length > 0 && (
            <ol>
              {says.steps.map((s, i) => (
                <li key={i}>{s}</li>
              ))}
            </ol>
          )}
          <small>
            {says.model}, {says.confidence === "high" ? "sure about it" : says.confidence === "medium" ? "fairly sure" : "not sure"}
            {says.lines_left_out > 0 && `. ${says.lines_left_out.toLocaleString("en-US")} older lines weren't read`}
          </small>
        </>
      )}
      <div className="ap-line">
        <Button data-main="" onClick={() => visit("logs", { show: "build", item: d.id })}>
          See the build
        </Button>
        {explains && rights.deploy && (
          <Button disabled={asking} title="The model of the repository's owner reads the error and the build" onClick={() => void ask(!!says)}>
            {asking ? "Reading the build…" : says ? "Ask again" : "Ask why it failed"}
          </Button>
        )}
      </div>
    </section>
  );
}

/** Where the data of a roll back with its data went, and what was written since. */
function DataBack({ desk, d }: { desk: Desk; d: Deploy }) {
  const { app, open } = desk;
  const { inventory } = useWorkspace();
  const { value: back } = useAsked<DataRollback | null>(() => appsApi.dataRollback(app.id, app.name).catch(() => null), [app.id, app.name, d.id]);
  if (back?.deployment !== d.id) return null;
  const kept = keptOf(back);
  return (
    <section>
      <h4>Its data went back too</h4>
      <ul className="ap-kept">
        {back.databases.map((b) => {
          const name = inventory.get(`${b.kind}:${b.ref}`)?.name ?? b.ref;
          const k = kept.find((x) => x.ref === b.ref);
          return (
            <li key={b.kind + b.ref}>
              <span>
                <b>{name}</b> went back to {stamp(b.at * 1000)}
                {k && <small>What it held until then is kept as {k.kind === "postgres" ? "the branch" : "the archive"} {k.name}</small>}
              </span>
              {k && <Button onClick={() => open(`${k.kind}:${k.ref}`, k.kind === "postgres" ? { branch: k.name } : undefined)}>Open it</Button>}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/** Only what's critical has a colour. */
function Counted({ of: v }: { of: ScanSummary }) {
  const rest = [v.high && `${v.high} high`, v.medium + v.low + v.unknown && `${v.medium + v.low + v.unknown} smaller`].filter(Boolean).join(", ");
  return (
    <>
      {v.critical > 0 && <b className="ap-critical">{v.critical} critical</b>}
      {v.critical > 0 && rest && ", "}
      {rest || (!v.critical && "None")}
    </>
  );
}

/** What few people need, a line each. */
function Under({ desk, d }: { desk: Desk; d: Deployment }) {
  const { app, rights } = desk;
  const built = !!d.plan && !!d.image && !d.pruned_at && !under(d);
  const steps = d.build_steps ?? [];
  const cached = steps.filter((s) => s.cached).length;
  const v = d.vulnerabilities;
  const most = Math.max(1, ...steps.map((s) => s.ms ?? 0));
  const functions = d.plan?.functions ?? [];
  return (
    <div className="ap-folds">
      {steps.length > 0 && (
        <Folded title="Steps of the build" says={`${steps.length}${cached ? `, ${cached} from the cache` : ""}`}>
          <ol className="ap-built">
            {steps.map((s, i) => (
              <li key={i} data-tone={s.failed ? "bad" : s.cached ? "quiet" : undefined}>
                <code title={s.name}>{s.name}</code>
                <i style={{ scale: `${s.cached ? 0 : Math.max(0.02, (s.ms ?? 0) / most)} 1` }} />
                <small>{s.cached ? "cache" : s.failed ? "failed" : s.ms != null ? (s.ms < 1000 ? `${s.ms} ms` : span(s.ms)) : ""}</small>
              </li>
            ))}
          </ol>
        </Folded>
      )}
      {d.plan && (
        <Folded title="How it was built" says={[d.plan.framework ?? d.plan.provider, d.plan.language_version].filter(Boolean).join(" ")}>
          <Rows of={[["Install", d.plan.install], ["Build", d.plan.build], ["Start", d.plan.start ?? "What the image starts"], ["Port", String(d.plan.port)]]} />
          {d.plan.notes.map((n) => (
            <p key={n}>{n}</p>
          ))}
          <pre>{d.plan.dockerfile}</pre>
        </Folded>
      )}
      {v && (
        <Folded title="Known security holes" says={v.error ? "The check didn't finish" : <Counted of={v} />}>
          {v.error ? <p>{sentence(v.error)}</p> : <Holes desk={desk} d={d} />}
        </Folded>
      )}
      {d.trigger === "upload" && !d.pruned_at && rights.values && (
        <Folded title="The files that were sent">
          <Files key={d.id} desk={desk} d={d.id} which="source" />
        </Folded>
      )}
      {built && d.plan?.provider === "static" && (
        <Folded title="The files it serves">
          <Files key={d.id} desk={desk} d={d.id} which="output" />
        </Folded>
      )}
      {built && (
        <Folded title="Proof of where it was built" says="Signed by roll">
          <Proof desk={desk} d={d.id} />
        </Folded>
      )}
      {functions.length > 0 && rights.manage && <Functions id={app.id} env={app.name} dirs={functions} />}
    </div>
  );
}

const Rows = ({ of }: { of: [string, ReactNode][] }) => (
  <dl className="ap-facts">
    {of.map(
      ([k, v]) =>
        v && (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{typeof v === "string" ? <code>{v}</code> : v}</dd>
          </div>
        ),
    )}
  </dl>
);

function save(name: string, of: unknown, type = "application/json") {
  const url = URL.createObjectURL(new Blob([JSON.stringify(of, null, 2)], { type }));
  Object.assign(document.createElement("a"), { href: url, download: name }).click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function Holes({ desk: { app }, d }: { desk: Desk; d: Deployment }) {
  const { value, error, again } = useAsked<Vulnerability[]>(() => appsApi.vulnerabilities(app.id, app.name, d.id).then((r) => r.vulnerabilities), [d.id]);
  if (!value) return error ? <Failed what="them" error={error} again={async () => again()} /> : <Wait />;
  const { critical, high, medium, low, unknown, fixable, scanner, scanned_at } = d.vulnerabilities!;
  const all = critical + high + medium + low + unknown;
  return (
    <>
      <p>
        {all > 0 && `${fixable || "None"} of ${all} ${fixable === 1 ? "has" : "have"} a fix. `}
        Checked with {scanner} <At ms={scanned_at}>{ago(scanned_at)}</At>.
      </p>
      <ul className="ap-holes">
        {value.map((v) => (
          <li key={v.id + v.package + v.target} data-tone={v.severity === "critical" ? "bad" : undefined}>
            <b>{sentence(v.severity)}</b>
            <span title={v.title}>
              {v.package} {v.installed}
            </span>
            <span>{v.fixed ? `Fixed in ${v.fixed}` : "No fix yet"}</span>
            <code>{v.id}</code>
          </li>
        ))}
      </ul>
      {d.vulnerabilities!.sbom && (
        <Button onClick={() => void appsApi.sbom(app.id, app.name, d.id).then((b) => save(`${d.id}.cdx.json`, b, "application/vnd.cyclonedx+json"), (e) => noticeFailed("Couldn't download it", e))}>
          <Download />
          Everything that's in it, as a file
        </Button>
      )}
    </>
  );
}

function Files({ desk: { app }, d, which }: { desk: Desk; d: string; which: "source" | "output" }) {
  const { value, error, again } = useAsked(() => (which === "source" ? appsApi.source(app.id, app.name, d) : appsApi.output(app.id, app.name, d)).then((r) => r.files ?? []), [d, which]);
  const [shown, setShown] = useState<{ path: string; text?: string }>();
  if (!value) return error ? <Failed what="its files" error={error} again={async () => again()} /> : <Wait />;
  const open = (path: string) => void (which === "source" ? appsApi.sourceFile(app.id, app.name, d, path) : appsApi.output(app.id, app.name, d, path)).then((f) => setShown({ path, text: f.text }), (e) => noticeFailed("Couldn't open " + path, e));
  return (
    <div className="ap-files">
      <ul>
        {value.map((f) => (
          <li key={f.path}>
            <button type="button" aria-pressed={shown?.path === f.path} onClick={() => open(f.path)}>
              {f.path}
            </button>
          </li>
        ))}
      </ul>
      {shown && <pre>{shown.text ?? "It isn't text, or it's too big to show."}</pre>}
    </div>
  );
}

function Proof({ desk: { app }, d }: { desk: Desk; d: string }) {
  const { value, error, again } = useAsked<{ envelope: ProvenanceEnvelope; says: Provenance | null }>(() => appsApi.provenance(app.id, app.name, d).then((envelope) => ({ envelope, says: readProvenance(envelope) })), [d]);
  if (!value) return error ? <Failed what="it" error={error} again={async () => again()} /> : <Wait />;
  const p = value.says;
  return (
    <>
      {p && (
        <Rows
          of={[
            ["Image", p.subjects.map((s) => `${s.name}@sha256:${s.sha256}`).join("\n")],
            ["Built by", p.builder],
            ["Source", [p.source, p.revision && sha(p.revision)].filter(Boolean).join(" at ")],
            ["Built on", p.from.map((f) => `${f.uri} ${f.digest}`).join("\n")],
            ["Variables it saw", p.variables.join(" ")],
          ]}
        />
      )}
      <Button onClick={() => save(`${d}.provenance.json`, value.envelope)}>
        <Download />
        Download it to check it
      </Button>
    </>
  );
}

function Functions({ id, env, dirs }: { id: string; env: string; dirs: string[] }) {
  const [busy, setBusy] = useState(false);
  const paths = dirs.map((d) => FUNCTION_ROUTES[d] ?? "its edge functions' paths").join(" and ");
  return (
    <p className="ap-functions">
      Its functions need a service of their own.
      <Button
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          try {
            const made = await runFunctions(id, env, dirs);
            showNotice({ text: `${made.name} runs them. ${sentence(paths)} go to it once it's deployed.` });
          } catch (e) {
            noticeFailed("Couldn't make it", e);
          }
          setBusy(false);
        }}
      >
        {busy ? "One moment…" : "Make it"}
      </Button>
    </p>
  );
}
