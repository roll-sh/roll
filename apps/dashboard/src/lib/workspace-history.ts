import type { WorkspaceEvent } from "./workspace-api";

/**
 * A project's membership history (docs/workspace.md, "Events") as people read it: newest first,
 * each event one sentence naming who did it. The feed reads forward from a cursor; its seqs are one
 * per event from 1 (the project's head row, never a sequence), so a page back is `after = seq − 1 − n`.
 */

/** How many events a page of history reads. */
export const HISTORY_PAGE = 20;

/** The cursor that reads the `n` events before `seq`. */
export const before = (seq: number, n = HISTORY_PAGE) => Math.max(0, seq - 1 - n);

/** People's handles by id: the members', and every person an event names (someone gone too). */
export function namesOf(members: { user: string; handle: string }[], events: WorkspaceEvent[]): Map<string, string> {
  const names = new Map<string, string>();
  for (const e of events) if (typeof e.data.user === "string" && typeof e.data.handle === "string") names.set(e.data.user, e.data.handle);
  for (const m of members) names.set(m.user, m.handle);
  return names;
}

/** Who acted: a person by handle, the operator, or a token (never its id). */
export function actorName(actor: string, names: Map<string, string>): string {
  if (actor === "operator") return "roll's operator";
  if (actor.startsWith("token:")) return "a token";
  return names.get(actor) ?? "someone";
}

const text = (v: unknown) => (typeof v === "string" ? v : "");
/** A role as the feed gives it: a name, or `{role, environments}`. */
function role(v: unknown): string {
  if (typeof v === "string") return v;
  if (!v || typeof v !== "object") return "";
  const r = v as { role?: unknown; environments?: unknown };
  return withEnvs(text(r.role), r.environments);
}
function withEnvs(r: string, envs: unknown): string {
  return Array.isArray(envs) && envs.length ? `${r} in ${envs.join(", ")}` : r;
}

const REVOKED: Record<string, string> = {
  replaced: "was replaced by a new one",
  inviter_role: "stopped working: its inviter can't give that role any more",
  inviter_offboarded: "stopped working: its inviter's account was deleted",
  leaked: "was revoked: its link leaked",
};

/** How sharing with an org ended, where nobody in the project stopped it. */
const SHARE_ENDED: Record<string, (org: string) => string> = {
  org_removed: (org) => `${org} took it out of its projects`,
  owner_left: (org) => `It isn't shared with ${org} any more: its owner left ${org}`,
  moved_in: (org) => `It isn't shared with ${org} any more: it's ${org}'s own`,
  group_deleted: (org) => `It isn't shared with ${org} any more: ${org} was deleted`,
};

/** One event as a sentence; null for an accepted invite, which the `member.added` after it says. */
export function eventLine(e: WorkspaceEvent, names: Map<string, string>): string | null {
  const d = e.data;
  const by = actorName(d.actor, names);
  const who = text(d.handle) || "someone";
  const as = withEnvs(text(d.role), d.environments);
  const group = text(d.name) ? `the group ${text(d.name)}` : "a group";
  switch (e.kind) {
    case "member.added":
      if (d.via === "created") return `${who} made the project`;
      if (d.via === "invite") return `${who} joined as ${as}`;
      return `${by} added ${who} as ${as}`;
    case "member.removed":
      if (d.reason === "left") return `${who} left`;
      if (d.reason === "offboarded") return `${who}'s account was deleted`;
      if (d.reason === "org_transfer") return `${who} lost it when it moved out of the org`;
      return `${by} removed ${who}`;
    case "member.role_changed":
      return `${by} made ${who} ${role(d.to)} (was ${role(d.from)})`;
    case "member.deactivated":
      return `${who}'s account can't sign in any more`;
    case "group.role_set":
      if (d.org) return d.from == null ? `${by} shared it with everyone in ${text(d.name)}, as ${role(d.to)}` : `${by} made everyone in ${text(d.name)} ${role(d.to)} (was ${role(d.from)})`;
      return d.from == null ? `${by} gave ${group} ${role(d.to)}` : `${by} made ${group} ${role(d.to)} (was ${role(d.from)})`;
    case "group.role_removed":
      if (d.org) return SHARE_ENDED[text(d.reason)]?.(text(d.name)) ?? `${by} stopped sharing it with ${text(d.name)}`;
      return d.reason === "group_deleted" ? `${group[0].toUpperCase()}${group.slice(1)} was deleted` : `${by} took ${group}'s role away`;
    case "invite.sent":
      return `${by} invited ${text(d.email) || "someone"} as ${as}`;
    case "invite.accepted":
      return null;
    case "invite.revoked":
      if (d.reason === "declined") return `${who} declined an invite`;
      if (d.reason === "revoked") return `${by} revoked an invite`;
      return `An invite ${REVOKED[text(d.reason)] ?? "stopped working"}`;
    default:
      // The project's and its canvas's (the live feed's): not who's here.
      return null;
  }
}
