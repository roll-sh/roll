// Watcher: what a watch looks for, how often, whom it tells, and how it's doing, in words. And one
// of roll's own two kinds, written and read back.
import type { WatchRow } from "@/lib/search-watcher";
import { agoMs } from "@/lib/time";
import { inWords } from "../nosql/data";
import { patterns, whenOf, whenSays } from "./snapshots";

export type Watch = WatchRow["watch"] & { throttle_period_in_millis?: number };
export type Row = WatchRow & { watch: Watch };
type Any = Record<string, any>;

const SECONDS = { s: 1, m: 60, h: 3600, d: 86_400, w: 604_800 } as const;
/** "5m" in seconds, or 0. */
export function secondsOf(per: string): number {
  const m = /^([1-9]\d{0,5})([smhdw])$/.exec(per.trim());
  return m ? Number(m[1]) * SECONDS[m[2] as keyof typeof SECONDS] : 0;
}
/** "5 minutes", "hour". */
function span(per: string): string {
  const s = secondsOf(per);
  if (!s) return per;
  return s < 60 ? `${s} seconds` : inWords(s).replace(/^1 (?=[a-z]+$)/, "");
}
const LONG: Record<string, string> = { minute: "a minute", hour: "an hour", day: "a day" };

// --- roll's own two kinds -----------------------------------------------------------------------

export type Kind = "errors" | "silence";
export const KINDS: Record<Kind, { name: string; says: string }> = {
  errors: { name: "Too many of something", says: "More than some number of documents match, such as errors in a log" },
  silence: { name: "Nothing new arrives", says: "An app or a log shipper stopped sending" },
};
export type Typed = {
  id: string;
  kind: Kind;
  /** Names or patterns. */
  of: string[];
  /** The field that says when a document is from. */
  by: string;
  words: string;
  more: number;
  per: string;
  /** While it goes on: every time, or at most once in so long. */
  again: string;
  /** Where it's posted. Empty on one that has an address already leaves that as it is. */
  to: string;
};
export const WHERE = "tell";

const saysText = (t: Typed) =>
  t.kind === "errors"
    ? `{{ctx.payload.hits.total}} documents in ${t.of.join(", ")}${t.words.trim() ? ` match ${t.words.trim()}` : ""} in the last ${span(t.per)}`
    : `Nothing new in ${t.of.join(", ")} in the last ${span(t.per)}`;
/** Slack and Discord each want the words under a name of their own. */
function posted(host: string, id: string, text: string) {
  if (host === "hooks.slack.com") return { text: `${id}: ${text}` };
  if (/(^|\.)discord(app)?\.com$/.test(host)) return { content: `${id}: ${text}` };
  return { watch: id, text };
}

export function watchBody(t: Typed, was?: Watch): Any {
  const range = { range: { [t.by]: { gte: `now-${t.per}` } } };
  const words = t.kind === "errors" && t.words.trim();
  // What's typed is said as it is: two braces would begin a value.
  const text = saysText({ ...t, words: t.words.replaceAll("{{", "{ {") });
  const old = (was?.actions?.[WHERE] ?? was?.actions?.notify) as Any | undefined;
  const at = t.to.trim() ? { method: "post", url: t.to.trim() } : old?.webhook;
  const host = t.to.trim() ? new URL(t.to.trim()).hostname : at?.host;
  return {
    trigger: { schedule: { interval: t.per } },
    // Counted to the end, or more than 10,000 would never be seen.
    input: { search: { request: { indices: t.of, rest_total_hits_as_int: true, body: { size: 0, track_total_hits: true, query: { bool: { filter: words ? [range, { query_string: { query: words } }] : [range] } } } } } },
    condition: { compare: { "ctx.payload.hits.total": t.kind === "errors" ? { gt: t.more } : { eq: 0 } } },
    actions: {
      log: { logging: { text: `${t.id}: ${text}` } },
      ...(at && {
        [WHERE]: {
          ...(secondsOf(t.again) && { throttle_period_in_millis: secondsOf(t.again) * 1000 }),
          webhook: { ...at, headers: { ...at.headers, "Content-Type": "application/json" }, body: JSON.stringify(posted(host, t.id, text)) },
        },
      }),
    },
    metadata: { ...was?.metadata, roll_template: t.kind },
  };
}

/** One of roll's own, read back to change it. Not one that was changed by hand since into something the form can't say. */
export function typedOf({ _id: id, watch: w }: Row): Typed | undefined {
  const kind = w.metadata?.roll_template as Kind;
  const request = (w.input as Any)?.search?.request;
  const filter = request?.body?.query?.bool?.filter as Any[] | undefined;
  const ranged = filter?.[0]?.range as Any | undefined;
  const by = ranged && Object.keys(ranged)[0];
  const total = (w.condition as Any)?.compare?.["ctx.payload.hits.total"];
  const per = (w.trigger?.schedule as Any)?.interval;
  if (!KINDS[kind] || !by || typeof per !== "string" || !secondsOf(per) || ranged[by].gte !== `now-${per}` || Object.keys(ranged[by]).length > 1) return;
  if (filter!.length > 2 || (filter![1] && Object.keys(filter![1]).join() !== "query_string") || w.throttle_period_in_millis || (w as Any).transform) return;
  if (kind === "errors" ? typeof total?.gt !== "number" : total?.eq !== 0 || filter!.length > 1) return;
  const { log: _, notify, [WHERE]: tell = notify, ...others } = (w.actions ?? {}) as Any;
  if (Object.keys(others).length || (tell && !tell.webhook)) return;
  const quiet = tell?.throttle_period_in_millis;
  const again = quiet ? (Object.entries({ "1h": 3600, "1d": 86_400 }).find(([, s]) => s * 1000 === quiet)?.[0] ?? `${Math.round(quiet / 1000)}s`) : "";
  return { id, kind, of: request.indices ?? [], by, words: filter![1]?.query_string?.query ?? "", more: total.gt ?? 0, per, again, to: "" };
}

export function watchWrong(t: Typed, others: readonly string[]): string {
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(t.id)) return "Give it a name of small letters, digits, dashes and underscores.";
  if (others.includes(t.id)) return `There's a watch called ${t.id} already.`;
  if (!t.of.length) return "Say which indexes to look in.";
  if (!t.by) return "None of these has a date, so there's no telling what's new.";
  if (!secondsOf(t.per)) return "Say how often as 5m, 1h or 1d.";
  if (t.to.trim()) {
    const at = URL.canParse(t.to.trim()) && new URL(t.to.trim());
    if (!at || at.protocol !== "https:") return "The address to tell has to begin with https://.";
  }
  return "";
}
export const indexesOf = (text: string) => patterns(text);

// --- Any watch, in words ------------------------------------------------------------------------

const listed = (v: unknown) => (Array.isArray(v) ? v : [v]).filter((x) => typeof x === "string" && x) as string[];
export function looksFor(r: Row): string {
  const t = typedOf(r);
  if (t?.kind === "silence") return `Nothing new in ${t.of.join(", ")} for ${LONG[span(t.per)] ?? span(t.per)}`;
  if (t) return `More than ${t.more.toLocaleString("en")} in ${t.of.join(", ")}${t.words ? ` with ${t.words}` : ""}`;
  const input = (r.watch.input ?? {}) as Any;
  if (input.search) {
    const of = listed(input.search.request?.indices);
    return of.length ? `A search in ${of.join(", ")}` : "A search in every index";
  }
  if (input.http) return `What ${input.http.request?.host ?? "another server"} answers`;
  return input.chain ? "Several things, one after the other" : "A rule of its own";
}
export function looksWhen(w: Watch): string {
  const { timezone, ...s } = (w.trigger?.schedule ?? {}) as Any;
  const [kind, v] = Object.entries(s)[0] ?? [];
  if (kind === "interval") return `Every ${span(typeof v === "number" ? `${v}s` : String(v))}`;
  const zone = timezone ?? "UTC";
  if (kind === "cron" && listed(v).length === 1) return whenSays(whenOf(listed(v)[0]!, true), zone);
  if (kind === "daily" && listed(v?.at ?? "00:00").length === 1) return `Every day at ${listed(v?.at ?? "00:00")[0]} ${zone}`;
  return ({ hourly: "Every hour", daily: "Every day", weekly: "Every week", monthly: "Every month", yearly: "Every year" } as Record<string, string>)[kind ?? ""] ?? "On a schedule of its own";
}
/** How many seconds from one look to the next, when it's always as many. */
export function looksEvery(w: Watch): number {
  const v = (w.trigger?.schedule as Any)?.interval;
  return typeof v === "number" ? v : typeof v === "string" ? secondsOf(v) : 0;
}

const TELLS = ["webhook", "slack", "email", "pagerduty"] as const;
/** The ones of its actions that reach somebody. */
export const tellers = (w: Watch) => Object.entries((w.actions ?? {}) as Any).filter(([, a]) => TELLS.some((k) => a?.[k])).map(([id]) => id);
export function tells(w: Watch): string[] {
  return Object.values((w.actions ?? {}) as Any).flatMap((a: Any) => {
    if (a.webhook) {
      const host = String(a.webhook.host ?? "");
      return [host === "hooks.slack.com" ? "Slack" : /(^|\.)discord(app)?\.com$/.test(host) ? "Discord" : host || "an address"];
    }
    if (a.slack) return [listed(a.slack.message?.to).length ? `${listed(a.slack.message.to).join(", ")} on Slack` : "Slack"];
    if (a.email) return [listed(a.email.to).join(", ") || "email"];
    if (a.pagerduty) return ["PagerDuty"];
    if (a.index) return [`the index ${a.index.index}`];
    return [];
  });
}

export type Says = { says: string; bad?: true };
export function watchSays({ status: s, watch }: Pick<Row, "status" | "watch">, now = Date.now()): Says {
  if (s.state?.active === false) return { says: "Paused" };
  if (!s.last_checked) return { says: "Hasn't looked yet" };
  const at = agoMs(Date.parse(s.last_checked), now);
  if (s.execution_state === "failed") return { says: `Couldn't look, ${at}`, bad: true };
  if (untold(s)) return { says: `Couldn't send, ${at}`, bad: true };
  if (s.last_met_condition !== s.last_checked) return { says: `All quiet, ${at}` };
  return muted({ status: s, watch }) ? { says: "Still going on, muted" } : { says: `Still going on, seen ${at}`, bad: true };
}
const actions = (s: Row["status"]) => Object.values(s.actions ?? {});
/** The engine names an address that refused by its number only. */
const lower = (s: string) => s.replace(/^The address/, "the address");
const refused = (reason: string) => reason.replace(/^host \[(.+?)\] is a private address.*$/, "$1 is inside a private network, so roll can't get to it").replace(/^received \[(\d+)\] status code$/, (_, n: string) => `The address answered ${n}${n === "404" || n === "410" ? ", so it may be gone" : ""}`);
/** Why the last message didn't get there. The watch itself doesn't always say, and then its last look does. */
export const untold = (s: Row["status"], look?: Looked) => {
  const no = actions(s).find((a) => a.last_execution?.successful === false);
  return no && (refused(no.last_execution!.reason ?? "") || look?.why || "It wasn't said why");
};
export const goingOn = (s: Row["status"]) => s.state?.active !== false && !!s.last_checked && s.last_met_condition === s.last_checked;
type Seen = Pick<Row, "status" | "watch">;
const acked = ({ status, watch }: Seen, state: string) => tellers(watch).some((id) => status.actions?.[id]?.ack?.state === state);
/** Somebody knows, and wants no more messages until it's over. */
export const muted = (r: Seen) => acked(r, "acked");
export const mutes = (r: Seen) => goingOn(r.status) && acked(r, "ackable");
/** What needs somebody first, then by name. */
export const inOrder = (rows: readonly Row[]) => [...rows].sort((a, b) => Number(!!watchSays(b).bad) - Number(!!watchSays(a).bad) || a._id.localeCompare(b._id));

// --- What a look found --------------------------------------------------------------------------

export type Looked = { id: string; at: number; found?: number; met: boolean; told: boolean; says: string; bad?: true; /** Why the message didn't get there. */ why?: string };
/** None of the documents it found: only how many, and what came of it. */
export const LOOKS = ["state", "messages", "trigger_event.triggered_time", "exception.reason", "result.execution_time", "result.condition.met", "result.input.error", "result.input.payload.hits.total", "result.actions.id", "result.actions.type", "result.actions.status", "result.actions.reason", "result.actions.error"];
export function lookOf(id: string, r: Any, to: readonly string[]): Looked {
  const total = r.result?.input?.payload?.hits?.total;
  const found = typeof total === "number" ? total : typeof total?.value === "number" ? total.value : undefined;
  const did = ((r.result?.actions ?? []) as Any[]).filter((a) => to.includes(a.id));
  const met = r.result?.condition?.met === true;
  const failed = ((r.result?.actions ?? []) as Any[]).find((a) => a.status === "failure");
  const at = Date.parse(r.trigger_event?.triggered_time ?? r.result?.execution_time ?? "");
  const is = { id, at, found, met, told: did.some((a) => a.status === "success" || a.status === "partial_failure") };
  if (r.state === "failed" || (!r.result?.condition && r.state !== "executed")) return { ...is, says: `Couldn't look: ${r.exception?.reason ?? r.result?.input?.error?.reason ?? r.messages?.[0] ?? "it wasn't said why"}`, bad: true };
  const no = failed && refused(failed.reason ?? failed.error?.reason ?? failed.error?.root_cause?.[0]?.reason ?? "");
  if (failed) return { ...is, says: `Couldn't send: ${no ? lower(no) : "it wasn't said why"}`, bad: true, ...(no && { why: no }) };
  if (!met) return { ...is, says: "All quiet" };
  if (is.told) return { ...is, says: "Told" };
  if (did.some((a) => a.status === "acknowledged")) return { ...is, says: "Going on, muted" };
  if (did.some((a) => a.status === "throttled")) return { ...is, says: "Going on, told already" };
  return { ...is, says: "Going on" };
}
export const foundSays = (n: number | undefined) => (n === undefined ? "" : `${n === 0 ? "None" : n.toLocaleString("en")} found`);
