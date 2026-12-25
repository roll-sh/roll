import type { NotifyEmailTo, NotifyEvent, NotifyTarget } from "@/lib/apps-api";
import { envName, sentence, stamp } from "../../resource/service/words";
import { few } from "./words";

type News = readonly (readonly [NotifyEvent, string])[];
/** Everything roll can tell about a project's apps, by what it's about. */
export const groups: readonly { name: string; news: News }[] = [
  {
    name: "Deploys",
    news: [
      ["deploy.failed", "A deploy failed"],
      ["crash_loop", "An app keeps crashing"],
      ["rollout.waiting", "A rollout waits for you"],
      ["deploy.ready", "A build waits to go live"],
      ["deploy.active", "A deploy went live"],
      ["deploy.started", "A deploy began"],
      ["deploy.base_updated", "A base image has an update"],
      ["deploy.vulnerable", "New known security holes"],
    ],
  },
  {
    name: "Requests and load",
    news: [
      ["alert.errors", "Too many requests fail"],
      ["alert.latency", "An app answers slowly"],
      ["alert.route", "One route fails or is slow"],
      ["alert.slo", "More fails than its goal allows"],
      ["alert.capacity", "More requests than it can take"],
      ["alert.memory", "Memory is nearly full"],
      ["alert.cpu", "The CPU is busy all the time"],
      ["alert.metric", "One of your own numbers"],
      ["alert.log", "A log line you watch for"],
      ["alert.anomaly", "Unusual for the hour"],
      ["alert.acked", "Somebody took a problem"],
    ],
  },
  {
    name: "Errors",
    news: [
      ["error.new", "A new error"],
      ["error.regressed", "A resolved error came back"],
    ],
  },
  {
    name: "Instances",
    news: [
      ["instance.crashed", "An instance crashed"],
      ["scale.out", "More instances run"],
      ["scale.in", "Fewer instances run"],
    ],
  },
  {
    name: "Schedules and checks",
    news: [
      ["cron.failed", "A schedule failed"],
      ["job.failed", "A job failed"],
      ["heartbeat.missed", "A heartbeat didn't come"],
      ["check.down", "An address doesn't answer"],
      ["check.slow", "An address answers slowly"],
    ],
  },
  {
    name: "Domains",
    news: [
      ["domain.active", "A domain works"],
      ["domain.expiring", "A domain isn't verified yet"],
      ["domain.expired", "A domain was removed"],
      ["domain.tls_failed", "A certificate failed"],
    ],
  },
  {
    name: "Data",
    news: [
      ["volume.full", "A disk is 90% full"],
      ["volume.backup_failed", "A backup failed"],
      ["data.copy_expiring", "A copy is about to stop following"],
      ["data.copy_slot_left", "A copy left its slot at its source"],
      ["data.link_stopped", "The link to a saved query stopped"],
    ],
  },
  {
    name: "Spending",
    news: [
      ["spend.alert", "It reached the amount you set"],
      ["spend.spike", "It jumped"],
      ["spend.limit", "It reached the limit"],
    ],
  },
  {
    name: "Visitors",
    news: [
      ["form.submitted", "Somebody sent a form"],
      ["visit.admitted", "Somebody signed in to an app"],
      ["visit.denied", "Somebody was turned away"],
    ],
  },
  {
    name: "Security",
    news: [
      ["attack.mode", "Attack mode went on"],
      ["alert.csp", "A page's policy blocked something new"],
      ["link.revoke_failed", "An old password still works after an hour"],
      ["apps.egress_ips.changed", "The addresses apps call from changed"],
      ["audit", "Every change people make"],
    ],
  },
];
export const all: readonly NotifyEvent[] = groups.flatMap((g) => g.news.map(([e]) => e));
const said = new Map<string, string>(groups.flatMap((g) => g.news));

/** What a new place gets when nobody says what: what goes wrong, or waits for somebody (`DEFAULT_EVENTS`, crates/apps-control/src/notify.rs). */
export const usual: readonly NotifyEvent[] = ["check.down", "check.slow", "heartbeat.missed", "alert.slo", "alert.anomaly", "deploy.failed", "rollout.waiting", "deploy.ready", "error.new", "error.regressed", "crash_loop", "spend.alert", "spend.spike", "spend.limit", "alert.memory", "alert.cpu", "alert.metric", "alert.errors", "alert.latency", "alert.capacity", "alert.log", "alert.route", "cron.failed", "domain.expiring", "domain.expired", "domain.tls_failed", "volume.backup_failed", "volume.full", "data.copy_expiring", "data.copy_slot_left", "data.link_stopped"];

type Kind = NotifyTarget["kind"];
/** Somebody is woken by it, so it's never told of these. */
const wakes = (kind: Kind) => kind === "pagerduty" || kind === "opsgenie";
export const never: readonly NotifyEvent[] = ["audit", "alert.acked"];
/** What there is to pick from for one place. */
export const offered = (kind: Kind) => (wakes(kind) ? all.filter((e) => !never.includes(e)) : all);

const same = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((x) => b.includes(x));
export type Much = "usual" | "all" | "some";
export const muchOf = (t: Pick<NotifyTarget, "kind" | "events">): Much => (same(t.events, usual) ? "usual" : offered(t.kind).every((e) => t.events.includes(e)) ? "all" : "some");

/** An event as the server names it, in a list of what was sent. */
export function wordsOf(kind: string): string {
  if (kind === "alert.resolved") return "A problem is over";
  if (kind === "alert.unacked") return "Somebody gave a problem back";
  if (kind.startsWith("audit.")) return "A change somebody made";
  if (kind === "test") return "A test";
  return said.get(kind) ?? sentence(kind.replace(/[._]/g, " "));
}

export const mailed: readonly (readonly [NotifyEmailTo, string, string])[] = [
  ["owner", "The owners", "the owners"],
  ["admins", "Admins and owners", "admins and owners"],
  ["members", "Everybody in the project", "everybody in the project"],
  ["author", "Whoever deployed", "whoever deployed"],
];

type Where = { kind: Kind; name: string; /** What it wants, as the field's example. */ example: string; /** Where somebody finds that. */ under: string; /** Whether what was typed is this one's. */ is?: RegExp; /** What's wrong with it otherwise. */ no?: string };
/** Everywhere news can go. */
export const places: readonly Where[] = [
  { kind: "slack", name: "Slack", example: "https://hooks.slack.com/services/…", under: "In Slack: Incoming Webhooks, add one to a channel and copy its address.", is: /^https:\/\/hooks\.slack\.com\/./i, no: "Slack's address starts with https://hooks.slack.com/" },
  { kind: "discord", name: "Discord", example: "https://discord.com/api/webhooks/…", under: "In Discord: the channel's settings, Integrations, Webhooks, then copy its address.", is: /^https:\/\/discord(app)?\.com\/api\/webhooks\/./i, no: "Discord's address starts with https://discord.com/api/webhooks/" },
  { kind: "email", name: "Email", example: "", under: "Everybody gets it at their own account's address." },
  { kind: "teams", name: "Microsoft Teams", example: "https://….logic.azure.com/…", under: "In Teams: the channel's Workflows, one that starts when a webhook request comes, then copy its address.", is: /^https:\/\/[^/]+\.(webhook\.office\.com|logic\.azure\.com|powerplatform\.com)(:\d+)?\//i, no: "Copy the address of a Teams workflow, it's at logic.azure.com or powerplatform.com" },
  { kind: "googlechat", name: "Google Chat", example: "https://chat.googleapis.com/v1/spaces/…", under: "In Google Chat: the space's Apps & integrations, Webhooks, then copy its address.", is: /^https:\/\/chat\.googleapis\.com\/v1\/spaces\/./i, no: "Google Chat's address starts with https://chat.googleapis.com/v1/spaces/" },
  { kind: "pagerduty", name: "PagerDuty", example: "Integration key", under: "In PagerDuty: the service's Integrations, Events API v2, then copy its key.", is: /^[\w-]{1,128}$/, no: "A key has only letters, numbers, - and _" },
  { kind: "opsgenie", name: "Opsgenie", example: "API key", under: "In Opsgenie: the team's Integrations, API, then copy its key.", is: /^[\w-]{1,128}$/, no: "A key has only letters, numbers, - and _" },
  { kind: "webhook", name: "Your own address", example: "https://example.com/roll", under: "Each message is signed. Its secret is shown once it's added.", is: /^https:\/\/[^\s/]+\S*$/i, no: "It needs an address that starts with https://" },
];
export const placeOf = (kind: Kind) => places.find((p) => p.kind === kind);
export const byKey = wakes;
/** Whose address it is, where that shows: pasted under another name, it's still that. */
export const known = (typed: string): Kind | undefined => (/^https:/i.test(typed) ? places.find((p) => p.kind !== "webhook" && !wakes(p.kind) && p.is?.test(typed))?.kind : undefined);

/** What one is called: two of the same tell each other apart by when they were added. */
export function nameOf(t: NotifyTarget, among: readonly NotifyTarget[] = []): string {
  const name = t.kind === "email" ? `Email to ${mailed.find(([v]) => v === (t.to ?? "owner"))![2]}` : t.kind === "webhook" ? t.host : t.kind === "chat" ? sentence(t.host.replace(/^(\w+): /, "$1, ")) : (placeOf(t.kind)?.name ?? t.kind);
  return among.some((x) => x.id !== t.id && nameOf(x) === name) ? `${name}, added ${stamp(t.created_at)}` : name;
}

/** "Slack gets everything", "The owners get everything". */
export function gets(t: NotifyTarget, what: string, among?: readonly NotifyTarget[]): string {
  if (t.kind !== "email") return `${nameOf(t, among)} gets ${what}`;
  const to = t.to ?? "owner";
  return `${sentence(mailed.find(([v]) => v === to)![2])} ${to === "owner" || to === "admins" ? "get" : "gets"} ${what}`;
}

const much: Record<Much, string> = { usual: "What goes wrong", all: "Everything", some: "" };
/** What it gets and where from, in a few words. `apps`: their names by id. */
export function getsOf(t: NotifyTarget, apps: ReadonlyMap<string, string>): string {
  const { events } = t;
  const what = much[muchOf(t)] || (events.length === 1 ? wordsOf(events[0]) : `${events.length} kinds of news`);
  return [what, fromOf(t, apps)].filter(Boolean).join(", ");
}
/** "web in Production". Nothing when it's from everywhere. */
export const fromOf = ({ services, environments }: Pick<NotifyTarget, "services" | "environments">, apps: ReadonlyMap<string, string>) =>
  [services.length ? few(services.map((id) => apps.get(id) ?? "an app that's gone"), 2) : "", environments.length ? few(environments.map(envName), 2) : ""].filter(Boolean).join(" in ");

/** Where it can send what nobody took: another place, that doesn't come back to it. */
export function after(t: NotifyTarget, among: readonly NotifyTarget[]): NotifyTarget[] {
  return among.filter((x) => {
    const seen = new Set<string>();
    for (let at: NotifyTarget | undefined = x; at && !seen.has(at.id); at = among.find((n) => n.id === at!.escalate?.to)) {
      if (at.id === t.id) return false;
      seen.add(at.id);
    }
    return true;
  });
}
