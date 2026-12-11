/**
 * Which credential a bot's turn would run on, and which setting decided it (docs/code/bots.md
 * §3.4, §6.6), as the server's `bot.prepare` decides it: pure, so a settings page can say what a
 * choice means before it's saved, and the "runs on" chip can say it for a bot that hasn't run yet.
 * The server decides for real on every turn; this only ever predicts.
 */

import type { Bot, BotBudget, CredentialMode, DecidedBy, OwnerBotSettings, Pool, TurnCredential } from "./bots-api";
import { providerName } from "./bot-state";

export interface CredentialContext {
  /** The bot's owner: an org (a pool is possible) or a person. */
  org: boolean;
  settings: Pick<OwnerBotSettings, "default_credential" | "default_endpoint" | "unattended" | "unattended_endpoint" | "asker_fallback" | "estop">;
  /** The org's pool, if it has one. */
  pool: Pick<Pool, "state" | "when_limited" | "fallback_endpoint"> | null;
  /** Endpoint ids to their names, for the labels ("key 'acme-anthropic'"). */
  endpoints?: Record<string, string>;
  /** The owner runs a model gateway now; unset when the settings don't say (an org with a pool: `auto` is the pool). */
  gateway?: boolean;
}

export interface TurnAsk {
  /** Who asked: a handle, or null when no one is waiting (a schedule, a check, a lead's sweep). */
  asker: string | null;
  /** Whether the asker has set up a plan for bots in this org (`bot_member_homes`). */
  askerHasPlan: boolean;
  /** A person picked the credential by answering a request ("Run on mine"). */
  chosen?: { request: string; mode: CredentialMode; plan_of?: string | null; endpoint_id?: string | null } | null;
  /** The pool answered that every account is limited, capped or signed out. */
  poolLimited?: boolean;
}

export type BotForCredential = Pick<Bot, "handle" | "state" | "personal" | "owner_user" | "credential" | "endpoint_id" | "teammates" | "provider" | "estop"> & {
  /** Its monthly budget: an org's bot does unattended work on `auto`'s gateway only with one. */
  budget?: Pick<BotBudget, "monthly_usd">;
};

export type Decision =
  | { kind: "run"; credential: TurnCredential }
  | { kind: "hold"; reason: string; text: string; decided_by?: DecidedBy }
  | { kind: "refuse"; reason: string; text: string; offer?: string | null }
  /** A personal bot asked by a teammate: its person is asked whose plan it runs on. */
  | { kind: "ask"; person: string; text: string };

const label = (mode: CredentialMode, ctx: CredentialContext, provider: string, plan_of: string | null, endpoint: string | null) => {
  switch (mode) {
    case "pool":
      return "the org's pool";
    case "gateway":
      return "the model gateway";
    case "owner_plan":
    case "asker_plan":
      return `${plan_of ? `@${plan_of}'s` : "a"} ${providerName(provider)} plan`;
    case "endpoint":
      // As the server words it: "the key 'acme-anthropic'".
      return endpoint ? `the key '${ctx.endpoints?.[endpoint] ?? endpoint}'` : "no key chosen";
  }
};

/**
 * The decision, in §3.4's order: stops; a person's explicit choice; unattended work (the owner's
 * setting for it, never an asker's plan); a personal bot asked by someone other than its person
 * (its `teammates`); the bot's own override; the owner's default. Then the mode's own checks: the
 * pool limited (hold, or the org's fallback key), an asker with no plan (refused, with the org's
 * offer), no key chosen.
 */
/** Who can change it: an org's admin; a person's own settings are theirs alone (the server says "An admin" to both). */
const canSet = (ctx: Pick<CredentialContext, "org">) => (ctx.org ? "An admin can" : "You can");

export function decideCredential(bot: BotForCredential, ctx: CredentialContext, ask: TurnAsk): Decision {
  // 1. Stops.
  if (ctx.settings.estop || bot.estop) return { kind: "refuse", reason: "estop", text: `Bots are stopped here. ${canSet(ctx)} turn them back on in Settings → Bots.` };
  if (bot.state === "stopped") return { kind: "refuse", reason: "bot_stopped", text: `@${bot.handle} is stopped.` };
  if (bot.state === "paused") return { kind: "hold", reason: "paused", text: `@${bot.handle} is paused. It picks this up when it's resumed.` };

  const poolReady = !!ctx.pool && ctx.pool.state !== "removing";

  // 2. A person chose it for this turn.
  if (ask.chosen) return resolve(bot, ctx, ask, ask.chosen.mode, `request:${ask.chosen.request}`, ask.chosen.plan_of ?? null, ask.chosen.endpoint_id ?? null);

  // 3. No one is waiting: the owner's setting for unattended work. Never an asker's plan.
  if (!ask.asker) {
    const u = ctx.settings.unattended;
    const decided: DecidedBy = "owner.unattended";
    if (u === "pool" || (u === "auto" && poolReady)) {
      if (!poolReady) return { kind: "hold", reason: "no_unattended", text: `No credential for work no one is waiting for. ${canSet(ctx)} set one in Settings → Bots.`, decided_by: decided };
      return resolve(bot, ctx, ask, "pool", decided, null, null);
    }
    // The owner's model gateway: its accounts are the owner's, never an asker's. On `auto`, an
    // org's bot takes it only with a monthly budget of its own: never unattended and unbounded.
    const bounded = !ctx.org || (bot.budget?.monthly_usd ?? 0) > 0;
    if (u === "gateway" || (u === "auto" && ctx.gateway && bounded)) return resolve(bot, ctx, ask, "gateway", decided, null, null);
    const key = u === "endpoint" ? (ctx.settings.unattended_endpoint ?? ctx.settings.default_endpoint) : ctx.settings.default_endpoint;
    if (key) return resolve(bot, ctx, ask, "endpoint", decided, null, key);
    // A person's own bot may do their unattended work on their own plan (paced at 80%, §5.8).
    if (u === "auto" && bot.personal && bot.owner_user) return resolve(bot, ctx, ask, "owner_plan", decided, bot.owner_user, null);
    const text =
      u === "auto" && ctx.gateway
        ? `@${bot.handle} has no monthly budget for work no one is waiting for on the model gateway. ${canSet(ctx)} set one in @${bot.handle} → Budget, or choose the gateway for unattended work in Settings → Bots.`
        : `No credential for work no one is waiting for. ${canSet(ctx)} set one in Settings → Bots.`;
    return { kind: "hold", reason: "no_unattended", text, decided_by: decided };
  }

  // 4. Someone other than its person asks a personal bot.
  if (bot.personal && bot.owner_user && ask.asker.toLowerCase() !== bot.owner_user.toLowerCase()) {
    switch (bot.teammates) {
      case "owner_plan":
        return resolve(bot, ctx, ask, "owner_plan", "bot.teammates", bot.owner_user, null);
      case "asker_plan":
        return resolve(bot, ctx, ask, "asker_plan", "bot.teammates", ask.asker, null);
      case "ask_owner":
        return { kind: "ask", person: bot.owner_user, text: `@${ask.asker} asked @${bot.handle}. @${bot.owner_user} decides whose plan it runs on.` };
    }
  }

  // 5. The bot's own override.
  if (bot.credential !== "inherit") return resolve(bot, ctx, ask, bot.credential, "bot.credential", null, bot.endpoint_id);

  // 6. The owner's default.
  return resolve(bot, ctx, ask, effectiveDefault(ctx), "owner.default_credential", null, ctx.settings.default_endpoint);
}

/**
 * What the owner's default means now: `auto` is the pool when the org has one, else the owner's
 * model gateway when it runs one, else each asker's plan (an org) or the person's own (a person).
 */
export function effectiveDefault(ctx: Pick<CredentialContext, "org" | "settings" | "pool" | "gateway">): CredentialMode {
  const d = ctx.settings.default_credential;
  if (d !== "auto") return d;
  if (ctx.org && ctx.pool && ctx.pool.state !== "removing") return "pool";
  if (ctx.gateway) return "gateway";
  return ctx.org ? "asker_plan" : "owner_plan";
}

/** Whether the owner runs a model gateway, as its settings' `effective_default` says (unknown behind a pool). */
export const gatewayOf = (s: Pick<OwnerBotSettings, "effective_default">): boolean | undefined => (s.effective_default === "gateway" ? true : s.effective_default === "pool" ? undefined : false);

function resolve(bot: BotForCredential, ctx: CredentialContext, ask: TurnAsk, mode: CredentialMode, decided_by: DecidedBy, plan_of: string | null, endpoint: string | null): Decision {
  const run = (m: CredentialMode, d: DecidedBy, of: string | null, ep: string | null): Decision => ({
    kind: "run",
    credential: { mode: m, decided_by: d, label: label(m, ctx, bot.provider, of, ep), provider: bot.provider, endpoint_id: m === "endpoint" ? ep : null, plan_of: m === "owner_plan" || m === "asker_plan" ? of : null, pool_account: null },
  });
  switch (mode) {
    case "pool": {
      if (!ctx.pool) return { kind: "refuse", reason: "no_pool", text: "This org has no pool. An admin can make one in Settings → Bots → Pool." };
      if (ctx.pool.state === "unreachable") return { kind: "hold", reason: "pool_unreachable", text: "The org's pool isn't reachable. An admin can check it in Settings → Bots → Pool.", decided_by };
      if (ask.poolLimited) {
        if (ctx.pool.when_limited === "fallback" && ctx.pool.fallback_endpoint) return run("endpoint", "pool.when_limited", null, ctx.pool.fallback_endpoint);
        return { kind: "hold", reason: "pool_limited", text: "Every account in the org's pool is limited. It runs when the first one frees up.", decided_by };
      }
      return run("pool", decided_by, null, null);
    }
    case "asker_plan": {
      const who = plan_of ?? ask.asker;
      // A plan is only ever its own person's: an asker without one is offered setup, never someone else's.
      if (!who || (who === ask.asker && !ask.askerHasPlan)) {
        const offer = ctx.settings.asker_fallback;
        return {
          kind: "refuse",
          reason: "asker_no_plan",
          text: `${who ? `@${who} hasn't` : "No one has"} set up a plan for bots here.`,
          offer: offer ? (ctx.endpoints?.[offer] ?? offer) : null,
        };
      }
      return run("asker_plan", decided_by, who, null);
    }
    case "owner_plan":
      return run("owner_plan", decided_by, plan_of ?? bot.owner_user, null);
    case "gateway":
      if (ctx.gateway === false) return { kind: "hold", reason: "no_gateway", text: `No model gateway is running here. ${canSet(ctx)} set up model access in Agents.`, decided_by };
      return run("gateway", decided_by, null, null);
    case "endpoint": {
      const ep = endpoint ?? ctx.settings.default_endpoint;
      if (!ep) return { kind: "refuse", reason: "no_endpoint", text: "No key or endpoint is chosen for this." };
      return run("endpoint", decided_by, null, ep);
    }
  }
}

/** One sentence for what a decision comes to, for a settings preview: "Runs on the org's pool." */
export function decisionLine(d: Decision): string {
  switch (d.kind) {
    case "run":
      return `Runs on ${d.credential.label}.`;
    case "hold":
      return `Waits: ${lower(d.text)}`;
    case "refuse":
      return `Doesn't run: ${lower(d.text)}${d.offer ? ` The asker is offered the org's key '${d.offer}'.` : ""}`;
    case "ask":
      return d.text;
  }
}

const lower = (s: string) => (/^[A-Z][a-z]/.test(s) ? s[0].toLowerCase() + s.slice(1) : s);
