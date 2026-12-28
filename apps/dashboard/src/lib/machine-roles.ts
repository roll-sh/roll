/**
 * Machines' roles, tags and lifetimes (docs/code/agents.md, "Roles"). Pure: the canvas card, the
 * machine sheet, every machine picker and the defaults read them here.
 *
 * A role is a preset or words the owner typed (agent-proto `MachineRole::parse`, mirrored in
 * `parseRole`). Three drive defaults, read where they're used: Management (a bot's home),
 * Development (new threads, the prompt bar, "Run on…") and Gateway (the model gateway's host). With
 * several machines in a role, the default is the least busy awake one (`roleDefault`). An explicit
 * choice always wins.
 */

import type { Machine, MachineLifetime, MachineRole, Millis, ThreadStatus } from "./agents-api";
import type { AgentsData } from "./agents-store";

export type PresetRole = "management" | "gateway" | "development" | "checks" | "temporary";

export const PRESET_ROLES: readonly PresetRole[] = ["management", "development", "gateway", "checks", "temporary"];

export const ROLE_LABEL: Record<PresetRole, string> = {
  management: "Management",
  gateway: "Gateway",
  development: "Development",
  checks: "Checks & previews",
  temporary: "Temporary",
};

/** What each preset does, in a line. */
export const ROLE_MEANS: Record<PresetRole, string> = {
  management: "Bots' and leads' turns run here unless one says otherwise.",
  gateway: "The model gateway's host. It follows the gateway when it moves.",
  development: "New threads, the prompt bar and Run on… start here.",
  checks: "Where checks and previews run.",
  temporary: "Here for a while: give it a lifetime below.",
};

export const MAX_ROLE = 32;
export const MAX_TAG = 32;
export const MAX_TAGS = 16;

const PRESET_NAMES: Record<string, PresetRole> = {
  management: "management",
  gateway: "gateway",
  development: "development",
  checks: "checks",
  "checks & previews": "checks",
  "checks and previews": "checks",
  previews: "checks",
  temporary: "temporary",
};

export const isPreset = (r: MachineRole | undefined): r is PresetRole => !!r && (PRESET_ROLES as readonly string[]).includes(r);

/** A role as the relay keeps it: a preset by any spelling, else the words trimmed; or why not. */
export function parseRole(typed: string): { role: MachineRole } | { error: string } {
  const t = typed.trim();
  const preset = PRESET_NAMES[t.toLowerCase()];
  if (preset) return { role: preset };
  // eslint-disable-next-line no-control-regex
  if (!t || Array.from(t).length > MAX_ROLE || /[\u0000-\u001f\u007f]/.test(t)) return { error: `A role is 1 to ${MAX_ROLE} characters on one line.` };
  return { role: t };
}

export const roleLabel = (r: MachineRole): string => (isPreset(r) ? ROLE_LABEL[r] : r);

/** Tags as kept: trimmed, each once (any case), in order; or why not. */
export function checkTags(tags: readonly string[]): { tags: string[] } | { error: string } {
  const out: string[] = [];
  for (const raw of tags) {
    const t = raw.trim();
    if (!t) continue;
    // eslint-disable-next-line no-control-regex
    if (Array.from(t).length > MAX_TAG || /[\u0000-\u001f\u007f]/.test(t)) return { error: `A tag is 1 to ${MAX_TAG} characters on one line.` };
    if (!out.some((o) => o.toLowerCase() === t.toLowerCase())) out.push(t);
  }
  if (out.length > MAX_TAGS) return { error: `At most ${MAX_TAGS} tags.` };
  return { tags: out };
}

type Awake = Pick<Machine, "id" | "online" | "sandbox" | "appearance" | "created_at">;

/**
 * The machine a role stands for now: of those with it, the least busy awake one (fewest busy
 * threads, then the oldest); else one asleep (a sandbox wakes for a command); else any. `busy`
 * counts each machine's busy threads.
 */
export function roleDefault<M extends Awake>(machines: readonly M[], role: MachineRole, busy: (id: string) => number = () => 0): M | null {
  const withRole = machines.filter((m) => m.appearance.role === role);
  if (withRole.length <= 1) return withRole[0] ?? null;
  const awake = withRole.filter((m) => m.online).sort((a, b) => busy(a.id) - busy(b.id) || a.created_at - b.created_at);
  return awake[0] ?? withRole.find((m) => m.sandbox) ?? withRole[0];
}

/** A thread's states that count as busy (`isBusy` in agents-api, kept out of this light module). */
const BUSY: ReadonlySet<ThreadStatus> = new Set(["starting", "running", "waiting"]);

/** `roleDefault` over the store as it is now: each machine's busy threads counted from its records. */
export function roleMachine(data: Pick<AgentsData, "machines" | "threads">, role: MachineRole): Machine | null {
  const busy = new Map<string, number>();
  for (const r of data.threads.values()) if (BUSY.has(r.value.status)) busy.set(r.machine, (busy.get(r.machine) ?? 0) + 1);
  return roleDefault([...data.machines.values()].map((r) => r.value), role, (id) => busy.get(id) ?? 0);
}

/** A group of a picker: a role (or none), and its machines in the order given. */
export interface RoleGroup<M> {
  role: MachineRole | null;
  label: string;
  machines: M[];
}

/**
 * Machines grouped by role for a picker: the presets in their order, then custom roles by name,
 * then machines with none ("Other"). One group with no role at all is just the list (no headers).
 */
export function groupByRole<M extends Pick<Machine, "appearance">>(machines: readonly M[]): RoleGroup<M>[] {
  const by = new Map<string, M[]>();
  const none: M[] = [];
  for (const m of machines) {
    const r = m.appearance.role;
    if (!r) none.push(m);
    else by.set(r, [...(by.get(r) ?? []), m]);
  }
  const custom = [...by.keys()].filter((r) => !isPreset(r)).sort((a, b) => a.localeCompare(b));
  const groups: RoleGroup<M>[] = [...PRESET_ROLES.filter((r) => by.has(r)), ...custom].map((r) => ({ role: r, label: roleLabel(r), machines: by.get(r)! }));
  if (none.length) groups.push({ role: null, label: groups.length ? "Other" : "", machines: none });
  return groups;
}

/** Every role and tag the owner's machines have, for the canvas filter. */
export function rolesAndTags(machines: readonly Pick<Machine, "appearance">[]): { roles: MachineRole[]; tags: string[] } {
  const roles = new Set<MachineRole>();
  const tags = new Map<string, string>();
  for (const m of machines) {
    if (m.appearance.role) roles.add(m.appearance.role);
    for (const t of m.appearance.tags ?? []) if (!tags.has(t.toLowerCase())) tags.set(t.toLowerCase(), t);
  }
  const order = (r: MachineRole) => (isPreset(r) ? PRESET_ROLES.indexOf(r) : PRESET_ROLES.length);
  return { roles: [...roles].sort((a, b) => order(a) - order(b) || a.localeCompare(b)), tags: [...tags.values()].sort((a, b) => a.localeCompare(b)) };
}

/** A machine filter of the canvas: a role, a tag, or nothing. */
export type MachineFilter = { role: MachineRole } | { tag: string } | null;

export function matchesFilter(m: Pick<Machine, "appearance">, f: MachineFilter): boolean {
  if (!f) return true;
  if ("role" in f) return m.appearance.role === f.role;
  return (m.appearance.tags ?? []).some((t) => t.toLowerCase() === f.tag.toLowerCase());
}

/** The lifetimes the sheet and the new-sandbox popup offer. */
export const IDLE_CHOICES = [1, 4, 24, 72, 168] as const;
export const DEFAULT_LIFETIME: MachineLifetime = { idle_hours: 24 };
/** A sandbox that goes as soon as it's idle: what a new temporary one starts with. */
export const WHEN_IDLE = { idle_minutes: 30 } as const;

export function lifetimeLabel(l: MachineLifetime): string {
  if ("at" in l) return `Delete at ${new Date(l.at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}`;
  if ("idle_minutes" in l) return `Delete after ${l.idle_minutes} idle minutes`;
  const h = l.idle_hours;
  return `Delete ${h % 24 === 0 && h >= 48 ? `${h / 24} days` : h === 1 ? "an hour" : `${h} hours`} after last used`;
}

/** The card's quiet countdown: "goes in 3 h", "goes in 12 min", "goes after 30 idle min", "waiting: …". */
export function countdown(t: { lifetime?: MachineLifetime; expires_at: Millis; waiting?: string }, now: Millis): string {
  if (t.waiting) return `waiting: ${t.waiting}`;
  if (t.lifetime && "idle_minutes" in t.lifetime) return `goes after ${t.lifetime.idle_minutes} idle min`;
  const left = t.expires_at - now;
  if (left <= 0) return "going now";
  const min = Math.ceil(left / 60_000);
  if (min < 60) return `goes in ${min} min`;
  const h = Math.round(min / 60);
  if (h < 48) return `goes in ${h} h`;
  return `goes in ${Math.round(h / 24)} d`;
}
