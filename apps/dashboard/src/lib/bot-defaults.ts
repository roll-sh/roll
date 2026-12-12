/**
 * What a bot made from the new-bot dialog gets for everything the dialog doesn't ask
 * (docs/code/bots.md §10.2): it's useful at once and widens nothing. Pure: the dialog and its test
 * read it.
 *
 * - Where it runs: the Management machine (the role, read at each turn) when one has it, else the owner's first online computer with a signed-in provider, else the first
 *   online computer, else a sandbox. What runs it: that provider's default model at medium effort.
 * - Who pays: the owner's default (`inherit`). Who sees it: everyone for an org's bot, its members
 *   for a member's own bot in an org.
 * - What it may touch: every repo of the owner's the maker can reach, at the maker's own level
 *   (write where they can write; a Reviewer reads). A bot never acts past its asker's rights and its
 *   changes wait for a person's approval, so this widens nothing the maker couldn't do.
 */

import type { BotColor, BotCreate, BotOptions, HomeOption } from "./bots-api";
import { roleInstructions, TEMPLATES, type BotTemplate } from "./bot-templates";

export interface Look {
  name: string;
  handle: string;
  seed: string | null;
  color: BotColor;
  /** What it does in a line: its role's, unless the maker wrote their own. */
  role: string;
  /** Its role (the engineer when none is picked). */
  template: BotTemplate["id"] | null;
}

/** The home a new bot starts on: the Management role when a machine has it (docs/code/agents.md, "Roles"). */
export function defaultHome(homes: readonly HomeOption[]): HomeOption | null {
  return homes.find((h) => h.home.kind === "role" && h.home.role === "management") ?? homes.find((h) => h.online && h.home.kind === "machine" && h.providers.some((p) => p.auth === "ready")) ?? homes.find((h) => h.online && h.home.kind === "machine") ?? homes.find((h) => h.home.kind === "sandbox") ?? null;
}

export function newBotDraft(look: Look, options: BotOptions | null, personal: boolean): BotCreate {
  const t = TEMPLATES.find((x) => x.id === (look.template ?? "engineer")) ?? null;
  const home = defaultHome(options?.homes ?? []);
  const p = home?.providers.find((x) => x.auth === "ready") ?? home?.providers[0] ?? null;
  const model = p?.models.find((m) => m.default) ?? p?.models[0] ?? null;
  const effort = model && model.efforts.length && !model.efforts.includes("medium") ? model.efforts[0] : "medium";
  const role = look.role.trim();
  return {
    handle: look.handle,
    display_name: look.name.trim(),
    avatar: { kind: "generated", seed: look.seed, color: look.color },
    role: role || t?.role || "",
    visibility: personal ? "members" : "public",
    can_lead: !!t?.lead,
    provider: p?.id ?? "claude",
    model: model?.id ?? null,
    effort: t && model?.efforts.includes(t.effort) ? t.effort : effort,
    credential: "inherit",
    home: home?.home ?? { kind: "sandbox" },
    instructions: t && (!role || t.role === role) ? t.instructions : roleInstructions(role),
    access: (options?.repos ?? []).map((r) => ({ repo: r.repo, level: t?.level === "read" ? "read" : r.level })),
  };
}

/** `base`, or `base-2`, `base-3`… the first one `free` says is free (null when none of ten is). */
export async function uniqueHandle(base: string, free: (h: string) => Promise<boolean>): Promise<string | null> {
  for (let i = 1; i <= 10; i++) {
    const h = i === 1 ? base : `${base.slice(0, 36)}-${i}`;
    if (await free(h)) return h;
  }
  return null;
}
