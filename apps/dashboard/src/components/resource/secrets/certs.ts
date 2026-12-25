import type { Ca, CaCertificate, Finding, Link, AcmeDevice, NewAcmeDevice, NewEstKey, PublicCert, SshCa, TransitKey, TransitKeyType } from "@/lib/secrets-api";
import { agoMs, untilMs } from "@/lib/time";
import type { Secret } from "./data";
import { listed, many, upper, when } from "./words";

const DAY = 86_400_000;

/** The four things roll keeps a private key for, and never gives it out. */
export type Kept = { web: PublicCert[]; ca: Ca[]; ssh: SshCa[]; key: TransitKey[] };
export type Sort = keyof Kept;
export const sorts: readonly { id: Sort; title: string; name: string; does: string; also: string }[] = [
  { id: "web", title: "Certificates browsers trust", name: "A certificate browsers trust", does: "For a domain of yours, from Let's Encrypt, ZeroSSL or Google. roll renews it", also: "tls ssl https acme domain wildcard" },
  { id: "ca", title: "Your own certificate authorities", name: "Your own certificate authority", does: "Certificates only your services and devices trust, as for mTLS", also: "ca pki mtls internal cert-manager intermediate" },
  { id: "ssh", title: "SSH logins", name: "SSH logins that end by themselves", does: "Your servers trust roll, and nobody needs a key on them", also: "ssh authority host deploy" },
  { id: "key", title: "Encryption keys", name: "An encryption key", does: "Your app encrypts and signs with it, and never has the key", also: "transit encrypt sign hmac kms aes rsa" },
];

const all = (ok: RegExp) => (typed: string) => typed.split(/[\s,]+/).filter(Boolean).every((x) => ok.test(x));
export const list = (typed: string) => [...new Set(typed.split(/[\s,]+/).map((x) => x.trim().replace(/\.$/, "")).filter(Boolean))];
const LABEL = "(?!-)[a-z0-9-]{1,63}(?<!-)";
const DOMAIN = new RegExp(`^${LABEL}(\\.${LABEL})*$`, "i");
export const nameWrong = (v: string) => (/^[A-Za-z0-9_-]{1,64}$/.test(v.trim()) ? undefined : "Letters, digits, _ and -, 64 at most");
/** Domains a browser asks for: `*.` stands for one level. */
export const webWrong = (v: string) => (!all(new RegExp(`^(\\*\\.)?${LABEL}(\\.${LABEL})+$`, "i"))(v) ? "Names such as example.com or *.example.com" : list(v).length > 100 ? "100 names at most" : undefined);
/** A domain an authority of your own signs under. The server knows more of the public ones. */
export const domainWrong = (v: string) => (!all(DOMAIN)(v) ? "Domains such as svc.internal" : list(v).some((d) => !d.includes(".")) ? "One of your own, such as svc.internal" : undefined);
export const namesWrong = (v: string) => (all(DOMAIN)(v) || all(/^(\*\.)?[a-z0-9.-]+$|^[0-9a-f.:]+$/i)(v) ? undefined : "Names or addresses, with a comma between");
export const loginsWrong = (v: string) => (all(/^[A-Za-z0-9._][A-Za-z0-9._-]{0,63}$/)(v) ? undefined : "Logins such as deploy or ubuntu");
export const fromWrong = (v: string) => (all(/^[0-9a-f.:]+(\/\d{1,3})?$/i)(v) ? undefined : "Addresses such as 10.0.0.0/8");
/** How long a key that gets certificates works, as picked. Whatever renews with it stops when it ends. */
export const worksFor = [["never", "No end date"], ["365", "A year"], ["90", "90 days"], ["30", "30 days"], ["other", "Another time"]] as const;
/** The days it's made for; none for one with no end date. */
export const daysOf = (works: string, days: string) => (works === "never" ? undefined : +(works === "other" ? days : works));
/** What something is called when nobody says: after what it's for. */
export const calledAfter = (typed: string, else_: string) => list(typed)[0]?.replace(/^\*\./, "").replace(/[^A-Za-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 64) || else_;

/** Who signs what browsers trust. `eab`: they know their customers, so they ask for a key of an account there. */
export const authorities = [
  { url: "https://acme-v02.api.letsencrypt.org/directory", name: "Let's Encrypt", eab: false },
  { url: "https://acme.zerossl.com/v2/DV90", name: "ZeroSSL", eab: true },
  { url: "https://dv.acme-v02.api.pki.goog/directory", name: "Google", eab: true },
  { url: "https://acme-staging-v02.api.letsencrypt.org/directory", name: "Let's Encrypt, to try it", eab: false },
  { url: "https://dv.acme-v02.test-api.pki.goog/directory", name: "Google, to try it", eab: true },
] as const;
export const authority = (url: string) => authorities.find((a) => a.url === url)?.name ?? url.replace(/^https:\/\//, "").replace(/\/.*$/, "");

export const types: readonly (readonly [TransitKeyType, string])[] = [
  ["aes256-gcm96", "AES-256, encrypts and signs"],
  ["ecdsa-p256", "ECDSA P-256, signs ES256"],
  ["rsa-2048", "RSA 2048, signs RS256 and encrypts"],
  ["rsa-3072", "RSA 3072"],
  ["rsa-4096", "RSA 4096"],
];
export const typeName = (t: TransitKeyType) => types.find(([x]) => x === t)?.[1].replace(/,.*/, "") ?? t;
/** Every so often, in seconds. One set from a terminal can be any. */
export const periods: readonly (readonly [number, string])[] = [[0, "Only by hand"], [DAY / 1000, "Every day"], [(7 * DAY) / 1000, "Every week"], [(30 * DAY) / 1000, "Every 30 days"], [(90 * DAY) / 1000, "Every 90 days"], [(365 * DAY) / 1000, "Every year"]];
export function sayPeriod(s: number) {
  const known = periods.find(([v]) => v === s);
  if (known) return known[1];
  return s % 86_400 === 0 ? `Every ${s / 86_400} days` : s % 3600 === 0 ? `Every ${s / 3600} hours` : `Every ${Math.round(s / 60)} minutes`;
}

/** Why one is taken back, as whoever checks it is told. */
export const reasons = [
  ["unspecified", "No reason given"],
  ["keyCompromise", "Its key got out"],
  ["superseded", "There's a new one"],
  ["affiliationChanged", "It's somebody else's now"],
  ["cessationOfOperation", "It isn't used any more"],
] as const;
export const reasonSays = (r?: string) => (r === "caCompromise" ? "the authority's key got out" : ({ keyCompromise: "its key got out", superseded: "there's a new one", affiliationChanged: "it's somebody else's now", cessationOfOperation: "it isn't used any more" } as Record<string, string>)[r ?? ""]);

/** The secrets that are filled from one, and where. */
export function fills(secrets: readonly Secret[], ref: string): { id: string; key: string; path: string; envs: string[] }[] {
  return secrets.flatMap((s) => {
    const envs = Object.entries(s.cells).filter(([, c]) => c?.source === "own" && c.link?.ref === ref).map(([env]) => env);
    return envs.length ? [{ id: s.id, key: s.key, path: s.path, envs }] : [];
  });
}

export type Line = { id: string; sort: Sort; name: string; small: string; says?: string; bad?: boolean; where: string; last: string };
/** What a certificate for the web needs somebody for. */
export const held = (c: PublicCert) => (c.revocations ?? []).filter((r) => r.state !== "revoked");
export const ordering = (c: PublicCert) => c.status === "pending" || c.renews_at === 0;
const few = (names: readonly string[]) => (names.length > 3 ? `${names.slice(0, 2).join(", ")} and ${names.length - 2} more` : listed(names));
export function webLine(c: PublicCert): Line {
  const failing = c.status === "failing";
  const leaked = held(c).some((r) => r.state === "held");
  const says = failing ? (c.serial ? "couldn't be renewed" : "couldn't be made") : leaked ? "has a leaked key that isn't revoked yet" : undefined;
  const over = !!c.not_after && c.not_after <= Date.now();
  return {
    id: c.id,
    sort: "web",
    name: c.name,
    says,
    bad: !!says,
    small: says && c.failed_at && failing ? agoMs(c.failed_at) : few(c.domains),
    where: authority(c.directory_url),
    last: !c.serial ? (failing ? "Not there yet" : "Being made…") : c.renews_at === 0 ? "Being renewed…" : over ? "Has ended" : failing || !c.renews_at ? `Ends ${when(c.not_after!)}` : `Renews ${when(c.renews_at)}`,
  };
}
export const caLine = (c: Ca, where: string): Line => ({ id: c.id, sort: "ca", name: c.name, says: c.status === "pending" ? "waits for your root to sign it" : undefined, small: few(c.domains), where, last: c.status === "pending" ? "Signs nothing yet" : `${many(c.max_days, "day")} at most` });
export const sshLine = (c: SshCa, where: string): Line => ({ id: c.id, sort: "ssh", name: c.name, small: [c.principals.length && few(c.principals), c.host_domains?.length && `servers under ${few(c.host_domains)}`].filter(Boolean).join(", "), where, last: `${many(c.max_hours, "hour")} at most` });
export const keyLine = (k: TransitKey, stuck?: boolean): Line => ({ id: k.id, sort: "key", name: k.name, ...(stuck && { says: "didn't get its new version", bad: true }), small: typeName(k.type), where: `Version ${k.latest_version}`, last: k.next_rotation ? (k.next_rotation <= Date.now() ? "Next one now" : `Next ${when(k.next_rotation)}`) : "Only by hand" });

/** What Health found about one of these: it's in no environment, and names what it's about. A failing certificate is on the secrets it fills instead. */
export function foundInCert(f: Finding): { item: string; says: string } | undefined {
  if (f.environment) return undefined;
  switch (f.issue) {
    case "certificate_expiring":
      return { item: f.path, says: `${ending(f)}. ${f.path} signed it by hand, so sign a new one` };
    case "renewal_ending":
      return { item: f.path, says: `${ending(f)}. ${renewing(f)} can't renew after that` };
    case "renewal_ended": {
      const first = /first runs out (\d{4}-\d\d-\d\d)/.exec(f.detail)?.[1];
      return { item: f.path, says: `Has ended. ${renewing(f)} can't renew any more${first ? `. The first ends ${day(first)}` : ""}` };
    }
    case "ca_key_unopened":
      return { item: f.key, says: "One of its older keys doesn't open, so what that signed can't be checked" };
    case "ca_public_domain":
      return { item: f.key, says: `Signs for ${/^signs for (.+?), a top-level/.exec(f.detail)?.[1] ?? "a public domain"}, which isn't yours alone` };
    case "rotation_failing":
      return /^encryption key /.test(f.detail) ? { item: f.key, says: "Didn't get its new version" } : undefined;
    case "revoke_failing":
      return { item: f.key, says: /roll keeps trying/.test(f.detail) ? "The old one isn't revoked yet. roll keeps trying" : "A leaked key of it isn't revoked yet" };
  }
  return undefined;
}
const day = (iso: string) => when(Date.parse(`${iso}T12:00:00`));
const ending = (f: Finding) => {
  const on = /\d{4}-\d\d-\d\d/.exec(f.detail)?.[0];
  return on ? `Ends ${day(on)}` : "Ends soon";
};
/** "12 certificates": what still renews with one. */
const renewing = (f: Finding) => {
  const n = +(/: (\d+) live certificate/.exec(f.detail)?.[1] ?? 0);
  return n ? many(n, "certificate") : "Its certificates";
};

/** Where a certificate an authority signed came from. */
export const signedFor = (c: CaCertificate) => ({ csr: "Signed by hand", acme: "Over ACME", est: "Over EST", link: "For a secret" })[c.source];
export const ends = (c: { not_after: number }) => (c.not_after - Date.now() < 14 * DAY ? `Ends ${untilMs(c.not_after)}` : `Until ${when(c.not_after)}`);

/** One a line: `identifier, label, 2027-06-30`. A header, a comment and an empty line are left out. */
export function devicesOf(text: string): NewAcmeDevice[] | string {
  const out: NewAcmeDevice[] = [];
  for (const [i, raw] of text.split(/\r?\n/).entries()) {
    const line = raw.trim();
    if (!line || line.startsWith("#") || (i === 0 && /^identifier\b/i.test(line))) continue;
    const [identifier, label, end] = line.split(",").map((f) => f.trim());
    if (!/^[!-.0-~]{1,64}$/.test(identifier)) return `Line ${i + 1}: ${identifier || "nothing"} isn't a serial number, UDID or IMEI`;
    const at = end ? Date.parse(end.length === 10 ? `${end}T00:00:00Z` : end) : undefined;
    if (Number.isNaN(at)) return `Line ${i + 1}: ${end} isn't a day such as 2027-06-30`;
    out.push({ identifier, ...(label && { label }), ...(at && { expires_at: at }) });
  }
  return out;
}
export type DeviceChange = { was: AcmeDevice; to: NewAcmeDevice; /** Its new last day is before the old one, or its first: what it got that lasts longer is revoked. */ sooner: boolean };
/**
 * What a list would do to the one that's there: a device on it already is replaced by the server,
 * its name and last day too. What a line leaves out stays as it is, and one that says nothing new isn't sent.
 */
export function onList(lines: readonly NewAcmeDevice[], there: readonly AcmeDevice[], now = Date.now()) {
  const known = new Map(there.map((d) => [d.identifier, d]));
  // As the server does: capitals don't count, and a later line wins.
  const asked = new Map(lines.map((d) => [d.identifier.toUpperCase(), d]));
  const fresh: NewAcmeDevice[] = [];
  const changed: DeviceChange[] = [];
  /** Their last day is past: they need a new one to come back. */
  const over: AcmeDevice[] = [];
  let same = 0;
  for (const [id, line] of asked) {
    const was = known.get(id);
    if (!was) {
      fresh.push(line);
      continue;
    }
    const label = line.label || was.label;
    const end = line.expires_at ?? was.expires_at ?? undefined;
    if (end !== undefined && end <= now && line.expires_at === undefined) over.push(was);
    else if (label === was.label && end === (was.expires_at ?? undefined)) same++;
    else changed.push({ was, to: { identifier: was.identifier, ...(label && { label }), ...(end !== undefined && { expires_at: end }) }, sooner: end !== undefined && end < (was.expires_at ?? Infinity) });
  }
  return { fresh, changed, over, same };
}
/** As `roll secrets cas est add --out` writes them. */
export const codesFile = (keys: readonly NewEstKey[]) => ["username,password,base", ...keys.map((k) => `${k.username},${k.password},${k.base}`)].join("\n") + "\n";
/** The ones made together are one line. */
export function together<T extends { batch: string | null }>(codes: readonly T[]): T[][] {
  const out = new Map<string | T, T[]>();
  for (const c of codes) out.set(c.batch ?? c, [...(out.get(c.batch ?? c) ?? []), c]);
  return [...out.values()];
}

/** What one can put in secrets: which part, and the name programs look for. */
export type Part = { field: string; name: string; as: string; /** Not many need it. */ rare?: boolean };
export const parts: Record<Exclude<Sort, "key">, { kind: Link["kind"]; of: readonly Part[] }> = {
  web: { kind: "public_cert", of: [{ field: "certificate", name: "Certificate", as: "TLS_CERT" }, { field: "private_key", name: "Private key", as: "TLS_KEY" }, { field: "fullchain", name: "Certificate and chain", as: "TLS_FULLCHAIN", rare: true }, { field: "ca_chain", name: "Only the chain", as: "TLS_CA_CHAIN", rare: true }] },
  ca: { kind: "pki", of: [{ field: "certificate", name: "Certificate", as: "TLS_CERT" }, { field: "private_key", name: "Private key", as: "TLS_KEY" }, { field: "ca", name: "The authority's", as: "TLS_CA" }, { field: "ca_chain", name: "The whole chain", as: "TLS_CA_CHAIN", rare: true }] },
  ssh: { kind: "ssh", of: [{ field: "certificate", name: "Certificate", as: "SSH_CERT" }, { field: "private_key", name: "Private key", as: "SSH_KEY" }] },
};
export const sayFrom = (names: readonly string[] | null | undefined, else_: string) => (names?.length ? upper(listed(names)) : else_);
