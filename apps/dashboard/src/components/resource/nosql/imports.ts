import type { NosqlImport } from "@/lib/nosql-api";

/** Where an import's rows come from, as somebody types it and as the server takes it. No React. */
export type From = { kind: "cluster" | "backup"; address: string; user: string; password: string; tls: boolean; tag: string; region: string; endpoint: string };
export const nowhere: From = { kind: "cluster", address: "", user: "", password: "", tls: false, tag: "", region: "", endpoint: "" };

const plain = (s: string) => {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
};
/** An address somebody pasted whole, in its parts; nothing where it's only a name. */
export function partsOf(typed: string): Partial<From> | null {
  const text = typed.trim();
  const cql = /^cqls?:\/\/(?:([^:@/]*)(?::(.*))?@)?([^@/?]+)\/?(?:\?(.*))?$/i.exec(text);
  if (cql) return { kind: "cluster", address: cql[3], user: plain(cql[1] ?? ""), password: plain(cql[2] ?? ""), tls: /^cqls:/i.test(text) || /(?:^|&)(?:ssl|tls)=(?:true|1)\b/.test(cql[4] ?? "") };
  const backup = /^(s3:\/\/[^?]+|file:\/\/\/[^?]+)(?:\?(.*))?$/i.exec(text);
  if (!backup) return null;
  // The server takes these as they're written, without undoing any percent sign.
  const more = Object.fromEntries((backup[2] ?? "").split("&").map((p) => [p.slice(0, p.indexOf("=")), p.slice(p.indexOf("=") + 1)]));
  return { kind: "backup", address: backup[1], tag: more.tag ?? "", region: more.region ?? "", endpoint: more.endpoint ?? "" };
}

/** The address the server takes, or which part isn't right and why. */
export function sourceOf(f: From): { from: string } | { part: "address" | "user"; why: string } {
  const address = f.address.trim().replace(/\/+$/, "");
  if (f.kind === "cluster") {
    if (!address) return { part: "address", why: "It needs an address." };
    if (!/^(\[[0-9a-f:]+\]|[\w.-]+)(:\d{1,5})?$/i.test(address)) return { part: "address", why: "An address is a host and maybe a port, as db.example.com:9042." };
    if (f.password && !f.user.trim()) return { part: "user", why: "The password needs its user." };
    const who = f.user.trim() && `${encodeURIComponent(f.user.trim())}${f.password && `:${encodeURIComponent(f.password)}`}@`;
    return { from: `cql://${who}${/:\d+$/.test(address) ? address : `${address}:9042`}${f.tls ? "?ssl=true" : ""}` };
  }
  if (!address.replace(/^s3:\/*/i, "")) return { part: "address", why: "It needs a bucket." };
  const place = /^(s3|file):\/\//i.test(address) ? address : `s3://${address.replace(/^\/+/, "")}`;
  if (/[\s&?#]/.test(place)) return { part: "address", why: "A bucket and a folder in it, as my-backups/cassandra." };
  const more = (["tag", "region", "endpoint"] as const).filter((k) => f[k].trim()).map((k) => `${k}=${f[k].trim()}`);
  return { from: place + (more.length ? `?${more.join("&")}` : "") };
}

/** What one is called in a list: the machine, or the bucket and its folder. */
export const placeOf = (from: string) => from.replace(/^\w+:\/\/(?:[^@/]*@)?/, "").replace(/\?.*$/, "").replace(/:9042$/, "");
export const spacesOf = (typed: string) => [...new Set(typed.split(/[\s,]+/).filter(Boolean))];
export const going = (i: NosqlImport) => i.state === "queued" || i.state === "running";
/** It's there, but not everything came along. */
export const warned = (i: NosqlImport) => i.state === "done" && !!i.error;

/** Why one failed, in words that say what to do where that's known, and what the server said. */
export function failedOf(error: string, from: string): { says: string; raw?: string } {
  const place = placeOf(from);
  const raw = error.replace(/^./, (c) => c.toUpperCase());
  const known = (says: string) => ({ says, raw });
  if (/BAD_CREDENTIALS|username and\/or password/i.test(error)) return known(`${place} doesn't take this user and password.`);
  if (/connection refused/i.test(error)) return known(`Nothing answers at ${place}. Look whether it's on, and whether the port is right.`);
  if (/timed? ?out/i.test(error)) return known(`${place} didn't answer. A firewall may keep roll out.`);
  if (/lookup address|name or service not known|no such host/i.test(error)) return known(`There's no machine called ${place.replace(/:\d+$/, "")}.`);
  const [, theirs, own] = /\(the source is (\w+), this database's dialect is (\w+)\)/.exec(error) ?? [];
  const ours = own === "scylla" ? "ScyllaDB" : "Cassandra";
  if (theirs && theirs !== ours) return known(`It's ${theirs} there and ${ours} here, and ${ours} can't make its tables the same way. Import it into a ${theirs} database.`);
  return { says: raw };
}
