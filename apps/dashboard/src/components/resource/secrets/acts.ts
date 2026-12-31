import type { AuditEntry } from "@/lib/secrets-api";
import { listed, upper } from "./words";

/** What Activity can be narrowed to: how the server's names for it start. */
export const kinds = {
  seen: ["Values seen by people", "secrets.reveal,secrets.totp,secrets.compare,secrets.export,request.reveal,project.backup,share.open"],
  read: ["Read by apps and machines", "secrets.resolve,secrets.revalidate,secrets.use,secrets.substitute,lease."],
  changed: ["Changes", "secrets.write,secrets.rollback,secrets.promote,secrets.rotate,secrets.request,secrets.rename,secrets.purge,folder.create,folder.delete,imports.,required."],
  asked: ["Approvals", "request.,reveal_request.,approval."],
  sent: ["Sent somewhere", "share.,value_request.,sync.,exports.,backup.,project.backup"],
  access: ["Settings and access", "environment.,folder.policy,policy.,identity.,secrets.hosts,secrets.decoy,history.,leaks.,validity.,project.,notification.,sink.,lasting.,reach.,gateway.,registration.,health.,elevation.,preview_rule.,aws_role.,aws_user.,rotator.,saas.,cloud_account.,github_app.,outside_db.,directory.,snowflake.,atlas.,kubernetes."],
  certs: ["Keys and certificates", "ca.,ssh_ca.,public_cert.,transit."],
  bad: ["Trouble", "secrets.alert,secrets.leaked,secrets.rotation_failed,secrets.maker_unreachable,secrets.rotator_test_failed,placeholder.,identity.machine.reused,approval.bypass,scan.breakglass,secrets.scan.breakglass,reach.cut_off"],
} as const satisfies Record<string, readonly [string, string]>;
export type Kind = keyof typeof kinds;
export const isKind = (v?: string): v is Kind => !!v && v in kinds;

/** What somebody did: "iris **opened** STRIPE_SECRET_KEY". Without names it's the whole of it. */
export type Act = { does: string; after?: string; bare?: boolean; bad?: boolean };

const says: Record<string, Act | string> = {
  "secrets.reveal": "opened",
  "secrets.totp": "got a code from",
  "secrets.totp_verify": "checked a code with",
  "secrets.resolve": "read",
  "secrets.revalidate": "read",
  "secrets.use": "used",
  "secrets.substitute": "sent",
  "secrets.compare": "compared",
  "secrets.rollback": "went back to older values of",
  "secrets.promote": "copied",
  "secrets.rotate": "made a new value for",
  "secrets.rename": "renamed",
  "secrets.request": "put in the change of",
  "secrets.purge": "removed the old values of",
  "secrets.rotation_succeeded": "made a new value for",
  "secrets.rotation_failed": { does: "couldn't make a new value for", bad: true },
  "secrets.decoy": "set the decoy",
  "request.open": { does: "asked to change" },
  "request.approve": "said yes to a change of",
  "request.reject": "said no to a change of",
  "request.apply": "put in the change of",
  "request.close": { does: "closed a request", bare: true },
  "request.reopen": { does: "opened a request again", bare: true },
  "request.reveal": "looked at the new values of",
  "approval.bypass": { does: "changed values without an approval", bare: true, bad: true },
  "reveal_request.open": "asked to see",
  "reveal_request.approve": "said yes to a look at",
  "reveal_request.deny": "said no to a look at",
  "reveal_request.withdraw": "took back the yes for",
  "reveal_request.use": "was let in to see",
  "share.create": "made a link to",
  "share.open": "opened the link to",
  "share.revoke": "took back the link to",
  "value_request.create": { does: "asked somebody outside for" },
  "value_request.answer": "filled in",
  "value_request.cancel": "no longer asks somebody outside for",
  "lease.issue": "got a login of its own from",
  "lease.renew": "kept its login from",
  "lease.revoke": "ended a login from",
  "lease.revoke_failed": "couldn't end a login from",
  "project.backup": { does: "took a sealed backup of everything", bare: true },
  "notification.create": { does: "turned on a notification", bare: true },
  "notification.delete": { does: "turned off a notification", bare: true },
  "required.set": { does: "changed which names have to be set", bare: true },
  "environment.policy": { does: "changed who can do what here", bare: true },
  "environment.order": { does: "put the environments in another order", bare: true },
  "folder.policy": { does: "changed who has to say yes in a folder", bare: true },
  "policy.set": { does: "changed the rules for every project", bare: true },
  "health.dismiss": "set aside a warning about",
  "health.reopen": "brought back a warning about",
};

/** The same about nothing with a name. */
const nameless: Record<string, string> = {
  "secrets.rollback": "went back, but nothing was different",
  "request.approve": "said yes to a change",
  "request.reject": "said no to a change",
  "request.apply": "put in a change",
  "share.create": "made a link to a value",
  "share.open": "opened a link to a value",
  "share.revoke": "took back a link to a value",
};

/** The server's sentences, as something somebody did. */
const told: [RegExp, string][] = [
  [/^(.+) revoked (\w+)(?: \((.*)\)| over ACME.*)?$/, "revoked a certificate of $1"],
  [/^(.+) signed a \S+ host key for (.+?)(?: \(.*)?$/, "signed a server's key for $2 with $1"],
  [/^(.+) signed a \S+ key for (.+?)(?: \(.*)?$/, "signed a login as $2 with $1"],
  [/^made SSH CA (.+) for (.+)$/, "added the SSH logins $1 for $2"],
  [/^made (?:intermediate )?CA (.+) for (.+)$/, "added the certificate authority $1 for $2"],
  [/^deleted SSH CA (.+)$/, "deleted the SSH logins $1"],
  [/^deleted CA (.+)$/, "deleted the certificate authority $1"],
  [/^made \S+ key (.+)$/, "made the encryption key $1"],
  [/^decrypted .+ with (.+)$/, "decrypted something with $1"],
  [/^made a bootstrap token for identity (.+?)(?: \(.*)?$/, "made a one-time login for $1"],
  [/^created identity (.+?) for .*$/, "let in $1"],
  [/^deleted identity (.+?)(?: \(.*)?$/, "removed $1"],
  [/^created \w+ environment (.+)$/, "added the environment $1"],
  [/^deleted environment ([^:]+).*$/, "deleted the environment $1"],
  [/^(created|deleted) (\/.*)$/, "$1 the folder $2"],
  [/^imports: ?$/, "changed it to take nothing from elsewhere"],
  [/^imports: (.+)$/, "changed what it takes from elsewhere"],
  [/^bound (\S+) to (.+)$/, "let $1 go only to $2"],
  [/^unbound (\S+) from its hosts$/, "let $1 go anywhere again"],
  [/^cut (.+?)(?:: .*)?$/, "cut off $1"],
  [/^signed the log through .*$/, "signed this list"],
];

/** The server's own words for the rest. Its ids say nothing to anybody. */
const own = (text: string) =>
  text
    .replace(/\s*\((?:[a-z]{2,5}_\w+)\)/g, "")
    .replace(/\b(?:id |token )?[a-z]{2,5}_[a-z0-9]{6,}\b/g, "")
    .replace(/\s+([,:.])/g, "$1")
    .replace(/\s{2,}/g, " ")
    .replace(/[\s:]+$/, "")
    .trim();

export function act(e: AuditEntry, nameOf: (env: string) => string): Act {
  if (e.action === "secrets.export") {
    const to = /^copied .* to ([a-z0-9-]+)$/.exec(e.summary)?.[1];
    return to ? { does: "copied", after: `to ${nameOf(to)}` } : { does: "downloaded" };
  }
  if (e.action === "secrets.write") {
    const did = [...e.summary.matchAll(/\d+ (added|changed|deleted)/g)].map((m) => m[1]);
    return { does: did.length ? listed(did) : "changed" };
  }
  if (e.action === "sync.push") {
    const bad = /failed/.test(e.summary);
    return bad ? { does: own(e.summary), bare: true, bad } : { does: "synced" };
  }
  if (e.action === "secrets.leaked") return { does: "found", after: own(e.summary).match(/\bin (\S+)/)?.[0] ?? "in code", bad: true };
  const known = says[e.action];
  // Something about everything there: the server's sentence says what.
  if (known && (e.keys.length || (typeof known === "object" && known.bare))) return typeof known === "string" ? { does: known } : known;
  const bad = kinds.bad[1].split(",").some((k) => e.action.startsWith(k));
  return { does: nameless[e.action] ?? (said(own(e.summary)) || e.action.replaceAll(/[._]/g, " ")), bare: true, ...(bad && { bad }) };
}

function said(text: string) {
  const as = told.find(([is]) => is.test(text));
  return as ? text.replace(as[0], as[1]) : text.replace(/^[A-Z](?=[a-z])/, (c) => c.toLowerCase());
}

/** What the server wrote down where the line on the page says less. */
export const more = (e: AuditEntry) => {
  const known = says[e.action], text = own(e.summary);
  const less = (typeof known === "object" && known.bare) || /^secrets\.(leaked|alert|rotation_failed)|^sync\.push|^request\.open|^share\.|^health\./.test(e.action) || (!known && said(text) !== text);
  return less ? upper(text) : "";
};

/** What happens over and over, as an app that starts: the same again right after is one line. */
export type Entry = AuditEntry & { more: AuditEntry[] };
const again = (a: AuditEntry, b: AuditEntry) =>
  /^(secrets\.(reveal|resolve|revalidate|use|totp|substitute)|sync\.push|lease\.)/.test(a.action) &&
  (a.action === b.action || (/resolve|revalidate/.test(a.action) && /resolve|revalidate/.test(b.action))) &&
  a.actor === b.actor && a.environment === b.environment && a.path === b.path && a.keys.join() === b.keys.join() && new Date(a.at).toDateString() === new Date(b.at).toDateString();
export function folded(rows: readonly AuditEntry[]): Entry[] {
  const out: Entry[] = [];
  for (const row of rows) {
    const last = out.at(-1);
    if (last && again(last, row)) last.more.push(row);
    else out.push({ ...row, more: [] });
  }
  return out;
}

/** The change a row is the record of. */
export const seqOf = (e: AuditEntry) => (/^secrets\.(write|rollback|promote|rotate|request|rename)$/.test(e.action) ? Number(/^#(\d+)/.exec(e.summary)?.[1]) || undefined : undefined);
