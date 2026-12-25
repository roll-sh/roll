import { useCallback, useEffect, useState, type FormEvent } from "react";
import { SquareTerminal, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { esJson, searchApi, type ConnectorLiveState, type SiteVerification } from "@/lib/search-api";
import { agoMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { CopyButton } from "../copy";
import { Choice, Pick } from "../settings";
import { Button } from "../states";
import { ChangeHere } from "./change-here";
import { ASKS, Fields, said, SENT_TO } from "./connector-new";
import { choices, DAILY, failure, fromOf, leftOut, often, oftenOf, rolls, plainly, running, silent, stateOf, valueOf, wakesIt, type Connector, type Job } from "./connectors";
import { intoView, useIndexes, useSearch, why } from "./data";
import { gathered } from "./indexes";

const capital = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);
type Run = (what: string, act: () => Promise<unknown>) => Promise<boolean>;

/** One connector: whether it works, what it read last, how often it looks, and its end. */
export function OneConnector({ connector: c, job, live, named, again, gone }: { connector: Connector; job?: Job; live?: ConnectorLiveState; named: (kind: string, id: string) => string; again: () => Promise<void>; gone: () => void }) {
  const { cluster, can, write } = useSearch();
  const { go } = usePageAddress();
  const [jobs, set] = useState<Job[]>();
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [editing, edit] = useState<boolean>();
  const all = can.manage;
  const path = `/_connector/${encodeURIComponent(c.id)}`;
  const read = useCallback(async () => {
    if (all) set((await esJson<{ results: Job[] }>(cluster.id, "GET", `/_connector/_sync_job?connector_id=${encodeURIComponent(c.id)}&size=10`)).results);
    else {
      const last = (await searchApi.postgresLink(cluster.id, c.id)).last_job;
      set(last ? [last] : []);
    }
  }, [cluster.id, c.id, all]);
  useEffect(() => {
    read().catch((e) => say(why(e)));
    // The list hears first that one began or ended.
  }, [read, job?.id, job?.status, job?.indexed_document_count, live?.state]);
  const newest = jobs?.[0] ?? job;
  const is = stateOf(c, newest, live);
  const failed = failure(c, newest, live);
  const roll = c.service_type === "roll_postgres";
  const own = rolls(c);
  const site = c.service_type === "roll_web_crawler";
  const stream = c.service_type === "roll_stream";
  const paused = roll && !oftenOf(c, "incremental") && !oftenOf(c, "full");
  const run: Run = async (what, act) => {
    work(what);
    say("");
    let went = true;
    try {
      await act();
      await Promise.all([again(), read()]);
    } catch (e) {
      went = false;
      say(why(e));
    }
    work("");
    return went;
  };
  const start = (kind: "full" | "incremental") => run(kind, () => (all ? esJson(cluster.id, "POST", "/_connector/_sync_job", { id: c.id, job_type: kind, trigger_method: "on_demand" }) : searchApi.resumePostgresLink(cluster.id, c.id)));
  const plan = (kind: "full" | "incremental", cron: string) => run("plan", () => esJson(cluster.id, "PUT", `${path}/_scheduling`, { scheduling: { [kind]: { enabled: !!cron, interval: cron || c.scheduling?.[kind]?.interval || DAILY } } }));
  /** Reading somewhere else, it takes out of the index whatever isn't there. */
  const held = gathered(useIndexes(cluster).value ?? []).find((h) => h.name === c.index_name);
  const mayChange = async (values: Record<string, unknown>) => {
    const other = Object.entries(values).some(([k, v]) => !ASKS[c.service_type!]?.find((a) => a.key === k)?.secret && String(v ?? "").replace(/,\s*/g, ",") !== valueOf(c, k).replace(/,\s*/g, ","));
    if (!other || !held?.docs) return true;
    const docs = `${formatCount(held.docs)} ${held.docs === 1 ? "document" : "documents"}`;
    return confirmAction(`Read ${held.name} from there instead? It has ${docs} now. The next time it reads everything, those that aren't in the new place are deleted.`, { action: "Read from there", danger: true });
  };
  const remove = async () => {
    const name = c.name || c.id;
    if (!(await confirmAction(`Delete ${name}? ${c.index_name ? `${c.index_name} stays with what's in it, and gets nothing new from ${roll ? "the database" : "there"} any more.` : "It fills no index."}`, { action: "Delete", danger: true }))) return;
    work("delete");
    say("");
    try {
      if (roll) await searchApi.unlinkPostgres(cluster.id, c.id);
      else await esJson(cluster.id, "DELETE", `${path}?hard=true&delete_sync_jobs=true`);
    } catch (e) {
      say(why(e));
      return work("");
    }
    gone();
    await again().catch(() => {});
  };
  const wakes = wakesIt(c.service_type, oftenOf(c, "incremental"), cluster.idle_timeout_s);
  const missing = own && c.status === "needs_configuration";
  const asks = own && (ASKS[c.service_type!] || site);
  const kinds = site ? (["full"] as const) : stream ? (["incremental"] as const) : (["incremental", "full"] as const);
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>{c.name || c.id}</h2>
            <p data-bad={is.bad} data-busy={is.busy} role="status">
              {is.says}
            </p>
          </div>
          {own && !missing && can.change && (
            <div>
              {is.busy ? (
                newest?.status !== "canceling" &&
                all &&
                newest && (
                  <Button disabled={!!busy} onClick={() => void run("stop", () => esJson(cluster.id, "PUT", `/_connector/_sync_job/${encodeURIComponent(newest.id)}/_cancel`))}>
                    Stop
                  </Button>
                )
              ) : (
                <>
                  {!paused && (
                    <Button disabled={!!busy} onClick={() => void start(site ? "full" : "incremental")}>
                      {site ? "Read it again" : stream ? "Look for new records" : "Look for changes"}
                    </Button>
                  )}
                  {kinds.length > 1 && all && !paused && (
                    <Button disabled={!!busy} title="Also takes out what was deleted there" onClick={() => void start("full")}>
                      Read everything again
                    </Button>
                  )}
                </>
              )}
              {roll && (
                <Button data-main={paused || undefined} disabled={!!busy} onClick={() => void run("pause", () => (paused ? searchApi.resumePostgresLink(cluster.id, c.id) : searchApi.pausePostgresLink(cluster.id, c.id)))}>
                  {paused ? "Go on" : "Pause"}
                </Button>
              )}
            </div>
          )}
        </header>
        {failed && <p role="alert">{capital(failed)}</p>}
        {wrong && (
          <p role="alert" ref={intoView}>
            {wrong}
          </p>
        )}
        {live && live.null_keys > 0 && !leftOut(newest).length && <p>{`${formatCount(live.null_keys)} ${live.null_keys === 1 ? "row was" : "rows were"} left out, with nothing in the column that tells them apart.`}</p>}
        {leftOut(newest).map((t) => (
          <p key={t}>{t}</p>
        ))}
        <dl>
          <div>
            <dt>Reads</dt>
            <dd>{valueOf(c, "query") ? <pre tabIndex={0}>{valueOf(c, "query")}</pre> : site ? valueOf(c, "urls").split(",").map((u) => <span key={u}>{u.trim()}</span>) : fromOf(c, named)}</dd>
          </div>
          <div>
            <dt>Into</dt>
            <dd>
              {c.index_name ? (
                <button className="ns-follow" onClick={() => go({ place: "indexes", index: c.index_name! })}>
                  {c.index_name}
                </button>
              ) : (
                "No index yet"
              )}
            </dd>
          </div>
          {valueOf(c, "incremental_column") && (
            <div>
              <dt>Changes show by</dt>
              <dd>{valueOf(c, "incremental_column")}</dd>
            </div>
          )}
          {own &&
            !missing &&
            kinds.map((k) => {
              const has = oftenOf(c, k);
              const says = site ? "Reads it again" : k === "full" ? "Reads everything again" : stream ? "Looks for new records" : "Looks for changes";
              return (
                <div key={k}>
                  <dt>{says}</dt>
                  <dd>{all && !paused ? <Pick plain label={says} value={has} options={[...choices(c.service_type!, k, has), ...(roll && k === "incremental" ? [] : [["", "Only by hand"] as const])]} onChange={(v) => void plan(k, v)} /> : paused ? "Paused" : often(has)}</dd>
                </div>
              );
            })}
        </dl>
        {own && !missing && !paused && can.change && wakes && <p>{wakes}</p>}
        {!own && <p>{`Your own connector service reads this one. roll keeps its settings and what it says about each run.`}</p>}
        {(missing || editing) && asks ? (
          <ChangeHere close={missing ? undefined : () => edit(false)}>
            <Change connector={c} busy={busy === "settings"} close={missing ? undefined : () => edit(false)} save={async (values) => (await mayChange(values)) && (await run("settings", () => esJson(cluster.id, "PUT", `${path}/_configuration`, { values }))) && edit(false)} fresh={missing ? async () => void (await start("full")) : undefined} />
          </ChangeHere>
        ) : (
          missing && <p>{`It came from somewhere else, and only reads once it's made again here. Delete it and make a new one.`}</p>
        )}
        {site && all && !missing && <Yours url={valueOf(c, "urls").split(",")[0]!.trim()} />}
        <section>
          <h3>Last reads</h3>
          {jobs?.length ? (
            <ul>
              {jobs.map((j) => (
                <Read key={j.id} job={j} />
              ))}
            </ul>
          ) : (
            jobs && <p>{stream ? "None that found something new yet." : "None yet."}</p>
          )}
        </section>
        {all && (
          <footer>
            {asks && !missing && !editing && <Button autoFocus={editing === false} onClick={() => edit(true)}>Change its settings</Button>}
            <Button onClick={() => write(`GET ${path}`)}>
              <SquareTerminal />
              Open in Console
            </Button>
            <Button disabled={!!busy || is.busy} title={is.busy ? "Stop it first" : undefined} onClick={() => void remove()}>
              <Trash2 />
              Delete
            </Button>
          </footer>
        )}
      </div>
    </div>
  );
}

/** One run: when, what it brought and took out, and how long it was at it. */
function Read({ job: j }: { job: Job }) {
  const at = j.created_at ? Date.parse(j.created_at) : 0;
  const took = j.started_at && j.completed_at ? Math.round((Date.parse(j.completed_at) - Date.parse(j.started_at)) / 1000) : null;
  const [brought, out] = [j.indexed_document_count ?? 0, j.deleted_document_count ?? 0];
  return (
    <li>
      <span title={at ? new Date(at).toLocaleString() : undefined}>{at ? agoMs(at) : ""}</span>
      <span data-bad={j.status === "error" || silent(j) || undefined} title={j.error ?? undefined}>
        {j.status === "error" ? capital(plainly(j.error ?? "couldn't read")) : j.status === "pending" ? "Waiting" : running(j) ? "Reading" : j.status === "canceled" ? "Stopped" : ""}
        {j.status !== "error" && j.status !== "pending" && `${j.status === "completed" ? "" : ", "}${brought || out ? [brought && `${formatCount(brought)} written`, out && `${formatCount(out)} taken out`].filter(Boolean).join(", ") : silent(j) ? "No answer" : j.status === "completed" ? "Nothing new" : "nothing yet"}`}
      </span>
      <small>{j.job_type === "full" ? "Everything" : "Changes"}</small>
      <small>{took === null ? "" : took < 1 ? "under 1 s" : took < 90 ? `${took} s` : `${Math.round(took / 60)} min`}</small>
    </li>
  );
}

/** Where one outside roll is read, and with what. */
function Change({ connector: c, busy, save, close, fresh }: { connector: Connector; busy: boolean; save: (values: Record<string, unknown>) => Promise<unknown>; close?: () => void; /** Then it reads for the first time. */ fresh?: () => Promise<void> }) {
  const [wrong, say] = useState("");
  const service = c.service_type!;
  const site = !ASKS[service];
  const submit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (busy) return;
    const form = new FormData(e.currentTarget);
    let values: Record<string, unknown>;
    if (site) {
      const urls = String(form.get("urls") ?? "").split(/[\s,]+/).filter(Boolean);
      if (!urls.length || urls.some((u) => !/^https?:\/\/[^/]/i.test(u))) return say("Give whole addresses, each with https:// in front.");
      values = { urls: urls.join(",") };
    } else {
      const all = said(service, form, !fresh);
      if ("no" in all) return say(all.no);
      const secret = ASKS[service]!.find((a) => a.secret)!;
      if (!(secret.key in all.values) && SENT_TO[service]!.some((k) => String(all.values[k] ?? "") !== valueOf(c, k))) return say(`Type the ${secret.name.toLowerCase()} again too. It's only ever sent where it was typed for.`);
      values = all.values;
    }
    say("");
    if (await save(values)) await fresh?.();
  };
  return (
    <form className="se-apps se-model" onSubmit={submit} onInput={() => wrong && say("")}>
      {fresh && <p>{site ? "It hasn't been told what to read here." : "It needs its login again before it reads. On a branch that's so for every connector that came with it."}</p>}
      {site ? (
        <label>
          Addresses, one on each line
          <textarea name="urls" className="ls-text se-code" rows={3} spellCheck={false} defaultValue={valueOf(c, "urls").split(/,\s*/).join("\n")} />
        </label>
      ) : (
        <Fields service={service} has={fresh ? undefined : (k) => valueOf(c, k)} />
      )}
      {wrong && <p role="alert">{wrong}</p>}
      <div>
        <Button type="submit" data-main disabled={busy}>
          {busy ? "Saving it" : fresh ? "Save and read" : "Save"}
        </Button>
        {close && (
          <Button type="button" onClick={close}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}

/** Whether the site was shown to be this person's, which lifts what a stranger's gets, and how to show it. */
function Yours({ url }: { url: string }) {
  const { cluster: c } = useSearch();
  const [all, set] = useState<SiteVerification[]>();
  const [by, choose] = useState<"domain" | "origin">("domain");
  const [asked, ask] = useState<SiteVerification>();
  const [open, show] = useState(false);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  let host = url;
  let origin = url;
  try {
    ({ hostname: host, origin } = new URL(url));
  } catch {
    // As it's written.
  }
  useEffect(() => {
    searchApi.siteVerifications(c.id).then(
      (r) => set(r.verifications),
      () => set([]),
    );
  }, [c.id]);
  if (!all) return null;
  const covers = (v: SiteVerification) => (v.kind === "origin" ? v.site === origin : host === v.site || host.endsWith(`.${v.site}`));
  const shown = [asked, ...all].find((v) => v && covers(v) && v.status === "verified");
  if (shown)
    return (
      <section>
        <h3>Your site</h3>
        <p>{`${shown.site} is shown to be yours, so roll reads up to 10,000 pages, as fast as the site allows. Leave the ${shown.kind === "domain" ? "DNS record" : "file"} where it is: roll looks again every 30 days.`}</p>
      </section>
    );
  const get = async (act: () => Promise<SiteVerification>) => {
    work(true);
    say("");
    try {
      ask(await act());
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const start = (kind: "domain" | "origin") => (choose(kind), ask(undefined), void get(() => searchApi.verifySite(c.id, kind === "domain" ? { domain: host } : { origin })));
  return (
    <section>
      <h3>Your site</h3>
      <p>Until it&apos;s shown to be yours, roll reads 1,000 pages at most, one a second and up to 4 times a day.</p>
      {!open ? (
        <div>
          <Button
            onClick={() => {
              show(true);
              start("domain");
            }}
          >
            Show that it&apos;s yours
          </Button>
        </div>
      ) : (
        <>
          <Choice label="How" value={by} options={[["domain", "With a DNS record"], ["origin", "With a file"]]} onChange={start} />
          {asked && (
            <>
              <p>{asked.kind === "domain" ? `Add this record where ${asked.site}'s DNS is kept. It counts for every address under it.` : `Put a file with this text at the address, on the site itself. It counts for ${asked.site} only.`}</p>
              <dl className="se-proof">
                {(asked.kind === "domain" ? ([["Type", "TXT"], ["Name", asked.dns.name], ["Value", asked.dns.value]] as const) : ([["Address", asked.file.url], ["Text", asked.file.content]] as const)).map(([k, v]) => (
                  <div key={k}>
                    <dt>{k}</dt>
                    <dd>
                      <code>{v}</code>
                      {k !== "Type" && <CopyButton text={v} what={k.toLowerCase()} className="rp-place" />}
                    </dd>
                  </div>
                ))}
              </dl>
              {asked.error && <p role="alert">{capital(asked.error)}</p>}
              <div>
                <Button disabled={busy} onClick={() => void get(() => searchApi.checkSite(c.id, asked.site))}>
                  {busy ? "Looking" : "It's there, look"}
                </Button>
              </div>
            </>
          )}
        </>
      )}
      {wrong && <p role="alert">{wrong}</p>}
    </section>
  );
}

