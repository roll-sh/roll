import type { ResourceKind } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { eventLine } from "@/lib/workspace-history";
import type { AppEvent } from "@/lib/apps-api";
import { describe, shownValue } from "../../apps/activity";
import { changedOf, titleOf } from "../../resource/service/model";
import { envName, sentence } from "../../resource/service/words";
import type { Did } from "./did";
import { wasOf } from "./problem";

/** What the apps' log calls by a name of its own, as somebody would say it. */
const plain: Record<string, string | ((d: Record<string, unknown>) => string)> = {
  "variables.revealed": "Opened the variables' values",
  "variables.restored": "Put earlier variables back",
  "variables.moved": "Moved the variables into Secrets",
  "variables.move_refused": "Couldn't move the variables into Secrets",
  "variables.bound": "Kept who a variable is read as",
  "instance.restarted": (d) => (d.scheduled ? "Restarted one instance, on schedule" : "Restarted one instance"),
  "alert.acked": (d) => (d.over ? "Took over a problem" : "Took a problem"),
  "alert.unacked": "Gave a problem back",
  silence: (d) => `Turned alerts off for a while${d.reason ? `: ${String(d.reason)}` : ""}`,
  "approvals.bypassed": "Put a version live without the second yes",
  "freeze.overridden": "Deployed while deploys were stopped",
  "deploy.older_put_live": "Put an older version live over a newer one",
  "rollout.decided": (d) => ({ advance: "Gave the new version more visitors", all: "Gave the new version all visitors", abort: "Stopped the new version" })[String(d.action)] ?? "Decided about the new version",
  "hook.deployed": "Deployed through its deploy link",
  "cache.purged": "Emptied the cache",
  "config.rotated": "Made a new address for its live settings",
  "link.rotated": (d) => `Made a new password for ${KIND_LABEL[d.kind as ResourceKind] ?? "what it uses"}`,
  "template.rotated": "Made a new password",
  "template.queried": "Asked its database",
  "git_login.set": "Changed the sign-in to its repository",
  "registry.login_made": "Made a sign-in to its images",
  "image.exported": "Took a copy of its image",
  "exec.opened": "Opened a shell in it",
  "exec.session": "Used a shell in it",
  "console.opened": "Opened a shell in it",
  "tunnel.opened": "Connected to it from their computer",
  "access.ended": (d) => `Their access ended while they had ${({ shell: "a shell", command: "a command", tunnel: "a connection", terminal: "a shell" })[String(d.what)] ?? "something"} open`,
  "files.read": "Opened its files",
  "files.written": "Changed its files",
  "fetch.sent": "Sent it a request",
  "forms.read": "Opened what people sent through a form",
  "forms.deleted": "Deleted what somebody sent through a form",
  "volume.backed_up": "Backed up its volume",
  "volume.restored": "Restored its files from a backup",
  "data.copy_started": "Started copying a database into roll",
  "data.copy_cutover": "Moved it to the copied database",
  "data.copy_canceled": "Stopped copying a database",
  "data_rollback.started": "Started going back with its data",
  "data_rollback.done": "Went back with its data",
  "data_rollback.failed": "Couldn't go back with its data",
  "service.transferred": "Took it over from another project",
  "service.transferred_out": "Gave it to another project",
  "visitor.signed_out": "Signed a visitor out",
  "chat.pressed": "Answered from a chat",
  "chat.bound": "Connected a chat",
  "link.added": (d) => `Connected ${KIND_LABEL[d.kind as ResourceKind] ?? "a card"}`,
  "link.removed": (d) => `Disconnected ${KIND_LABEL[d.kind as ResourceKind] ?? "a card"}`,
  purged: "Deleted it for good",
};
/** A name nobody gave words to yet. */
const loose = (kind: string) => sentence(kind.replace(/[._]/g, " "));

const text = (v: unknown) => (typeof v === "string" ? v : "");

/** What a line has no room for: a setting or a name, and what it was and became where the line can't say it. */
export type Rest = { name: string; from?: string; to?: string }[];
/** How many a line only counts: "… and 3 more". */
const counted = (line = "") => +(/ and (\d+) more$/.exec(line)?.[1] ?? 0);
const lastOf = <T,>(all: readonly T[], n: number) => (n ? all.slice(-n) : []);
/** What `said` leaves out of somebody's change: `more` it only counts, and the rest it has no short words for. */
export function restOf(d: Did): { more: number; rest: Rest } {
  if (!("audit" in d) || plain[d.audit.kind.slice(6)]) return { more: 0, rest: [] };
  const e = d.audit;
  const of = (data: Record<string, unknown>) => ({ ...e, environment: "", data }) as AppEvent;
  if (Array.isArray(e.data.changes) && e.data.changes.length) {
    const all = e.data.changes as { key: string; before?: unknown; after?: unknown }[];
    const more = counted(changedOf(e));
    const rest = all.flatMap((c, i) => {
      const name = sentence((changedOf(of({ changes: [c] })) ?? c.key).replace(/^changed /, ""));
      const unsaid = ("before" in c || "after" in c) && !/ from .* to /s.test(name);
      return unsaid ? [{ name, from: shownValue(c.before), to: shownValue(c.after) }] : i >= all.length - more ? [{ name }] : [];
    });
    return { more, rest };
  }
  const cut = (["changed", "set", "unset"] as const).flatMap((key) => {
    const names = Array.isArray(e.data[key]) ? (e.data[key] as string[]) : [];
    return lastOf(names, counted(describe(of({ [key]: names })))).map((name) => ({ name: key === "unset" ? `${name}, removed` : name }));
  });
  return { more: cut.length, rest: cut };
}

/** What somebody did, in one line. `whole`: the line names who did it already. `cards`: what a card (`redis:rdb_…`) is called, where it's still there. */
export function said(d: Did, names: Map<string, string>, cards?: ReadonlyMap<string, { name: string }>): { line: string; whole?: boolean; bad?: boolean } {
  if ("deploy" in d) {
    const { title, how } = titleOf(d.deploy, d.of);
    if (d.deploy.status === "failed") return { line: `Didn't go live: ${title}`, bad: true };
    return { line: how === "back" ? `Went back to ${title}` : how === "again" ? `Deployed again: ${title}` : how === "settings" ? `Deployed: ${title}` : how === "promoted" ? `Put live: ${title}` : `Deployed ${title}` };
  }
  if ("alert" in d) return { line: wasOf(d.alert), bad: !d.alert.closed_at };
  if ("audit" in d) {
    const { data, environment } = d.audit;
    // An environment's own settings come as `run.memory_mb`.
    const changes = Array.isArray(data.changes) ? (data.changes as { key: string }[]).map((c) => ({ ...c, key: c.key.replace(/^run\./, "") })) : undefined;
    const line = changedOf({ ...d.audit, data: { ...data, changes } }) ?? describe(d.audit);
    const known = plain[d.audit.kind.slice(6)];
    const other = d.audit.kind.startsWith("audit.link.") ? cards?.get(`${text(data.kind)}:${text(data.ref)}`)?.name : undefined;
    if (known) return { line: (typeof known === "string" ? known : known(data)) + (other ? `: ${other}` : "") };
    if (line === d.audit.kind.slice(6)) return { line: loose(line) };
    // The row says where.
    return { line: sentence(environment ? line.replace(` in ${environment}`, "") : line) };
  }
  const { kind, data } = d.event;
  switch (kind) {
    case "resource.placed":
      return { line: data.shared ? "Another project shared it" : data.moved ? "Moved here from another project" : "Added to the canvas" };
    case "resource.removed":
      return { line: data.reason === "deleted" ? "Deleted" : data.reason === "moved" ? "Moved to another project" : data.reason === "unshared" ? "Not shared with this project any more" : data.reason === "renamed" ? "Renamed to one that was here already" : "Taken off the canvas" };
    case "resource.renamed":
      return { line: data.ref === data.to ? "Belongs to this project's owner again" : `Renamed to ${text(data.to)}` };
    case "resource.owner_changed":
      return { line: data.state === "back" ? "Belongs to this project's owner again" : "Moved to another owner" };
    case "project.created":
      return { line: "Made the project" };
    case "project.restored":
      return { line: "Brought the project back" };
    case "project.updated":
      return { line: text(data.name) ? `Named it ${text(data.name)}` : data.owner ? "Moved it to another owner" : data.icon ? "Changed its picture" : "Changed its description" };
    default: {
      const named = (r: unknown) => (r && typeof r === "object" && Array.isArray((r as { environments?: unknown }).environments) ? { ...r, environments: (r as { environments: string[] }).environments.map(envName) } : r);
      const event = { ...d.event, data: { ...(named(data) as typeof data), from: named(data.from), to: named(data.to) } };
      return { line: (eventLine(event, names) ?? kind).replace(/^(a |an |someone)/, (s) => sentence(s)), whole: true };
    }
  }
}
