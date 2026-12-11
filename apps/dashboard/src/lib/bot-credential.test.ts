import { describe, expect, it } from "vitest";
import { decideCredential, type BotForCredential, type CredentialContext, type Decision, type TurnAsk } from "./bot-credential";

const orgBot: BotForCredential = { handle: "rev", state: "active", personal: false, owner_user: null, credential: "inherit", endpoint_id: null, teammates: "ask_owner", provider: "claude", estop: false };
const personalBot: BotForCredential = { ...orgBot, handle: "tidy", personal: true, owner_user: "ana" };
const settings: CredentialContext["settings"] = { default_credential: "auto", default_endpoint: null, unattended: "auto", unattended_endpoint: null, asker_fallback: null, estop: false };
const pool: CredentialContext["pool"] = { state: "ready", when_limited: "hold", fallback_endpoint: null };
const orgWithPool: CredentialContext = { org: true, settings, pool, endpoints: { "acme-anthropic": "acme-anthropic" } };
const orgNoPool: CredentialContext = { org: true, settings, pool: null };
const person: CredentialContext = { org: false, settings, pool: null };
const ana: TurnAsk = { asker: "ana", askerHasPlan: true };
const bo: TurnAsk = { asker: "bo", askerHasPlan: true };
const nobody: TurnAsk = { asker: null, askerHasPlan: false };

/** What the turn runs on (`mode by decided_by @plan_of/endpoint`), or how it doesn't. */
const say = (d: Decision) =>
  d.kind === "run" ? `${d.credential.mode} by ${d.credential.decided_by}${d.credential.plan_of ? ` @${d.credential.plan_of}` : ""}${d.credential.endpoint_id ? ` ${d.credential.endpoint_id}` : ""}` : d.kind === "ask" ? `ask @${d.person}` : `${d.kind} ${d.reason}`;

describe("the credential a turn runs on, and the setting that decided it (§3.4)", () => {
  it.each<[string, BotForCredential, CredentialContext, TurnAsk, string]>([
    ["an org with a pool: its default is the pool", orgBot, orgWithPool, ana, "pool by owner.default_credential"],
    ["an org without one: each asker's own plan", orgBot, orgNoPool, ana, "asker_plan by owner.default_credential @ana"],
    ["an asker with no plan is refused, never given someone else's", orgBot, orgNoPool, { asker: "bo", askerHasPlan: false }, "refuse asker_no_plan"],
    ["a person's bot runs on its person's plan", personalBot, person, ana, "owner_plan by owner.default_credential @ana"],
    ["the bot's override beats the owner's default", { ...orgBot, credential: "endpoint", endpoint_id: "acme-anthropic" }, orgWithPool, ana, "endpoint by bot.credential acme-anthropic"],
    ["unattended work follows the owner's setting: the pool", orgBot, orgNoPool, nobody, "hold no_unattended"],
    ["unattended work with a pool", orgBot, orgWithPool, nobody, "pool by owner.unattended"],
    ["unattended work never runs on an asker's plan, even when that's the bot's own setting", { ...orgBot, credential: "asker_plan" }, { ...orgNoPool, settings: { ...settings, default_endpoint: "acme-anthropic" } }, nobody, "endpoint by owner.unattended acme-anthropic"],
    ["a person's own unattended work on their own plan", personalBot, person, nobody, "owner_plan by owner.unattended @ana"],
    ["a teammate asks a personal bot: its person is asked", personalBot, orgWithPool, bo, "ask @ana"],
    ["…or it runs on its person's plan when they said so", { ...personalBot, teammates: "owner_plan" }, orgWithPool, bo, "owner_plan by bot.teammates @ana"],
    ["…or on the teammate's own", { ...personalBot, teammates: "asker_plan" }, orgWithPool, bo, "asker_plan by bot.teammates @bo"],
    ["a person's answer decides that turn", personalBot, orgWithPool, { ...bo, chosen: { request: "brq_1", mode: "owner_plan", plan_of: "ana" } }, "owner_plan by request:brq_1 @ana"],
    ["the pool limited holds the turn", orgBot, orgWithPool, { ...ana, poolLimited: true }, "hold pool_limited"],
    ["…or falls back to the org's key when it chose that", orgBot, { ...orgWithPool, pool: { state: "ready", when_limited: "fallback", fallback_endpoint: "acme-anthropic" } }, { ...ana, poolLimited: true }, "endpoint by pool.when_limited acme-anthropic"],
    ["an org with a model gateway and no pool: its default is the gateway", orgBot, { ...orgNoPool, gateway: true }, ana, "gateway by owner.default_credential"],
    ["…for work no one waits for too, with a monthly budget of the bot's own", { ...orgBot, budget: { monthly_usd: 20 } }, { ...orgNoPool, gateway: true }, nobody, "gateway by owner.unattended"],
    ["…which an org's bot needs to do it unattended", orgBot, { ...orgNoPool, gateway: true }, nobody, "hold no_unattended"],
    ["…and a person's, before their own plan", personalBot, { ...person, gateway: true }, ana, "gateway by owner.default_credential"],
    ["the pool still comes first", orgBot, { ...orgWithPool, gateway: true }, ana, "pool by owner.default_credential"],
    ["the gateway chosen where none runs holds", { ...orgBot, credential: "gateway" }, { ...orgNoPool, gateway: false }, ana, "hold no_gateway"],
    ["a paused bot holds", { ...orgBot, state: "paused" }, orgWithPool, ana, "hold paused"],
    ["the emergency stop refuses", orgBot, { ...orgWithPool, settings: { ...settings, estop: true } }, ana, "refuse estop"],
  ])("%s", (_, bot, ctx, ask, expected) => {
    expect(say(decideCredential(bot, ctx, ask))).toBe(expected);
  });

  it("an asker without a plan is offered the org's key when it set one", () => {
    const d = decideCredential(orgBot, { ...orgNoPool, settings: { ...settings, asker_fallback: "acme-anthropic" } }, { asker: "bo", askerHasPlan: false });
    expect(d.kind === "refuse" && d.offer).toBe("acme-anthropic");
  });
});
