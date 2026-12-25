import { useEffect, useState } from "react";
import { appsApi, type AppEvent, type AuditChange } from "@/lib/apps-api";
import { Connecting, LoadError, Panel } from "../ui";
import { clock, message } from "./shared";

/** A setting's value as one short line: none for null, a string as it is, the rest as JSON. */
export function shownValue(v: unknown): string {
  if (v === null || v === undefined) return "none";
  if (typeof v === "string") return v === "" ? '""' : v;
  return JSON.stringify(v);
}

/** What an entry's `data.changes` says, a line each: a plain setting's before → after, the rest
 *  (a secret, a long value) by its key only. */
export function auditChanges(e: AppEvent): { key: string; before?: string; after?: string }[] {
  const changes = e.data?.changes;
  if (!Array.isArray(changes)) return [];
  return (changes as AuditChange[])
    .filter((c) => c && typeof c.key === "string")
    .map((c) => ("before" in c || "after" in c ? { key: c.key, before: shownValue(c.before), after: shownValue(c.after) } : { key: c.key }));
}

/** An audit entry's settings, a line each: before → after, or "changed" for one shown by key. */
export function ChangeLines({ event }: { event: AppEvent }) {
  const changes = auditChanges(event);
  if (changes.length === 0) return null;
  return (
    <ul className="mt-1 space-y-0.5 font-mono text-[11.5px]">
      {changes.map((c) => (
        <li key={c.key} className="flex min-w-0 gap-2">
          <span className="shrink-0 text-subtle">{c.key}</span>
          {c.before === undefined ? (
            <span className="text-subtle">changed</span>
          ) : (
            <span className="min-w-0 truncate" title={`${c.before} → ${c.after}`}>
              <span className="text-muted">{c.before}</span>
              <span className="px-1.5 text-subtle">→</span>
              <span className="text-fg">{c.after}</span>
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}

/** Names shown in a sentence before "and N more" (the whole list is the sentence's title). */
const NAMES_SHOWN = 8;

/** One entry of the audit trail as a sentence: what changed (names, never values). `all`: every
 *  name, else the first few and how many more (a variables import named 60). */
export function describe(e: AppEvent, all = false): string {
  const d = e.data as Record<string, unknown>;
  const list = (v: unknown) => {
    if (!Array.isArray(v) || !v.length) return null;
    const names = v as string[];
    return all || names.length <= NAMES_SHOWN ? names.join(", ") : `${names.slice(0, NAMES_SHOWN).join(", ")} and ${names.length - NAMES_SHOWN} more`;
  };
  const where = e.environment ? ` in ${e.environment}` : "";
  switch (e.kind) {
    case "audit.settings":
      return `changed ${list(d.changed) ?? "settings"}`;
    case "audit.variables": {
      const parts = [list(d.set) && `set ${list(d.set)}`, list(d.unset) && `removed ${list(d.unset)}`].filter(Boolean);
      return `${parts.join("; ") || "changed variables"}${where}`;
    }
    case "audit.variables.revealed":
      return `revealed the variables${where}`;
    case "audit.environment":
      return `changed ${list(d.changed) ?? "the environment"}${where}`;
    case "audit.environment.removed":
      return `deleted the environment ${e.environment}`;
    case "audit.domain.added":
      return `added ${String(d.hostname)}${where}`;
    case "audit.domain.removed":
      return `removed ${String(d.hostname)}${where}`;
    case "audit.domain.configured": {
      const at = { cloudflare: "Cloudflare", route53: "Route 53", clouddns: "Cloud DNS", digitalocean: "DigitalOcean" }[String(d.provider)] ?? String(d.provider);
      if (d.result === "written") return `wrote ${String(d.hostname)}'s records at ${at}${d.replace ? ", in place of its addresses" : ""}`;
      return d.result === "blocked" ? `asked ${at} for ${String(d.hostname)}'s records: its addresses are in the CNAME's way` : `asked ${at} for ${String(d.hostname)}'s records, which failed`;
    }
    case "audit.domain.redirect":
      return d.redirect_to ? `redirected ${String(d.hostname)} to ${String(d.redirect_to)}` : `stopped redirecting ${String(d.hostname)}`;
    case "audit.domain.port":
      return d.port ? `sent ${String(d.hostname)} to port ${String(d.port)}` : `sent ${String(d.hostname)} back to the service's port`;
    case "audit.link.added":
      return `linked ${String(d.kind)} ${String(d.ref)}`;
    case "audit.link.removed":
      return `unlinked ${String(d.kind)} ${String(d.ref)}`;
    case "audit.registry.set":
      return `set the registry login${d.server ? ` for ${String(d.server)}` : ""}`;
    case "audit.registry.removed":
      return "removed the registry login";
    case "audit.console.opened":
      return `opened a console${where}`;
    case "audit.instance.restarted":
      return `restarted ${String(d.instance ?? "an instance")}${d.scheduled ? ` on schedule (every ${String(d.every_h ?? "")} h)` : ""}${where}`;
    case "audit.deleted":
      return "deleted the service";
    case "audit.restored":
      return "restored the service";
    case "audit.drain.added":
      return `added a log drain to ${String(d.host ?? "a host")}`;
    case "audit.drain.changed":
      return `changed the log drain to ${String(d.host ?? "a host")}`;
    case "audit.drain.removed":
      return `removed the log drain to ${String(d.host ?? "a host")}`;
    case "audit.limits":
      return "changed the spend limits";
    case "audit.notification.added":
      return `added a ${String(d.kind ?? "notification")} target${d.host ? ` (${String(d.host)})` : ""}`;
    case "audit.notification.changed":
      return `changed the ${String(d.kind ?? "notification")} target${d.host ? ` (${String(d.host)})` : ""}`;
    case "audit.notification.removed":
      return `removed the ${String(d.kind ?? "notification")} target${d.host ? ` (${String(d.host)})` : ""}`;
    case "audit.chat.bound":
      return `bound a chat${d.to ? ` (${String(d.to)})` : ""}`;
    case "audit.signing.set":
      return `required signed images (${String(d.keys ?? 0)} ${d.keys === 1 ? "key" : "keys"})`;
    case "audit.signing.removed":
      return "removed the image signing rule";
    // What roll did or saw (its timeline).
    case "deploy.active":
      return `put a deployment live${where}`;
    case "deploy.failed":
      return `saw a deploy fail${where}: ${String(d.error ?? "no reason given")}`;
    case "deploy.skipped":
      return `skipped push ${String(d.revision ?? "").slice(0, 8)}${where}: its message says ${String(d.tag ?? "to")}`;
    case "crash_loop":
      return `saw it crash ${String(d.crashes ?? "")} times in 10 minutes${where}: ${String(d.last_error ?? "")}`;
    case "deploy.started":
      return `began building ${d.revision ? String(d.revision).slice(0, 8) : "a deploy"}${where}${d.reused ? " (an earlier build's image)" : ""}`;
    case "instance.crashed":
      return `saw an instance crash${where}: ${String(d.reason ?? "it exited")}`;
    case "scale.out":
    case "scale.in":
      return `scaled ${e.kind === "scale.out" ? "out" : "in"} from ${String(d.from ?? "")} to ${String(d.to ?? "")} instances${where} (${String(d.reason ?? "")})`;
    case "cron.failed":
      return `saw ${d.schedule ? String(d.schedule) : "a scheduled run"} fail${where}${d.exit_code != null ? ` (exit ${String(d.exit_code)})` : ""}`;
    case "job.failed":
      return `saw a job fail${where}${d.exit_code != null ? ` (exit ${String(d.exit_code)})` : ""}`;
    case "alert.metric":
      return `alerted: ${String(d.metric ?? "a metric")} at ${String(d.value ?? "")} (${d.above != null ? `above ${String(d.above)}` : `below ${String(d.below ?? "")}`} for ${String(d.minutes ?? "")} minutes)${where}`;
    case "visit.admitted":
      return `let ${String(d.who ?? "someone")} in (${String(d.how ?? "roll")})${where}`;
    case "visit.denied":
      return `turned ${String(d.who ?? "someone")} away (${String(d.how ?? "a provider")} vouched for them; access doesn't let them in)${where}`;
    case "alert.route": {
      const route = `${d.method ? `${String(d.method)} ` : ""}${String(d.route ?? "")}`;
      return d.kind === "latency"
        ? `alerted: ${route} at p95 ${String(d.value ?? "")} ms (the alert is at ${String(d.threshold ?? "")} ms)${where}`
        : `alerted: ${route} answered ${String(d.value ?? "")}% 5xx (the alert is at ${String(d.threshold ?? "")}%)${where}`;
    }
    case "alert.memory":
    case "alert.cpu":
    case "alert.errors":
    case "alert.latency":
    case "alert.capacity":
    case "alert.log": {
      if (d.share !== undefined) return `alerted: ${String(d.share)}% of ${String(d.requests ?? "")} requests took longer than ${String(d.seconds ?? "")} s (the alert is at ${String(d.threshold ?? "")}%)${where}`;
      // Each alert's unit: a share of the memory limit, of requests, milliseconds, or lines.
      const unit = e.kind === "alert.latency" ? " ms" : e.kind === "alert.log" ? " lines" : "%";
      const what = { "alert.memory": "memory", "alert.cpu": "CPU", "alert.errors": "5xx answers", "alert.latency": "p95 latency", "alert.capacity": "requests over capacity", "alert.log": `lines matching ${String(d.pattern ?? "")}` }[e.kind];
      return `alerted: ${what} at ${String(d.value ?? d.count ?? "")}${unit} (the alert is at ${String(d.threshold ?? "")}${unit})${where}`;
    }
    case "deploy.vulnerable": {
      const ids = Array.isArray(d.ids) && d.ids.length ? ` (${(d.ids as string[]).join(", ")})` : "";
      return `found new known vulnerabilities${where}: ${String(d.critical ?? 0)} critical, ${String(d.high ?? 0)} high${ids}`;
    }
    case "deploy.base_updated":
      return `saw its base image ${String(d.image ?? "")} updated${where}`;
    case "rollout.waiting":
      return `held a rollout at ${String(d.share ?? "")}% for someone to decide${where}`;
    case "deploy.ready":
      return `built a deployment that waits to go live${where}`;
    case "error.new":
      return `saw a new error${where}: ${String(d.name ?? "an error")}`;
    case "audit.schedule.run":
      return `ran ${String(d.schedule ?? "a schedule")}${where}, before it was due`;
    case "alert.resolved":
      if (d.alert === "cron.failed") return d.removed ? `stopped watching ${String(d.schedule ?? "its schedule")}, which doesn't run any more${where}` : `saw ${String(d.schedule ?? "its schedule")} work again${where}`;
      if (d.alert === "alert.route") return `cleared the ${d.method ? `${String(d.method)} ` : ""}${String(d.route ?? "")} ${d.kind === "latency" ? "latency" : "5xx"} alert${where}`;
      return `cleared the ${String(d.alert ?? "alert.").slice(6)} alert${where}`;
    case "domain.active":
      return `put ${String(d.hostname)} live${where}`;
    case "domain.expiring":
      return `warned ${String(d.hostname)} is removed tomorrow unless it verifies`;
    case "domain.expired":
      return d.reason === "claimed" ? `lost ${String(d.hostname)}: whoever holds its DNS proved it and took it` : `removed ${String(d.hostname)}: unverified for 7 days`;
    case "volume.full":
      return `saw the volume reach ${String(d.pct ?? "")}% of its ${String(d.size_gb ?? "")} GB${where}`;
    case "data.copy_expiring":
      return `warned copy ${String(d.copy ?? "")} into postgres ${String(d.database ?? "")} stops following its source tomorrow unless it's cut over`;
    case "data.copy_cutover_recovered":
      return d.outcome === "put_back"
        ? `put back what copy ${String(d.copy ?? "")}'s stopped cutover had stopped; it follows its source again`
        : `${d.outcome === "redeployed" ? "finished" : "couldn't finish"} copy ${String(d.copy ?? "")}'s stopped cutover onto postgres ${String(d.database ?? "")}: ${String(d.said ?? "")}`;
    case "data.link_stopped":
      return `stopped a link to saved query ${String(d.name ?? "")}: its maker ${String(d.maker ?? "")} can no longer ${d.why === "database" ? `read postgres ${String(d.database ?? "")}` : "make links to it"}`;
    case "data.copy_slot_left":
      return `couldn't drop copy ${String(d.copy ?? "")}'s slot on its source: run ${String(d.sql ?? "")} there`;
    case "volume.backup_failed":
      return `couldn't back up the volume${where}: ${String(d.error ?? "no reason given")}`;
    case "domain.tls_failed":
      return `saw ${String(d.hostname)}'s certificate fail: ${String(d.error ?? "")}`;
    case "spend.alert":
    case "spend.limit":
      return e.kind === "spend.limit" ? "paused the project at its spending limit" : "alerted on the project's spend";
    default:
      return e.kind.replace(/^audit\./, "");
  }
}

/** A service's audit log: who changed what (variables by name, never their values), the people's
 *  part of its events (the Events tab has the rest). */
export function ActivityPanel({ service }: { service: string }) {
  const [events, setEvents] = useState<AppEvent[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    appsApi.activity(service).then(
      (e) => {
        setEvents(e);
        setError(null);
      },
      (e: unknown) => setError(message(e)),
    );
  useEffect(() => {
    void load();
  }, [service]);
  return (
    <Panel title="Audit log">
      {events === null && error ? (
        <LoadError what="its audit log" error={error} onRetry={() => void load()} />
      ) : events === null ? (
        <div className="px-5 py-4 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : events.length === 0 ? (
        <p className="px-5 py-4 text-[13px] text-muted">Nothing changed yet. Who changed settings, variables, environments, domains and links shows here (90 days); the Events tab has deploys, alerts and the rest.</p>
      ) : (
        <ul className="max-h-80 divide-y divide-line overflow-auto">
          {events.map((e) => {
            const who = typeof e.data?.actor === "string" ? (e.data.actor as string) : null;
            return (
              <li key={e.seq} className="flex gap-3 px-5 py-2 text-[12.5px] max-sm:flex-wrap max-sm:gap-y-0.5">
                <span className="shrink-0 font-mono text-[11.5px] text-subtle tabular-nums max-sm:basis-full">{clock(e.at, true)}</span>
                <span className="min-w-0 flex-1">
                  <span className="text-fg">{who ?? "the operator"}</span> <Sentence event={e} />
                  <ChangeLines event={e} />
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </Panel>
  );
}

/**
 * A service's timeline (Render's Events): what roll did and saw (deploys, failures, crash loops,
 * alerts, domains) and what people changed, newest first, refreshed as it changes.
 */
export function EventsTab({ service, changed }: { service: string; changed: string }) {
  const [events, setEvents] = useState<AppEvent[] | null>(null);
  // Older pages read so far, and whether there may be more (a page comes back full).
  const [older, setOlder] = useState<AppEvent[]>([]);
  const [more, setMore] = useState(false);
  useEffect(() => {
    appsApi.activity(service, true).then(
      (e) => {
        setEvents(e);
        setOlder([]);
        setMore(e.length >= PAGE);
      },
      () => setEvents([]),
    );
  }, [service, changed]);
  const all = [...(events ?? []), ...older];
  const back = () => {
    const last = all[all.length - 1];
    if (!last) return;
    appsApi.activity(service, true, last.seq).then((e) => {
      setOlder((o) => [...o, ...e]);
      setMore(e.length >= PAGE);
    });
  };
  return (
    <Panel title="Events">
      {events === null ? (
        <div className="px-5 py-4 text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : events.length === 0 ? (
        <p className="px-5 py-4 text-[13px] text-muted">Nothing yet. Deploys, failures, crash loops, alerts, domains and changes people make show here.</p>
      ) : (
        <ul className="divide-y divide-line">
          {all.map((e) => {
            const bad = /failed|crash_loop|alert\.|expired|spend\.limit/.test(e.kind);
            const who = e.kind.startsWith("audit.") ? (typeof e.data?.actor === "string" ? (e.data.actor as string) : "the operator") : "roll";
            return (
              // On a phone its time is a row above it (beside, it took a third of the width).
              <li key={e.seq} className="flex gap-3 px-5 py-2.5 text-[12.5px] max-sm:flex-wrap max-sm:gap-y-0.5">
                <span className="shrink-0 font-mono text-[11.5px] text-subtle tabular-nums max-sm:basis-full">{clock(e.at, true)}</span>
                <i className={`mt-1.5 size-1.5 shrink-0 rounded-full ${bad ? "bg-danger" : who === "roll" ? "bg-subtle" : "bg-accent"}`} />
                <span className="min-w-0 flex-1 break-words">
                  <span className="text-fg">{who}</span> <Sentence event={e} />
                </span>
              </li>
            );
          })}
          {more && (
            <li className="px-5 py-2.5">
              <button type="button" className="text-[12px] text-muted hover:text-fg" onClick={back}>
                Older events
              </button>
            </li>
          )}
        </ul>
      )}
    </Panel>
  );
}

/** A page of the timeline (the API's). */
const PAGE = 200;

/** An event's sentence; one that names fewer than it changed has all of them as its title. */
export function Sentence({ event }: { event: AppEvent }) {
  const short = describe(event);
  const full = describe(event, true);
  return (
    <span className="text-muted" title={full !== short ? full : undefined}>
      {short}
    </span>
  );
}
