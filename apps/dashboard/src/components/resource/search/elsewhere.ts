import { EXPORT_STREAMS, exactStreamsError, exportTargetNameError, formatCount, type ExportEncoding, type ExportStream, type SearchExport, type SearchExportBody, type SearchExportStream } from "@/lib/search-api";
import { agoMs } from "@/lib/time";
import { clockAt } from "../trace";

/** Where a cluster's numbers and logs are sent to, in the page's words: no React, nothing asked for. */
export const PARTS: Record<ExportStream, string> = { metrics: "Numbers", slowlog: "Slow searches", audit: "Log" };
export type To = "grafana" | "datadog" | "other";
export const CALLED: Record<To, string> = { grafana: "Grafana Cloud", datadog: "Datadog", other: "Something else" };
export const SITES = ["datadoghq.com", "us3.datadoghq.com", "us5.datadoghq.com", "datadoghq.eu", "ap1.datadoghq.com", "ap2.datadoghq.com"].map((s) => [s, s] as const);

const parsed = (url: string) => (URL.canParse(url.trim()) ? new URL(url.trim()) : undefined);
export const hostOf = (url: string) => parsed(url)?.host ?? url;
export function toOf(url: string): To {
  const host = parsed(url)?.hostname ?? "";
  return /(^|\.)grafana\.net$/.test(host) ? "grafana" : /(^|\.)(datadoghq\.(com|eu)|ddog-gov\.com)$/.test(host) ? "datadog" : "other";
}
/** A key only goes where it was given for: another scheme, host or port needs it again. */
export const moved = (had: SearchExport | undefined, url: string) => !!had?.headers.length && !!parsed(url) && parsed(url)!.origin !== parsed(had.url)?.origin;
export const partsOf = (x: SearchExport) => EXPORT_STREAMS.filter((s) => x.streams[s]);

const one = (n: number, what: string) => `${formatCount(n)} ${what}${n === 1 ? "" : "s"}`;
export function stateOf(x: SearchExport, now = Date.now()): { says: string; bad?: boolean } {
  if (x.status === "paused") return { says: "Stopped: who set it up can't manage this any more", bad: true };
  if (x.status === "failing") return { says: "Not getting through", bad: true };
  const last = Math.max(0, ...partsOf(x).map((s) => x.streams[s]!.last_success_at ?? 0));
  return { says: last ? `Sent ${agoMs(last, now)}` : "Nothing sent yet" };
}
export function testSays(x: SearchExport, now = Date.now()): { says: string; bad?: boolean } | undefined {
  const t = x.test;
  if (!t) return undefined;
  if ("state" in t) return { says: "Sending a test…" };
  return t.ok ? { says: `The test arrived ${agoMs(t.at, now)}.` } : { says: `The test ${agoMs(t.at, now)} didn't arrive: ${t.error ?? "no answer"}`, bad: true };
}
export function sentOf(s: SearchExportStream, now = Date.now()): string {
  if (!s.last_success_at) return "Nothing sent yet";
  return `${one(s.records, "entry").replace(/entrys$/, "entries")} sent, the last ${agoMs(s.last_success_at, now)}${s.rejected ? `. ${formatCount(s.rejected)} weren't taken` : ""}`;
}
/** Why a part waits. Nothing behind what's held is left out, it only comes later. */
export function heldSays(part: ExportStream, s: SearchExportStream): string | undefined {
  if (s.state !== "error") return undefined;
  const again = s.retry_at ? ` Trying again at ${clockAt(s.retry_at / 1000)}.` : "";
  return `${PARTS[part]} wait${part === "audit" ? "s" : ""}: ${(s.last_error ?? "no answer").replace(/([^.!?])$/, "$1.")}${s.failures > 1 ? ` ${s.failures} times in a row.` : ""}${again}`;
}
export const skippedSays = (part: ExportStream, n: number | null) => (n === null ? "Left out one file of the log that couldn't be read." : `Left out ${one(n, "entry").replace(/entrys$/, "entries")} of: ${PARTS[part].toLowerCase()}. The rest goes on.`);

/** A name nothing else has, for the CLI and the address. */
export function freeName(to: To, taken: readonly string[]) {
  const name = to === "other" ? "collector" : to;
  if (!taken.includes(name)) return name;
  for (let n = 2; ; n++) if (!taken.includes(`${name}-${n}`)) return `${name}-${n}`;
}

export type Asked = {
  to: To;
  had?: SearchExport;
  taken: readonly string[];
  parts: readonly ExportStream[];
  encoding: ExportEncoding;
  exact: boolean;
  /** A key was given with it. Else what it has stays. */
  key: boolean;
  site: string;
  headers: readonly { name: string; value: string }[];
  said: (field: string) => string;
};
/** What's sent to roll for what was typed, or what's wrong with it. */
export function targetOf({ to, had, taken, parts, encoding, exact, key, site, headers, said }: Asked): { wrong: string } | { name: string; body: SearchExportBody } {
  const name = had?.name ?? (said("name") || freeName(to, taken));
  if (!had) {
    const no = exportTargetNameError(name);
    if (no) return { wrong: no };
    if (taken.includes(name)) return { wrong: `There's one called ${name} already.` };
  }
  let url = !had && to === "datadog" ? `https://otlp.${site}` : said("url");
  if (!/^https:\/\/[^\s/]+\S*$/.test(url)) return { wrong: "Write the address with https:// in front." };
  // roll adds these itself, so pasted with one of them it would stand there twice.
  if (!exact) url = url.replace(/\/v1\/(metrics|logs)\/?$/, "");
  if (!parts.length) return { wrong: "Choose at least one thing to send." };
  if (exactStreamsError(exact, parts)) return { wrong: "An address used as it is takes numbers alone, or slow searches and the log. Add another one for the rest." };
  const body: SearchExportBody = { url, exact, streams: [...parts] };
  // Datadog takes its logs only this way, and its numbers too.
  const as = !had && to === "datadog" ? "protobuf" : encoding;
  if (as !== (had?.encoding ?? "json")) body.encoding = as;
  if (!key) return { name, body };
  if (to === "grafana") {
    const [id, token] = [said("id"), said("token")];
    if (!id || !token) return { wrong: "It needs both the instance ID and the token." };
    if (!/^[\x21-\x7e]+$/.test(id + token)) return { wrong: "The instance ID and the token have no spaces in them." };
    body.headers = { Authorization: `Basic ${btoa(`${id}:${token}`)}` };
  } else if (to === "datadog") {
    const token = said("token");
    if (!token) return { wrong: "It needs an API key." };
    body.headers = { "dd-api-key": token };
  } else {
    const given = headers.map((h) => ({ name: h.name || (h.value ? "Authorization" : ""), value: h.value })).filter((h) => h.name);
    const empty = given.find((h) => !h.value);
    if (empty) return { wrong: `Write what ${empty.name} is, or take it out.` };
    if (new Set(given.map((h) => h.name.toLowerCase())).size < given.length) return { wrong: "Two headers have the same name." };
    body.headers = Object.fromEntries(given.map((h) => [h.name, h.value]));
  }
  return { name, body };
}
