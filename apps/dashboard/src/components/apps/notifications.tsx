import { BellRing, Check, Plus, Send, Trash2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useSession } from "@/lib/accounts-api";
import { appsApi, isOperatorOnly, type MyNotifications, type NotifyDelivery, type NotifyEmailTo, type NotifyEscalation, type NotifyEvent, type NotifyTarget, type OpenAlert } from "@/lib/apps-api";
import { refreshNeedsYou } from "@/lib/home-waiting";
import { btn, CopyButton, input, LoadError, Panel, primary, useCopy } from "../ui";
import { clock, lasted, message, since, SureButton, type Runner } from "./shared";

const EVENTS: { value: NotifyEvent; label: string }[] = [
  { value: "deploy.failed", label: "Deploy failed" },
  { value: "rollout.waiting", label: "Rollout waits for you" },
  { value: "deploy.base_updated", label: "Base image updated" },
  { value: "deploy.ready", label: "Built, waits to go live" },
  { value: "crash_loop", label: "Crash loop" },
  { value: "deploy.active", label: "Deployed" },
  { value: "spend.alert", label: "Spend alert" },
  { value: "spend.spike", label: "Spend spike" },
  { value: "spend.limit", label: "Spend limit" },
  { value: "alert.memory", label: "Memory alert" },
  { value: "alert.cpu", label: "CPU alert" },
  { value: "alert.metric", label: "Metric alert (its own gauges)" },
  { value: "alert.errors", label: "5xx alert" },
  { value: "alert.latency", label: "Latency alert" },
  { value: "alert.capacity", label: "At capacity" },
  { value: "alert.route", label: "Route alert (one route's errors or latency)" },
  { value: "alert.anomaly", label: "Unusual for the hour" },
  { value: "alert.csp", label: "A CSP directive blocked something for the first time" },
  { value: "attack.mode", label: "Attack mode on" },
  { value: "deploy.started", label: "A deploy began building" },
  { value: "scale.out", label: "Scaled out" },
  { value: "scale.in", label: "Scaled in" },
  { value: "instance.crashed", label: "An instance crashed" },
  { value: "visit.admitted", label: "Someone signed in to a gated environment" },
  { value: "visit.denied", label: "Someone was turned away from one" },
  { value: "alert.slo", label: "Error budget burning" },
  { value: "alert.log", label: "Log alert" },
  { value: "error.new", label: "New error" },
  { value: "error.regressed", label: "A resolved error came back" },
  { value: "cron.failed", label: "Cron run failed" },
  { value: "job.failed", label: "Job failed" },
  { value: "domain.active", label: "Domain live" },
  { value: "domain.expiring", label: "Domain unverified" },
  { value: "domain.expired", label: "Domain removed" },
  { value: "domain.tls_failed", label: "Certificate failed" },
  { value: "volume.backup_failed", label: "Backup failed" },
  { value: "volume.full", label: "Volume 90% full" },
  { value: "data.copy_expiring", label: "Database copy about to stop following" },
  { value: "data.copy_slot_left", label: "Database copy's slot left on its source" },
  { value: "data.link_stopped", label: "A saved query's link stopped: its maker can't read it" },
  { value: "check.down", label: "Uptime check down" },
  { value: "check.slow", label: "Uptime check slow" },
  { value: "heartbeat.missed", label: "Heartbeat missed" },
  { value: "deploy.vulnerable", label: "New known vulnerabilities" },
  { value: "alert.acked", label: "Someone acknowledged an alert" },
  { value: "link.revoke_failed", label: "A rotated credential wasn't revoked for an hour" },
  { value: "apps.egress_ips.changed", label: "roll's outbound IPs changed" },
  { value: "audit", label: "Every change people make (audit log)" },
];

const KINDS: { value: NotifyTarget["kind"]; label: string; placeholder: string }[] = [
  { value: "slack", label: "Slack", placeholder: "https://hooks.slack.com/services/…" },
  { value: "discord", label: "Discord", placeholder: "https://discord.com/api/webhooks/…" },
  { value: "teams", label: "Microsoft Teams", placeholder: "A Workflows webhook URL (…logic.azure.com/…)" },
  { value: "googlechat", label: "Google Chat", placeholder: "https://chat.googleapis.com/v1/spaces/…" },
  { value: "webhook", label: "Webhook", placeholder: "https://example.com/roll-events" },
  { value: "email", label: "Email", placeholder: "" },
  // On-call: each failure an incident, closed when its alert resolves or the next deploy works.
  { value: "pagerduty", label: "PagerDuty", placeholder: "Integration key (Events API v2)" },
  { value: "opsgenie", label: "Opsgenie", placeholder: "API key (an API integration's)" },
];

/** Who of the project an email target mails, each at their own account's address. */
const EMAIL_TO: { value: NotifyEmailTo; label: string; hint: string }[] = [
  { value: "owner", label: "Owners", hint: "The project's owners." },
  { value: "admins", label: "Admins", hint: "Its admins and owners." },
  { value: "members", label: "Members", hint: "Everyone with a role on the project." },
  { value: "author", label: "Who deployed", hint: "Who started the deploy, when roll knows their account and they're a member." },
];

/** A project's notification targets: where its services' failed deploys and crash loops go. */
/** `ownOnly`: the caller isn't roll's admin (`ProjectApps` asked), so only their own settings are
 *  read: the project's targets, services and alerts would each be a 403. */
export function NotificationsPanel({ project, projectName, runner, ownOnly = false }: { project: string; projectName: string; runner: Runner; ownOnly?: boolean }) {
  const [targets, setTargets] = useState<NotifyTarget[] | null>(null);
  const [kind, setKind] = useState<NotifyTarget["kind"]>("slack");
  const [url, setUrl] = useState("");
  const [region, setRegion] = useState<"us" | "eu">("us");
  const [to, setTo] = useState<NotifyEmailTo>("owner");
  const oncall = kind === "pagerduty" || kind === "opsgenie";
  const [events, setEvents] = useState<NotifyEvent[]>(["check.down", "check.slow", "heartbeat.missed", "alert.slo", "alert.anomaly", "deploy.failed", "rollout.waiting", "deploy.ready", "error.new", "error.regressed", "crash_loop", "spend.alert", "spend.spike", "spend.limit", "alert.memory", "alert.cpu", "alert.metric", "alert.errors", "alert.latency", "alert.capacity", "alert.log", "alert.route", "cron.failed", "domain.expiring", "domain.expired", "domain.tls_failed", "volume.backup_failed", "volume.full", "data.copy_expiring", "data.copy_slot_left", "data.link_stopped"]);
  const [envs, setEnvs] = useState("");
  const [previews, setPreviews] = useState(false);
  // Only some of the project's services (none chosen: every one).
  const [all, setAll] = useState<{ id: string; name: string }[]>([]);
  // The services to pick from; a failed read says so beside the picker.
  const [allError, setAllError] = useState<string | null>(null);
  const loadAll = () =>
    appsApi.services(project).then(
      (s) => {
        setAll(s.map((x) => ({ id: x.id, name: x.name })));
        setAllError(null);
      },
      (e: unknown) => setAllError(message(e)),
    );
  const [only, setOnly] = useState<string[]>([]);
  useEffect(() => {
    if (ownOnly) return;
    void loadAll();
  }, [project, ownOnly]);
  const [secret, setSecret] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  // The target whose events are being changed (in place: its URL and secret stay).
  const [editing, setEditing] = useState<string | null>(null);
  // The target whose escalation is being changed.
  const [escalating, setEscalating] = useState<string | null>(null);
  // What each target's last Test got back (a test isn't one of its deliveries).
  const [tested, setTested] = useState<Record<string, { ok: boolean; text: string }>>({});
  // The form for another target: open when there's none yet, else behind "Add a target".
  const [adding, setAdding] = useState(false);
  const { copied, copy } = useCopy();
  // A read that failed says so (an empty list would read as "nothing set").
  const [failed, setFailed] = useState<string | null>(null);
  // A member who isn't roll's admin reads none of the project's targets (403 operator_only): only
  // their own. Any other refusal is said as an error.
  const [own, setOwn] = useState(ownOnly);
  const load = useCallback(
    () =>
      ownOnly
        ? Promise.resolve()
        : appsApi.notifyTargets(project).then(
            (t) => {
              setTargets(t);
              setFailed(null);
              setOwn(false);
            },
            (e: unknown) => {
              if (isOperatorOnly(e)) setOwn(true);
              else setFailed(e instanceof Error ? e.message : String(e));
            },
          ),
    [project, ownOnly],
  );
  useEffect(() => {
    void load();
  }, [load]);

  const add = async () => {
    const environments = envs.split(",").map((e) => e.trim()).filter(Boolean);
    const where = kind === "email" ? { to } : kind === "pagerduty" ? { routing_key: url.trim(), region } : kind === "opsgenie" ? { api_key: url.trim(), region } : { url: url.trim() };
    const t = await runner.run("notification", () => appsApi.addNotifyTarget(project, { kind, ...where, events, environments, previews, ...(only.length ? { services: only } : {}) }));
    if (t) {
      setUrl("");
      setEnvs("");
      setOnly([]);
      setSecret(t.secret ?? null);
      setAdding(false);
      void load();
    }
  };

  const mine = (
    <>
      <YourNotifications project={project} reload={targets} runner={runner} />
      <NotifyBrowser />
    </>
  );
  if (own)
    return (
      <Panel title={`Notifications for ${projectName}`} aside={<span className="text-[12px] text-muted">yours</span>}>
        {mine}
      </Panel>
    );
  return (
    <Panel title={`Notifications for ${projectName}`} aside={<span className="text-[12px] text-muted">the project's services</span>}>
      {failed && <p className="border-b border-line px-5 py-3 text-[12.5px] text-danger">Its targets couldn't be read: {failed}</p>}
      {mine}
      <OpenAlerts project={project} runner={runner} />
      <AlertHistory project={project} />
      {targets && targets.length > 0 && (
        <ul className="divide-y divide-line border-b border-line">
          {targets.map((t) => (
            <li key={t.id} className="px-5 py-3">
              <div className="flex flex-wrap items-center gap-2 text-[13px]">
                <BellRing className="size-3.5 text-muted" />
                <span className="font-medium">{KINDS.find((k) => k.value === t.kind)?.label ?? (t.kind === "chat" ? "Chat" : t.kind)}</span>
                <span className="font-mono text-[12px] text-muted">{t.host}</span>
                <span className="text-[12px] text-subtle">
                  <span title={t.events.map((e) => EVENTS.find((x) => x.value === e)?.label ?? e).join(", ")}>
                    {t.events.length} {t.events.length === 1 ? "event" : "events"}
                  </span>
                  {" "}· {t.services.length ? t.services.map((id) => all.find((s) => s.id === id)?.name ?? id).join(", ") : "every service"}
                  {" "}· {t.environments.length ? t.environments.join(", ") : "every environment"}
                  {t.previews ? ", previews too" : ""}
                  {t.escalate ? ` · escalates to ${targetName(targets, t.escalate.to)} after ${t.escalate.after_min} min` : ""}
                </span>
                <span className="ml-auto flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    className={btn}
                    disabled={runner.busy !== null}
                    onClick={() =>
                      void runner.run("test", () => appsApi.testNotifyTarget(project, t.id)).then((r) => {
                        if (r) setTested((m) => ({ ...m, [t.id]: r.ok ? { ok: true, text: `Test sent${r.code ? `: it answered ${r.code}` : ""}.` } : { ok: false, text: `The test didn't arrive: ${r.code ? `it answered ${r.code}` : (r.error ?? "no answer")}.` } }));
                      })
                    }
                  >
                    <Send className="size-3.5" /> Test
                  </button>
                  <button type="button" className={btn} aria-expanded={editing === t.id} onClick={() => setEditing(editing === t.id ? null : t.id)}>
                    Events
                  </button>
                  <button type="button" className={btn} aria-expanded={escalating === t.id} disabled={targets.length < 2} title={targets.length < 2 ? "Add another target to escalate to" : undefined} onClick={() => setEscalating(escalating === t.id ? null : t.id)}>
                    Escalate
                  </button>
                  <button type="button" className={btn} onClick={() => setOpen(open === t.id ? null : t.id)}>
                    Deliveries
                  </button>
                  <SureButton className={btn} label="Remove" sure="Sure? Remove" disabled={runner.busy !== null} onSure={() => void runner.run("remove", () => appsApi.removeNotifyTarget(project, t.id)).then(load)}>
                    <Trash2 className="size-3.5" />
                  </SureButton>
                </span>
              </div>
              {tested[t.id] && (
                <p role="status" className={`mt-1.5 text-[12px] ${tested[t.id].ok ? "text-muted" : "text-danger"}`}>
                  {tested[t.id].text}
                </p>
              )}
              {editing === t.id && (
                <EditEvents
                  current={t.events}
                  busy={runner.busy !== null}
                  onSave={async (events) => {
                    if (await runner.run("events", () => appsApi.updateNotifyTarget(project, t.id, { events }))) {
                      setEditing(null);
                      void load();
                    }
                  }}
                />
              )}
              {escalating === t.id && (
                <EditEscalation
                  target={t}
                  others={targets.filter((x) => x.id !== t.id)}
                  busy={runner.busy !== null}
                  onSave={async (escalate) => {
                    if (await runner.run("escalation", () => appsApi.updateNotifyTarget(project, t.id, { escalate }))) {
                      setEscalating(null);
                      void load();
                    }
                  }}
                />
              )}
              {open === t.id && <Deliveries project={project} target={t.id} />}
            </li>
          ))}
        </ul>
      )}
      {secret && (
        <div className="flex flex-wrap items-center gap-2 border-b border-line px-5 py-3 text-[12px]">
          <span className="text-muted">Its requests are signed with this secret; it isn't shown again:</span>
          <code className="font-mono text-fg">{secret}</code>
          <CopyButton id="secret" text={secret} copied={copied} onCopy={copy} />
        </div>
      )}
      {targets && targets.length > 0 && !adding ? (
        <div className="px-5 py-4">
          <button type="button" className={btn} onClick={() => setAdding(true)}>
            <Plus className="size-3.5" /> Add a target
          </button>
        </div>
      ) : (
        <form
          className="flex flex-wrap items-end gap-2 px-5 py-4"
          aria-label="Add a target"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <p className="w-full text-[12px] font-medium text-muted">Add a target</p>
          <select value={kind} onChange={(e) => setKind(e.target.value as NotifyTarget["kind"])} aria-label="Kind" className={`${input} w-28 text-[12px]`}>
            {KINDS.map((k) => (
              <option key={k.value} value={k.value}>
                {k.label}
              </option>
            ))}
          </select>
          {kind === "email" ? (
            <>
              <select value={to} onChange={(e) => setTo(e.target.value as NotifyEmailTo)} aria-label="To" className={`${input} w-32 text-[12px]`}>
                {EMAIL_TO.map((t) => (
                  <option key={t.value} value={t.value}>
                    {t.label}
                  </option>
                ))}
              </select>
              <p className="min-w-0 flex-1 text-[12px] text-muted">{EMAIL_TO.find((t) => t.value === to)?.hint} Each at their account's address, as the project's members are when it's sent.</p>
            </>
          ) : (
            <>
              <input
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder={KINDS.find((k) => k.value === kind)?.placeholder}
                aria-label={oncall ? "Key" : "URL"}
                type={oncall ? "password" : "text"}
                spellCheck={false}
                autoComplete="off"
                className={`${input} min-w-0 flex-1 font-mono text-[12px]`}
              />
              {oncall && (
                <select value={region} onChange={(e) => setRegion(e.target.value as "us" | "eu")} aria-label="Region" className={`${input} w-20 text-[12px]`}>
                  <option value="us">US</option>
                  <option value="eu">EU</option>
                </select>
              )}
            </>
          )}
          <EventChecks events={events} onChange={setEvents} />
          <input value={envs} onChange={(e) => setEnvs(e.target.value)} placeholder="every environment" aria-label="Only these environments (comma-separated)" title="Only these environments' events (comma-separated); empty: every environment" spellCheck={false} autoComplete="off" className={`${input} w-44 font-mono text-[12px]`} />
          {allError && <LoadError what="its services" error={allError} onRetry={() => void loadAll()} className="" />}
          {all.length > 1 && (
            <div className="flex flex-wrap gap-x-3 gap-y-1 text-[12px] text-muted" role="group" aria-label="Only these services (none: every one)">
              {all.map((s) => (
                <label key={s.id} className="inline-flex items-center gap-1">
                  <input type="checkbox" checked={only.includes(s.id)} onChange={(x) => setOnly((o) => (x.target.checked ? [...o, s.id] : o.filter((v) => v !== s.id)))} />
                  {s.name}
                </label>
              ))}
            </div>
          )}
          <label className="inline-flex items-center gap-1 text-[12px] text-muted" title="Each pull request's preview: its failed deploys and alerts too">
            <input type="checkbox" checked={previews} onChange={(e) => setPreviews(e.target.checked)} />
            Include previews
          </label>
          <button type="submit" className={primary} disabled={(kind !== "email" && !url.trim()) || !events.length || runner.busy !== null}>
            Add target
          </button>
          {adding && (
            <button type="button" className={btn} onClick={() => setAdding(false)}>
              Cancel
            </button>
          )}
        </form>
      )}
    </Panel>
  );
}

type Mine = "all" | "some" | "none";

/** The signed-in person's own email from the project (Vercel's, Netlify's, Render's and Railway's
 *  per-person settings): everything its email targets send them, only some events and
 *  environments, or none. It narrows what a target sends, never widens it; the operator has none. */
function YourNotifications({ project, reload, runner }: { project: string; reload: unknown; runner: Runner }) {
  const signedIn = useSession().status === "signed_in";
  const [mine, setMine] = useState<MyNotifications | null>(null);
  const [mode, setMode] = useState<Mine>("all");
  const [events, setEvents] = useState<NotifyEvent[]>([]);
  const [environments, setEnvironments] = useState<string[]>([]);
  const [saved, setSaved] = useState(false);
  const take = useCallback((m: MyNotifications) => {
    setMine(m);
    setMode(m.none ? "none" : m.events.length || m.environments.length ? "some" : "all");
    setEvents(m.events);
    setEnvironments(m.environments);
  }, []);
  // Read again when the targets change: which of them reach the person may have.
  const [mineError, setMineError] = useState<string | null>(null);
  const [retries, setRetries] = useState(0);
  useEffect(() => {
    if (!signedIn) return;
    appsApi.myNotifications(project).then(
      (m) => {
        take(m);
        setMineError(null);
      },
      (e: unknown) => setMineError(message(e)),
    );
  }, [project, signedIn, take, reload, retries]);
  if (signedIn && !mine && mineError)
    return <LoadError what="your notifications" error={mineError} onRetry={() => setRetries((n) => n + 1)} className="border-b border-line px-5 py-4 last:border-b-0" />;
  if (!signedIn || !mine) return null;
  // What there is to narrow: the events of the targets that reach them.
  const offered = EVENTS.filter((e) => mine.targets.some((t) => t.events.includes(e.value)));
  const shown = [...new Set([...mine.project_environments, ...environments])].sort();
  const toggle = <T,>(set: (f: (v: T[]) => T[]) => void, v: T, on: boolean) => set((vs) => (on ? [...vs, v] : vs.filter((x) => x !== v)));
  const save = async () => {
    const body = mode === "none" ? { none: true } : mode === "some" ? { events, environments } : {};
    const m = await runner.run("mine", () => appsApi.setMyNotifications(project, body));
    if (m) {
      take(m);
      setSaved(true);
      window.setTimeout(() => setSaved(false), 1600);
    }
  };
  return (
    <div className="border-b border-line px-5 py-4 last:border-b-0">
      <p className="text-[12px] font-medium text-muted">
        Your notifications <span className="font-normal text-subtle">· the project's email to you, at your account's address</span>
      </p>
      {mine.targets.length === 0 ? (
        <p className="mt-1.5 text-[12.5px] text-subtle">{mine.member ? "None of the project's email targets reach you." : "You have no role on this project, so its email doesn't reach you."}</p>
      ) : (
        <>
          <div className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 text-[13px]" role="radiogroup" aria-label="Your notifications">
            {(
              [
                ["all", "Everything", `what ${mine.targets.length === 1 ? "its target sends" : "its targets send"} you`],
                ["some", "Only some", "events and environments you pick"],
                ["none", "None", "no email from this project"],
              ] as const
            ).map(([value, label, hint]) => (
              <label key={value} className="inline-flex items-center gap-1.5">
                <input type="radio" name={`mine-${project}`} checked={mode === value} onChange={() => setMode(value)} />
                {label} <span className="text-[12px] text-subtle">{hint}</span>
              </label>
            ))}
          </div>
          {mode === "some" && (
            <div className="rise mt-3 space-y-2.5">
              <div className="flex flex-wrap gap-x-3 gap-y-1 text-[12px] text-muted" role="group" aria-label="Only these events (none: all of them)">
                {offered.map((e) => (
                  <label key={e.value} className="inline-flex items-center gap-1">
                    <input type="checkbox" checked={events.includes(e.value)} onChange={(x) => toggle(setEvents, e.value, x.target.checked)} />
                    {e.label}
                  </label>
                ))}
              </div>
              {shown.length > 0 && (
                <div className="flex flex-wrap gap-x-3 gap-y-1 text-[12px] text-muted" role="group" aria-label="Only these environments (none: every one)">
                  {shown.map((env) => (
                    <label key={env} className="inline-flex items-center gap-1 font-mono">
                      <input type="checkbox" checked={environments.includes(env)} onChange={(x) => toggle(setEnvironments, env, x.target.checked)} />
                      {env}
                    </label>
                  ))}
                </div>
              )}
              <p className="text-[12px] text-subtle">None ticked in a row: all of it. The project's own events (spend) come whatever the environment.</p>
            </div>
          )}
          <div className="mt-3 flex items-center gap-2">
            <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void save()}>
              Save
            </button>
            {saved && (
              <span className="rise inline-flex items-center gap-1 text-[12px] text-muted">
                <Check className="size-3.5" /> Saved
              </span>
            )}
            <span className="ml-auto text-[12px] text-subtle">Each email has a one-click unsubscribe that sets None.</span>
          </div>
        </>
      )}
    </div>
  );
}

function Deliveries({ project, target }: { project: string; target: string }) {
  const [list, setList] = useState<NotifyDelivery[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const load = () =>
    appsApi.notifyDeliveries(project, target).then(
      (l) => {
        setList(l);
        setFailed(null);
      },
      (e: unknown) => setFailed(message(e)),
    );
  useEffect(() => {
    void load();
  }, [project, target]);
  if (!list && failed) return <LoadError what="what was sent" error={failed} onRetry={() => void load()} className="mt-2" />;
  if (!list) return null;
  if (!list.length) return <p className="mt-2 text-[12px] text-subtle">Nothing sent yet.</p>;
  const redeliver = (id: string) => {
    setError(null);
    appsApi.redeliver(project, target, id).then(
      (d) => setList((l) => l && l.map((x) => (x.id === d.id ? d : x))),
      (e: unknown) => setError(e instanceof Error ? e.message : String(e)),
    );
  };
  return (
    <>
      <ul className="mt-2 space-y-1 font-mono text-[11.5px]">
        {list.slice(0, 10).map((d) => (
          <li key={d.id} className="flex items-center gap-3">
            <span className={d.status === "failed" ? "text-danger" : d.status === "pending" ? "text-accent" : "text-muted"}>{d.status}</span>
            <span className="text-fg">{d.kind}</span>
            <span className="text-subtle">{d.code ?? "—"}</span>
            <span className="min-w-0 flex-1 truncate text-subtle">{d.error ?? ""}</span>
            <span className="text-subtle">{since(d.at)}</span>
            {d.status !== "pending" && (
              <button type="button" className="min-h-6 font-sans text-[11.5px] text-muted hover:text-fg" onClick={() => redeliver(d.id)}>
                Redeliver
              </button>
            )}
          </li>
        ))}
      </ul>
      {error && <p className="mt-1 text-[12px] text-danger">{error}</p>}
    </>
  );
}

/** A target's events, changed in place. A resolved alert goes to whoever gets that alert. */
function EditEvents({ current, busy, onSave }: { current: NotifyEvent[]; busy: boolean; onSave: (events: NotifyEvent[]) => void }) {
  const [events, setEvents] = useState<NotifyEvent[]>(current);
  return (
    <div className="rise mt-3 space-y-3">
      <EventChecks events={events} onChange={setEvents} />
      <button type="button" className={btn} disabled={busy || events.length === 0} onClick={() => onSave(events)}>
        Save
      </button>
    </div>
  );
}

function targetName(targets: NotifyTarget[], id: string) {
  const t = targets.find((x) => x.id === id);
  return t ? `${KINDS.find((k) => k.value === t.kind)?.label ?? t.kind} ${t.host}` : id;
}

/** Where a target's unacknowledged alerts go, and after how long (Better Stack's escalation). */
function EditEscalation({ target, others, busy, onSave }: { target: NotifyTarget; others: NotifyTarget[]; busy: boolean; onSave: (e: NotifyEscalation | null) => void }) {
  const [after, setAfter] = useState(String(target.escalate?.after_min ?? 15));
  const [to, setTo] = useState(target.escalate?.to ?? others[0]?.id ?? "");
  const minutes = Number(after);
  const valid = Number.isInteger(minutes) && minutes >= 5 && minutes <= 1440 && to !== "";
  return (
    <div className="rise mt-3 flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <span>An alert no one acknowledges in</span>
      <input value={after} onChange={(e) => setAfter(e.target.value)} inputMode="numeric" aria-label="Minutes (5–1440)" className={`${input} w-16 font-mono text-[12px]`} />
      <span>minutes goes to</span>
      <select value={to} onChange={(e) => setTo(e.target.value)} aria-label="Escalate to" className={`${input} w-56 text-[12px]`}>
        {others.map((o) => (
          <option key={o.id} value={o.id}>
            {targetName(others, o.id)}
          </option>
        ))}
      </select>
      <button type="button" className={btn} disabled={busy || !valid} onClick={() => onSave({ after_min: minutes, to })}>
        Save
      </button>
      {target.escalate && (
        <button type="button" className={btn} disabled={busy} onClick={() => onSave(null)}>
          Stop escalating
        </button>
      )}
    </div>
  );
}

/** The project's open alerts, newest first, each acknowledged here (it stops escalating). */
function OpenAlerts({ project, runner }: { project: string; runner: Runner }) {
  const [alerts, setAlerts] = useState<OpenAlert[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(
    () =>
      appsApi.alerts(project).then(
        (a) => {
          setAlerts(a);
          setError(null);
        },
        (e: unknown) => setError(message(e)),
      ),
    [project],
  );
  useEffect(() => {
    void load();
  }, [load]);
  if (!alerts && error) return <LoadError what="its open alerts" error={error} onRetry={() => void load()} className="border-b border-line px-5 py-3" />;
  if (!alerts?.length) return null;
  return (
    <div className="border-b border-line px-5 py-3">
      <p className="mb-2 text-[12px] font-medium text-muted">Open alerts</p>
      <ul className="space-y-1.5">
        {alerts.map((a) => (
          <AlertRow key={a.id} alert={a} busy={runner.busy !== null} onAck={() => void runner.run("ack", () => appsApi.ackAlert(project, a.id)).then((r) => r && (load(), void refreshNeedsYou()))} />
        ))}
      </ul>
    </div>
  );
}

/** Closed alerts read at a time. */
const HISTORY_PAGE = 20;

/** The project's alerts that closed (kept 30 days), newest first: when each opened and closed,
 *  how long it lasted and who acknowledged it. "Earlier" reads the next page. */
function AlertHistory({ project }: { project: string }) {
  const [alerts, setAlerts] = useState<OpenAlert[]>([]);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const load = useCallback(
    (before?: number) => {
      setBusy(true);
      return appsApi
        .alerts(project, { state: "closed", before, limit: HISTORY_PAGE })
        .then(
          (page) => {
            setAlerts((had) => (before === undefined ? page : [...had, ...page]));
            setMore(page.length === HISTORY_PAGE);
            setFailed(null);
          },
          (e: unknown) => setFailed(e instanceof Error ? e.message : String(e)),
        )
        .finally(() => setBusy(false));
    },
    [project],
  );
  useEffect(() => {
    void load();
  }, [load]);
  if (!alerts.length && failed) return <LoadError what="its alert history" error={failed} onRetry={() => void load()} className="border-b border-line px-5 py-3" />;
  if (!alerts.length) return null;
  return (
    <div className="border-b border-line px-5 py-3">
      <p className="mb-2 text-[12px] font-medium text-muted">
        History <span className="font-normal text-subtle">· closed alerts, kept 30 days</span>
      </p>
      <ul className="space-y-2">
        {alerts.map((a) => (
          <HistoryRow key={a.id} alert={a} />
        ))}
      </ul>
      {failed && <p className="mt-2 text-[12px] text-danger">The next ones couldn't be read: {failed}</p>}
      {more && (
        <button type="button" className={`${btn} mt-3`} disabled={busy} onClick={() => void load(alerts[alerts.length - 1].seq)}>
          Earlier
        </button>
      )}
    </div>
  );
}

/** One closed alert: what it was about, from when to when, how long, and who acknowledged it. */
function HistoryRow({ alert: a }: { alert: OpenAlert }) {
  const closed = a.closed_at ?? a.opened_at;
  return (
    <li className="text-[13px]">
      <div className="flex flex-wrap items-center gap-2">
        <span className="size-1.5 rounded-full bg-subtle" aria-hidden />
        <span className="min-w-0 flex-1 break-words">{a.about}</span>
        {a.acked && (
          <span className="inline-flex items-center gap-1 text-[12px] text-muted" title={`Acknowledged ${clock(a.acked.at, true)}`}>
            <Check className="size-3.5" /> {a.acked.by}
          </span>
        )}
      </div>
      <p className="pl-3.5 text-[12px] text-subtle">
        <span className="font-mono">{clock(a.opened_at, true)}</span> to <span className="font-mono">{clock(closed, true)}</span> · lasted {lasted(closed - a.opened_at)}
        {a.escalated_at !== null && " · escalated"}
        {!a.acked && " · no one acknowledged it"}
      </p>
    </li>
  );
}

/** Ask the browser for notifications, so a new alert reaches you while roll is open in the background (lib/home-waiting.ts). */
function NotifyBrowser() {
  const [perm, setPerm] = useState<NotificationPermission | "unsupported">("unsupported");
  useEffect(() => setPerm(typeof Notification === "undefined" ? "unsupported" : Notification.permission), []);
  if (perm !== "default") return null;
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line px-5 py-3 text-[12.5px] text-muted">
      <p className="flex min-w-0 items-start gap-2">
        <BellRing className="mt-0.5 size-3.5 shrink-0" />A notification in this browser too when an alert opens, while roll is open in the background.
      </p>
      <button type="button" onClick={() => void Notification.requestPermission().then(setPerm)} className={btn}>
        Notify me
      </button>
    </div>
  );
}

/** One open alert: what it's about, since when, and who acknowledged it (or an Ack button). */
export function AlertRow({ alert: a, busy, onAck }: { alert: OpenAlert; busy: boolean; onAck: () => void }) {
  return (
    <li className="flex flex-wrap items-center gap-2 text-[13px]">
      <span className={`size-1.5 rounded-full ${a.acked ? "bg-subtle" : "bg-danger"}`} aria-hidden />
      <span className="min-w-0 flex-1 break-words">{a.about}</span>
      {/* On a phone, under what fired (beside it, that was three words a line). */}
      <span className="flex items-center gap-2 max-sm:w-full max-sm:pl-3.5">
        <span className="text-[12px] text-subtle">{since(a.opened_at)}</span>
        {a.escalated_at !== null && !a.acked && <span className="text-[12px] text-danger">escalated</span>}
        {a.acked ? (
          <span className="inline-flex items-center gap-1 text-[12px] text-muted">
            <Check className="size-3.5" /> {a.acked.by}
          </span>
        ) : (
          <button type="button" className={btn} disabled={busy} title="Stops its escalation; it stays open until it clears" onClick={onAck}>
            Acknowledge
          </button>
        )}
      </span>
    </li>
  );
}

/** The events, under what they're about (Vercel's and Linear's notification settings group theirs);
 *  one not listed here is under Other, so a new event shows before it's placed. */
const GROUPS: { title: string; events: NotifyEvent[] }[] = [
  { title: "Deploys", events: ["deploy.started", "deploy.ready", "rollout.waiting", "deploy.active", "deploy.failed", "crash_loop", "deploy.base_updated", "deploy.vulnerable"] },
  { title: "Alerts", events: ["alert.errors", "alert.latency", "alert.memory", "alert.cpu", "alert.capacity", "alert.metric", "alert.route", "alert.anomaly", "alert.slo", "alert.log", "alert.acked"] },
  { title: "Errors", events: ["error.new", "error.regressed"] },
  { title: "Instances", events: ["instance.crashed", "scale.out", "scale.in"] },
  { title: "Jobs and uptime", events: ["cron.failed", "job.failed", "heartbeat.missed", "check.down", "check.slow"] },
  { title: "Domains", events: ["domain.active", "domain.expiring", "domain.expired", "domain.tls_failed"] },
  { title: "Data", events: ["volume.backup_failed", "volume.full", "data.link_stopped"] },
  { title: "Spend", events: ["spend.alert", "spend.spike", "spend.limit"] },
  { title: "Security and access", events: ["alert.csp", "attack.mode", "visit.admitted", "visit.denied", "link.revoke_failed", "apps.egress_ips.changed", "audit"] },
];

/** Every event as a checkbox, a fieldset per group; a group's title ticks or clears all of it. */
function EventChecks({ events, onChange }: { events: NotifyEvent[]; onChange: (events: NotifyEvent[]) => void }) {
  const placed = new Set(GROUPS.flatMap((g) => g.events));
  const other = EVENTS.filter((e) => !placed.has(e.value)).map((e) => e.value);
  const groups = other.length ? [...GROUPS, { title: "Other", events: other }] : GROUPS;
  const label = (v: NotifyEvent) => EVENTS.find((e) => e.value === v)?.label ?? v;
  const toggle = (v: NotifyEvent, on: boolean) => onChange(on ? [...events.filter((x) => x !== v), v] : events.filter((x) => x !== v));
  return (
    <div className="grid gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-3">
      {groups.map((g) => {
        const shown = g.events.filter((v) => EVENTS.some((e) => e.value === v));
        const all = shown.every((v) => events.includes(v));
        const some = !all && shown.some((v) => events.includes(v));
        return (
          <fieldset key={g.title} className="min-w-0 space-y-1 text-[12px] text-muted">
            <legend className="mb-1">
              <label className="inline-flex items-center gap-1.5 font-medium text-fg">
                <input
                  type="checkbox"
                  checked={all}
                  ref={(el) => {
                    if (el) el.indeterminate = some;
                  }}
                  onChange={(x) => onChange(x.target.checked ? [...events.filter((v) => !shown.includes(v)), ...shown] : events.filter((v) => !shown.includes(v)))}
                  aria-label={`Every ${g.title.toLowerCase()} event`}
                />
                {g.title}
              </label>
            </legend>
            {shown.map((v) => (
              <label key={v} className="flex items-start gap-1.5 pl-0.5">
                <input type="checkbox" className="mt-0.5" checked={events.includes(v)} onChange={(x) => toggle(v, x.target.checked)} />
                <span className="min-w-0">{label(v)}</span>
              </label>
            ))}
          </fieldset>
        );
      })}
    </div>
  );
}
