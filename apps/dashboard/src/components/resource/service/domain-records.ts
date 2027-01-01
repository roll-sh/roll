import type { Domain } from "@/lib/apps-api";

/** The top of a domain can't have a CNAME (`record_for` in crates/apps-control/src/lib.rs). */
const secondLevel = ["co", "com", "org", "net", "ac", "gov", "edu"];
export function isTop(host: string) {
  const parts = host.split(".");
  return parts.length === 2 || (parts.length === 3 && secondLevel.includes(parts[1]));
}
/** Whose DNS it's in: `example.com` for every name under it. */
export function zoneOf(host: string) {
  const parts = host.split(".");
  return parts.slice(parts.length > 2 && secondLevel.includes(parts[parts.length - 2]) ? -3 : -2).join(".");
}
/** The other half of `example.com` and `www.example.com`, where it's one of them. */
export const pairOf = (host: string) => (host.startsWith("www.") && isTop(host.slice(4)) ? host.slice(4) : !host.startsWith("*.") && isTop(host) ? "www." + host : undefined);

export type DnsRecord = { type: "CNAME" | "ALIAS" | "TXT"; name: string; value: string; /** Nothing until DNS was asked. */ state?: "found" | "missing" | "wrong"; says?: string };
/**
 * What a domain needs in its DNS, with what's there now. The server says that in one sentence
 * (`domain_diagnosis` in crates/apps-control/src/model.rs), which is told apart by record here. A
 * sentence that isn't known leaves the records without a state, and `rest` is shown as it is.
 */
export function recordsOf(d: Domain): { records: DnsRecord[]; rest?: string } {
  const proof = "_roll-challenge." + d.hostname.replace(/^\*\./, "");
  const records: DnsRecord[] = [];
  // The TXT alone proves whose it is. Its visitors still need the way here.
  if (d.target) records.push({ type: isTop(d.hostname) ? "ALIAS" : "CNAME", name: d.hostname, value: d.target });
  if (d.record !== "cname" && d.token) records.push({ type: "TXT", name: proof, value: d.token });
  // The certificate's provider may want one more for the top of a domain (`proof_missing` in crates/apps-control/src/model.rs).
  const [, name, value] = (d.tls === "pending" && /^no TXT (\S+) with (\S+) seen yet/.exec(d.tls_error ?? "")) || [];
  const more: DnsRecord[] = name && value ? [{ type: "TXT", name, value }] : [];
  const unseen = more.map((r): DnsRecord => ({ ...r, state: "missing", says: "Not seen yet" }));
  // Known to be theirs, and its certificate may still wait for the way here.
  if (d.status === "active") return { records: [...records.map((r): DnsRecord => ({ ...r, ...((r.type !== "TXT" && d.tls === "pending" && wayIn(d.tls_error ?? "")) || is("found")) })), ...unseen] };
  const said = d.error;
  if (!said) return { records: [...records, ...more] };
  const way = wayIn(said);
  const other = /holds something else \((.+?)\)/.exec(said);
  const whose = /holds the token with more around it/.test(said)
    ? is("wrong", "There's more in it than this value, as quotes")
    : other
      ? is("wrong", `It has something else in it: ${other[1]}`)
      : /the TXT with the token is on /.test(said)
        ? is("wrong", `It's on ${d.hostname}. It goes on this name`)
        : /no TXT .+ with the token yet/.test(said)
          ? is("missing", "Not there yet")
          : undefined;
  if (!way && !whose) return { records: [...records, ...more], rest: said };
  return { records: [...records.map((r) => ({ ...r, ...((r.type === "TXT" ? whose : way) ?? is("found")) })), ...unseen] };
}

const is = (state: DnsRecord["state"], says?: string) => ({ state, says });
/** What's wrong with the CNAME or ALIAS, in a sentence of the server's. */
function wayIn(said: string) {
  const points = /points at (.+?) instead of /.exec(said);
  const addresses = /answers with addresses \((.+?)\)/.exec(said);
  return points
    ? is("wrong", `It points at ${points[1]} now. Change it to this`)
    : addresses
      ? is("wrong", `It has addresses now: ${addresses[1]}. Take those out, and on Cloudflare turn the proxy off for it`)
      : /has no CNAME to /.test(said)
        ? is("missing", "Not there yet")
        : undefined;
}

/** One of them in a line: what it waits for, by name. */
export function waitsFor(records: readonly DnsRecord[]): string {
  const left = records.filter((r) => r.state !== "found");
  const wrong = left.find((r) => r.state === "wrong");
  if (wrong) return wrong.type === "TXT" ? "Its TXT record is wrong" : "Goes somewhere else";
  return left.length > 1 ? `Waiting for ${left.length} records` : left.length ? `Waiting for its ${left[0].type} record` : "Waiting for its DNS";
}

/** What to do about them, as "add the TXT and change the CNAME". */
export function toDo(records: readonly DnsRecord[]): string {
  const left = records.filter((r) => r.state !== "found");
  const named = (of: readonly DnsRecord[]) => [...new Set(of.map((r) => r.type))].map((type) => (of.filter((r) => r.type === type).length > 1 ? `both ${type} records` : `the ${type}`));
  const each = (say: string, of: readonly DnsRecord[]) => (of.length ? [`${say} ${named(of).join(" and ")}`] : []);
  return [...each("change", left.filter((r) => r.state === "wrong")), ...each("add", left.filter((r) => r.state !== "wrong"))].join(" and ");
}
