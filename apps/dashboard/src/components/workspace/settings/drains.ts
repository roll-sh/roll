import type { DrainFormat, DrainSource, LogDrain } from "@/lib/apps-api";
import { parseHeaders } from "@/lib/apps-function";
import { ago, stamp } from "../../resource/service/words";
import { fromOf } from "./news";
import { few } from "./words";

/** What a copy can be made of. */
export const sources: readonly (readonly [DrainSource, string])[] = [
  ["runtime", "What apps write"],
  ["http", "Requests"],
  ["build", "Builds"],
  ["audit", "Who changed what"],
  ["traces", "Traces"],
  ["metrics", "Metrics"],
];
export const sent = (on: readonly DrainSource[]) =>
  on.length === sources.length ? "Everything" : few(sources.filter(([s]) => on.includes(s)).map(([, name], i) => (i ? name[0].toLowerCase() + name.slice(1) : name)), 1);

/** How it goes to an address. Into a search it goes as roll does that. */
export type Way = Exclude<DrainFormat, "search">;
/** The ways an https address can take it: only whoever has it knows which. */
export const ways: readonly (readonly [Way, string])[] = [
  ["ndjson", "JSON lines"],
  ["otlp", "OpenTelemetry"],
  ["s3", "Files in a bucket"],
];
export const wayOf: Record<Way, string> = { ndjson: "Sent as JSON lines.", otlp: "Sent as OpenTelemetry.", syslog: "Sent as syslog, over TLS.", s3: "Files of JSON lines, in folders by the hour." };

type Service = {
  name: string;
  at: RegExp;
  bucket?: true;
  /** The headers its key goes in. Only for those whose pages say they take what roll sends. */
  key?: (key: string) => Record<string, string>;
  /** The one way its key is all it wants. */
  only?: Way;
  /** Where somebody finds the key. */
  under?: string;
  /** Its pages name no form that roll sends. */
  unsure?: true;
};
const bearer = (key: string) => ({ Authorization: `Bearer ${key.replace(/^Bearer\s+/i, "")}` });
/** Those whose address says whose it is. What each takes is from its own page beside it, read on 24 December 2026. */
const known: readonly Service[] = [
  // A list in JSON, up to 1,000 logs: https://docs.datadoghq.com/api/latest/logs/#send-logs. As OpenTelemetry only protobuf is named: https://docs.datadoghq.com/opentelemetry/setup/otlp_ingest/logs/
  { name: "Datadog", at: /(^|\.)(datadoghq\.(com|eu)|ddog-gov\.com)$/, unsure: true },
  // JSON lines at the host itself: https://betterstack.com/docs/logs/ingesting-data/http/logs/
  { name: "Better Stack", at: /(^|\.)(betterstack|betterstackdata)\.com$/, key: bearer, only: "ndjson", under: "In Better Stack: the source's token, on its page." },
  // JSON lines at /v1/ingest/<dataset>: https://axiom.co/docs/restapi/ingest. As OpenTelemetry it wants the dataset in a header too: https://axiom.co/docs/send-data/opentelemetry
  { name: "Axiom", at: /(^|\.)axiom\.co$/, key: bearer, only: "ndjson", under: "In Axiom: Settings, API tokens, one that may ingest." },
  // One JSON object or a list of its own shape: https://docs.newrelic.com/docs/logs/log-api/introduction-log-api/. As OpenTelemetry only protobuf is named: https://docs.newrelic.com/docs/opentelemetry/best-practices/opentelemetry-otlp/
  { name: "New Relic", at: /(^|\.)(newrelic\.com|nr-data\.net)$/, unsure: true },
  // OpenTelemetry as JSON at /v1/logs, no lines: https://docs.honeycomb.io/send-data/opentelemetry/
  { name: "Honeycomb", at: /(^|\.)honeycomb\.io$/, key: (key) => ({ "x-honeycomb-team": key }), only: "otlp", under: "In Honeycomb: the environment's settings, API Keys, an ingest key." },
  { name: "Grafana Cloud", at: /(^|\.)grafana\.net$/ },
  { name: "Papertrail", at: /(^|\.)papertrailapp\.com$/ },
  { name: "Amazon S3", at: /(^|\.)s3[.-]([\w-]+\.)?amazonaws\.com$/, bucket: true },
  { name: "Cloudflare R2", at: /(^|\.)r2\.cloudflarestorage\.com$/, bucket: true },
];
export const serviceOf = (host: string) => known.find((s) => s.at.test(host));
/** Where Datadog takes logs, by the address somebody has it open at: `app.datadoghq.com`, `us5.datadoghq.com`, `app.datadoghq.eu`. */
const datadogs = /^https:\/\/(?:app\.)?((?:[a-z]+\d\.)?(?:datadoghq|ddog-gov)\.com|datadoghq\.eu)(?:[/?#].*)?$/i;
/** Whether its key is all it asks for. */
export const byKey = (host: string, way: Way) => {
  const service = serviceOf(host);
  return service?.key && (!service.only || service.only === way) ? service : undefined;
};
/** A bucket's own name for where it is, which its key is signed with, where its address says. */
export const regionOf = (host: string) => /^s3[.-]([a-z]{2,}(-[a-z]+)+-\d+)\./.exec(host)?.[1] ?? (host.endsWith(".r2.cloudflarestorage.com") ? "auto" : undefined);

export type Read = { url: string; host: string; way: Way; /** It was the service's own page, so it goes where that takes logs instead. */ moved?: string };
/** An address somebody pasted, as what it is: a name and a port is a syslog server, and a bucket's own host is its path (as the server takes it). */
export function read(typed: string): Read | undefined {
  let url = typed.trim();
  if (/^[\w.-]+:\d+\/?$/.test(url)) url = "syslog+tls://" + url;
  else if (!/^[a-z][a-z+]*:\/\//i.test(url)) url = "https://" + url;
  url = url.replace(/^https:\/\/([\w.-]+)\.(s3[.-](?:[\w-]+\.)?amazonaws\.com)(?:\/|$)/i, "https://$2/$1/").replace(/([^/])\/$/, "$1");
  const site = datadogs.exec(url)?.[1].toLowerCase();
  if (site) url = `https://http-intake.logs.${site}/api/v2/logs`;
  let moved = site && "Datadog";
  try {
    const typed = new URL(url);
    const of = typed.protocol === "https:" ? serviceOf(typed.hostname)?.name : undefined;
    // Each has one address for logs, whichever of its own somebody has at hand.
    if (of === "Honeycomb") {
      url = `https://api.${/(^|\.)eu1\./.test(typed.hostname) ? "eu1." : ""}honeycomb.io/v1/logs`;
      if (!typed.hostname.startsWith("api.")) moved = of;
    } else if (of === "Better Stack" && typed.pathname === "/v1/logs") url = typed.origin;
    const { hostname: host, pathname, protocol } = new URL(url);
    if (!/^(https?|syslog(\+tls)?):$/.test(protocol) || !/\.|^localhost$|^\[/.test(host)) return;
    const way = protocol.startsWith("syslog") ? "syslog" : serviceOf(host)?.bucket || /^s3[.-]/.test(host) ? "s3" : /\/v1\/logs$/.test(pathname) ? "otlp" : "ndjson";
    return { url, host, way, ...(moved && { moved }) };
  } catch {
    return;
  }
}
/** What's missing in it for that way, if anything is. */
export function lacks({ url }: Read, way: Way): string | undefined {
  if (way === "syslog") return /^syslog(\+tls)?:\/\/[^/\s]+:\d+$/i.test(url) ? undefined : "A syslog address is a name and a port, such as logs.example.com:6514";
  if (/\s/.test(url)) return "An address has no spaces";
  if (way === "s3" && !/^https?:\/\/[^/]+\/[\w.-]+(\/[\w./-]*)?$/i.test(url)) return "It needs the bucket's name after the host, such as https://s3.example.com/my-logs";
}

/** What signs in with it, from the form that asked for it: the headers, or what's wrong with what was typed. */
export function headersOf(said: (field: string) => string, host: string, way: Way): Record<string, string> | string {
  if (way === "syslog") return {};
  if (way === "s3") {
    const region = said("region") || regionOf(host);
    return { "aws-access-key-id": said("id"), "aws-secret-access-key": said("secret"), ...(region && { "aws-region": region }) };
  }
  const key = said("key");
  if (key) return byKey(host, way)!.key!(key);
  const headers = parseHeaders(said("headers"));
  return typeof headers === "string" || Object.values(headers).includes("") ? "Each line is a name, a colon and what it holds, such as Authorization: Bearer …" : headers;
}

/** It goes into something of the project's, with a key roll made for it. */
export const ours = (d: LogDrain) => d.format === "search" || d.headers.includes("x-roll-own");
type Named = (ref: string) => string | undefined;
/** The name of the search it goes into, where somebody here can still know it. Before they had ids, that was it. */
export const searchOf = (d: LogDrain, search: Named) => d.cluster && (search(d.cluster) ?? (d.cluster.startsWith("srch_") ? undefined : d.cluster));
/** What one is called: two of the same tell each other apart by when they were added. `search`: a search's name. */
export function nameOf(d: LogDrain, among: readonly LogDrain[] = [], search: Named = (ref) => ref): string {
  const name = d.format === "search" ? searchOf(d, search) || "A search" : ours(d) ? "A roll bucket" : (serviceOf(d.host)?.name ?? d.host);
  return among.some((x) => x.id !== d.id && nameOf(x, [], search) === name) ? `${name}, added ${stamp(d.created_at)}` : name;
}
/** The same inside a sentence. */
export const within = (name: string) => name.replace(/^A (?=roll bucket|search\b)/, "a ");
type Why = readonly [string, string];
/** Why nothing is sent to one, in a few words and after its name. */
const why: Partial<Record<string, Why>> = {
  elsewhere: ["another project has it", "belongs to another project now"],
  off_canvas: ["it left the project", "isn't in this project any more"],
  gone: ["it's gone", "isn't there any more"],
};
/** All that can be said to whoever doesn't see the project it's in, and of a reason that's newer than this page. */
const notOurs: Why = ["not this project's any more", "isn't this project's any more"];
export const whyOf = (d: LogDrain, stop: string, search: Named) => `The ${d.format === "search" ? `search ${searchOf(d, search) || "it went into"}` : "bucket it went into"} ${(why[stop] ?? notOurs)[1]}.`;
/** What it's sent and where from, in a few words, or what's not as somebody expects. `apps`: their names by id. */
export const saysOf = (d: LogDrain, apps: ReadonlyMap<string, string>) =>
  d.stopped
    ? `Stopped, ${(why[d.stopped] ?? notOurs)[0]}`
    : d.dropped && Date.now() - d.dropped.at < 86_400_000
      ? "Some lines didn't get there"
      : [sent(d.sources), fromOf(d, apps)].filter(Boolean).join(", ");
/** What it never got, all told. */
export const lostOf = ({ lines, at }: NonNullable<LogDrain["dropped"]>) => (lines === 1 ? `1 line didn't get there, ${ago(at)}.` : `${lines.toLocaleString("en-US")} lines didn't get there, the last ones ${ago(at)}.`);
