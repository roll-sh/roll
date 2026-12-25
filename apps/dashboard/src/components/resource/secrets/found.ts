import type { Finding } from "@/lib/secrets-api";
import { resetAt } from "@/lib/secrets-issues";
import type { Change } from "../address";
import { plainly } from "./reason";
import { listed, upper } from "./words";

/** A finding about something that's no secret, sync, source or certificate: what it's called, what's wrong, and where it's put right. */
export type FoundElse = { /** The server names somebody by their id. */ person?: string; name: string; says: string; go?: Change; /** What's done where that leads, on the button. */ does?: string; /** What the server calls it, when an admin can take it over from the server's own account. */ adopt?: string };

const owned = "Belongs to the server's own account, not to a person";
/** What `adopt` takes over, and where the name is in what the server says (health.rs). */
const kinds: Record<string, [sort: string, name: RegExp]> = {
  identity: ["Lets a machine in", /^identity (.+) made by/],
  gateway: ["A gateway", /^gateway (.+) added by/],
  audit_sink: ["Gets everything from Activity", /^audit sink to (.+?) made by/],
  acme_binding: ["Gets certificates from it", /^ACME binding on CA (.+) made by/],
  placeholder: ["A stand-in for it is in use", /^placeholder for (.+) taken by/],
  host_binding: ["Where it may be sent", /^(.+?)'s host binding/],
  backup_schedule: ["The backups", /^backup schedule to bucket (.+) registered by/],
};

export function foundElse(f: Finding): FoundElse | undefined {
  const said = (re: RegExp) => re.exec(f.detail)?.[1];
  switch (f.issue) {
    case "operator_made": {
      if (f.adopt === "notify_url") return { name: upper(f.key), says: `Where its requests are announced. ${owned}`, adopt: f.adopt };
      if (f.adopt) {
        const [sort, name] = kinds[f.adopt] ?? ["Values come from it", / (\S+) registered by/];
        return { name: said(name) ?? sort, says: `${sort}. ${owned}`, adopt: f.adopt };
      }
      if (/ sync made by/.test(f.detail)) return { name: "A sync", says: `${owned}. Set it up again to change that`, go: { place: "syncs", item: f.key } };
      if (/^share link /.test(f.detail)) return { name: said(/^share link "(.*)" made/) || "A shared link", says: `${owned}. End it and share again`, go: { place: "links" } };
      if (/^secret request /.test(f.detail)) return { name: said(/^secret request \S+ \((.*?)\)/) || "A request", says: `${owned}. End it and ask again`, go: { place: "links" } };
      if (/ shared with project /.test(f.detail)) return { name: f.path === "/" ? "Everything here" : f.path.slice(1), says: `Shared with another project. ${owned}. Share it again to change that`, go: { folder: f.path === "/" ? "/" : f.path.slice(1), env: f.environment } };
      return { name: f.key, says: "Somebody's own value from before those had an owner. Nobody gets it, and whoever runs this server can delete it" };
    }
    case "resource_leaked":
      // It's reset on its own page, which says who loses their connection by it.
      return { name: f.resource ? f.resource.name + (f.resource.branch ? `, branch ${f.resource.branch}` : "") : f.key, says: `Its password was found in ${f.resource?.public === false ? "a repository" : "public"}`, does: "Reset", go: f.resource && { card: `${f.resource.kind}:${f.resource.ref}`, ...resetAt(f.resource), env: null } };
    case "identity_refused":
      return { name: said(/^identity (.+)'s (?:subject is|claims don)/) ? `${said(/^identity (.+)'s (?:subject is|claims don)/)} can't log in` : "A machine can't log in", says: /too broad for a shared issuer/.test(f.detail) ? "It would let in anybody's repository or account. Make it again for one of yours" : "What it lets in isn't allowed any more. Make it again", go: { place: "machines", item: f.key } };
    case "identity_by_name":
      return { name: said(/^identity (.+) trusts GitHub/) ?? "GitHub", says: "Trusts a repository by its name, so whoever gets that name next gets in", go: { place: "machines", item: f.key } };
    case "identity_any_ref":
      return { name: said(/^identity (.+) takes any/) ?? "CI", says: "Lets in every branch of its repository", go: { place: "machines", item: f.key } };
    case "backup_failing":
      return { name: f.key, says: ["The last backup didn't work", plainly(f.detail.replace(/^the last scheduled backup failed: /, ""), { what: `the ${f.key} bucket` })?.says.replace(/\.$/, "")].filter(Boolean).join(". "), go: { place: "settings", item: "backup" } };
    case "backup_left": {
      const kept = f.detail.replace(/^.*?back the project up: /, "").split("; ").map((x) => x.split(": ")[0]);
      return { person: f.key, name: "Somebody who left", says: `Has a backup with ${listed(kept)} in it. Replace ${kept.length === 1 ? "it" : "them"}`, go: { place: kept.some((x) => /^(SSH )?CA |^ACME/.test(x)) ? "keys" : "sources" } };
    }
    case "sink_failing":
      return { name: said(/^the audit stream to (\S+) has/) ?? "Activity", says: `Hasn't taken Activity for ${said(/failed for (\d+) minutes/) ?? "a few"} minutes. roll keeps it and tries again`, go: { place: "settings", item: "record" } };
    case "public_repo_no_leak_rotation":
      return { name: f.key, says: "Anybody can read this repository, and roll doesn't replace what leaks there", go: { place: "settings", item: "code" } };
    case "off_policy":
      if (f.key) return { name: "A sync", says: /cloud key/.test(f.detail) ? "It signs in with a stored cloud key, which isn't allowed on this server" : "It goes where this server doesn't allow it", go: { place: "syncs", item: f.key } };
      if (f.environment) return { name: upper(f.environment), says: `This server asks for ${said(/at least (\d+ approvals?)/) ?? "approvals"} there`, go: { place: "settings", item: "environments", env: f.environment } };
      if (/leaks\.rotate/.test(f.detail)) return { name: "Leaked keys", says: "This server asks that roll replaces them, and that's off here", go: { place: "settings", item: "code" } };
      return { name: "Skipping the check before a push", says: "Somebody here is let through, and this server doesn't allow it", go: { place: "settings", item: "code" } };
    case "syncs_faked":
      return { name: "Nothing is really sent", says: "This server only pretends to. Whoever runs it can change that" };
  }
  return undefined;
}
