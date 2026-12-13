/**
 * Why a bot can't take work right now, in one plain sentence, and the one thing that fixes it
 * (docs/code/bots.md §10.2, the panel's state line). Machinery shows only when it's the person's
 * problem: a bot that can run says nothing here. Pure: the panel and its test read it.
 */

import { sameHome, type BotRow, type HomeOption } from "./bots-api";
import type { Decision } from "./bot-credential";
import { heldWhy, providerName } from "./bot-state";

/** What fixes it: resume it, turn its stop off, open its Model settings, set up a computer, or connect an account to the model gateway. */
export type Fix = "resume" | "unstop" | "model" | "setup" | "gateway";

/** A provider's account on the model gateway, as the gateway names it (Codex signs in with ChatGPT). */
const gatewayAccount = (provider: string) => (provider === "codex" ? "ChatGPT" : providerName(provider));

export interface Blocker {
  text: string;
  fix: { label: string; kind: Fix } | null;
  /** On hold until then (Unix seconds): the line counts down. */
  until: number | null;
}

export interface BlockerContext {
  /** Every bot of the owner is stopped. */
  ownerStopped: boolean;
  /** The owner's homes and what each has signed in, when read. */
  homes: HomeOption[] | null;
  /** What a turn the viewer asks for would run on now. */
  decision: Decision | null;
  /** The viewer may pause and resume it (its person, or an admin). */
  pauses: boolean;
  /** The viewer is an admin: turns a stop off, changes where it runs. */
  admin: boolean;
}

const isHome = (o: HomeOption, b: BotRow) => sameHome(o.home, b.home);

export function blockerOf(b: BotRow, c: BlockerContext): Blocker | null {
  const say = (text: string, fix: Blocker["fix"] = null, until: number | null = null): Blocker => ({ text, fix, until });
  if (c.ownerStopped) return say("Every bot here is stopped for now.");
  if (b.estop || b.state === "stopped") return say("Stopped. It takes no work until it's turned back on.", c.admin ? { label: "Turn back on", kind: "unstop" } : null);
  if (b.state === "paused") return say("Paused.", c.pauses ? { label: "Resume", kind: "resume" } : null);
  const model = c.admin || b.personal ? { label: "Change", kind: "model" as const } : null;
  if (c.homes && !c.homes.length) return say("Nothing is set up to run it yet.", { label: "Set up a computer", kind: "setup" });
  const home = c.homes?.find((o) => isHome(o, b)) ?? null;
  if (b.home.kind === "machine" && (!b.home_online || (home && !home.online))) return say(`Its computer, ${b.home.label}, is offline.`, model);
  if (b.home.kind === "role" && !b.home.id) return say("No machine has its role now.", model);
  if (home && home.providers.length) {
    const p = home.providers.find((x) => x.id === b.provider);
    if (!p) return say(`${providerName(b.provider)} isn't on ${home.label}.`, model);
    // Only a plan runs on the computer's own sign-in: the gateway, the pool and a key bring their own.
    if (p.auth === "missing" && onSignIn(c.decision)) return say(`${p.name} isn't signed in on ${home.label}.`, model);
  }
  if (c.decision && (c.decision.kind === "refuse" || c.decision.kind === "hold")) return say(plain(c.decision.text), model);
  if (b.waiting) {
    const why = heldWhy(b.waiting, b.handle);
    // Waiting for an account on the owner's model gateway: connecting one, in the gateway's Accounts, is the fix.
    const fix: Blocker["fix"] = b.waiting.reason === "gateway_no_account" ? { label: `Connect ${gatewayAccount(b.provider)} to the gateway`, kind: "gateway" } : null;
    return say(why ? plain(why.text) : "On hold.", fix, b.waiting.resume_at);
  }
  return null;
}

/** Whether the turn would run on its computer's own sign-in: a plan, or a credential not yet known. */
function onSignIn(d: Decision | null): boolean {
  if (d?.kind !== "run") return true;
  return d.credential.mode === "owner_plan" || d.credential.mode === "asker_plan";
}

/** The first sentence, without a settings path: the line is short. */
function plain(text: string): string {
  const first = /^.*?[.!?](\s|$)/.exec(text)?.[0].trim() ?? text;
  return first.replace(/\s*\(Settings[^)]*\)/, "");
}
