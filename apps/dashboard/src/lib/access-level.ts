import type { Action, Preset, Rule } from "./access-api";
import { presetRules } from "./access-api";

/** How much a connection may do, in the three words the Connections page and the consent screen have for it. */
export type Level = "full" | "agent" | "read-only";

export const LEVELS: { id: Level; name: string; says: string }[] = [
  { id: "full", name: "Full access", says: "Works as you, and never stops to ask." },
  { id: "agent", name: "Ask first", says: "Asks you before it deletes, deploys or opens secrets." },
  { id: "read-only", name: "Read only", says: "Looks at everything, and changes nothing." },
];

const ALL: Action[] = ["read", "write", "delete", "reveal", "deploy", "admin"];
const everywhere = (r: Rule) => r.product === "*" && r.resources === "*" && !r.environments?.length && !r.paths?.length && !r.keys?.length && !r.hours && !r.quota && !r.within;

/**
 * The level a connection's rules come to, and what they say besides (each once). `null`: rules of
 * its own, which no level says.
 */
export function levelOf(rules: Rule[]): { level: Level | null; besides: Rule[] } {
  const wide = rules.filter(everywhere);
  const base = wide.filter((r) => !r.unprotected);
  const may = (a: Action, effect: "allow" | "ask") => base.some((r) => r.actions[a] === effect);
  if (ALL.every((a) => may(a, "allow"))) return { level: "full", besides: [] };
  const besides = [...new Map(rules.filter((r) => !everywhere(r)).map((r) => [JSON.stringify(r), r])).values()];
  if (!may("read", "allow") || (["delete", "reveal", "deploy", "admin"] as const).some((a) => may(a, "allow"))) return { level: null, besides: rules };
  if (may("write", "allow") || may("write", "ask")) return { level: "agent", besides };
  return ALL.some((a) => may(a, "ask")) ? { level: null, besides: rules } : { level: "read-only", besides };
}

/** The rules a level is, from the server's own presets; none when it has no such preset. */
export function rulesOfLevel(level: Level, presets: Preset[]): Rule[] | null {
  const p = presets.find((x) => x.id === level);
  return p ? presetRules(p) : null;
}
