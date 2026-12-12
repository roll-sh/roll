import { Cpu, KeyRound, Network, Users, UserRound } from "lucide-react";
import type { ReactNode } from "react";
import { Select } from "@/components/agents/ui/select";
import { Link } from "@/components/link";
import type { BotCredential, BotOptions, CredentialMode, OwnerBotSettings, Pool, Teammates } from "@/lib/bots-api";
import { decideCredential, decisionLine, effectiveDefault, gatewayOf, type BotForCredential, type CredentialContext } from "@/lib/bot-credential";
import { providerName } from "@/lib/bot-state";
import { ChoiceList, Tag, type ChoiceOption } from "./app-ui";

/**
 * The credential picker (docs/code/bots.md §10.3): what a bot's turns run on, each choice with its
 * sentence, at the three levels §3 has. The bot's own picker overrides its owner's default
 * ("Inherit" says what that default is now); a personal bot also says what happens when a
 * teammate asks. Under it, one line says what a turn would run on as chosen, decided the way the
 * server decides it (`bot-credential.ts`), and which setting decided.
 */

/** §10.3's sentences, kept in one place so every level says them the same way. */
export const MEANS = {
  owner_plan: (home: string | null) => (
    <>
      Runs the official <code className="font-mono text-[12px] text-fg/85">claude</code> app, signed in as you, on {home ?? "your computer"}. roll never sees or stores your sign-in.
    </>
  ),
  pool: "Runs on the accounts your members added to the pool.",
  gateway: "Runs on the accounts connected to the model gateway.",
  asker_plan: "Runs on the plan of whoever asked, on their own computer or sandbox. Askers set this up once.",
  endpoint: "Pick an endpoint. API keys only for Anthropic and OpenAI.",
  credits:
    "Some plans include monthly API credits. Anthropic's help centre (updated Oct 7 2026, articles 15036540 and 17154008; read 2026-12-06) says Max, Ultra and Team plans include API credits used with an API key from the Console org linked to the plan. Make a key there and add it here like any key.",
};

export const MODE_ICON: Record<CredentialMode, typeof Users> = { pool: Users, owner_plan: Cpu, asker_plan: UserRound, endpoint: KeyRound, gateway: Network };

/** What a default comes to, in words: "the model gateway", "each asker's own plan". */
export const defaultText = (d: CredentialMode, org: boolean, endpoint: string | null) =>
  d === "pool"
    ? "the org's pool"
    : d === "gateway"
      ? "the model gateway"
      : d === "asker_plan"
        ? "each asker's own plan"
        : d === "owner_plan"
          ? org
            ? "its person's plan"
            : "your own plan"
          : `key '${endpoint ?? "none chosen"}'`;

/** Why "Model gateway" can't be picked: the owner runs none (unknown behind a pool: allowed). */
export const NO_GATEWAY = "No model gateway runs here yet. Set up model access in Agents first.";

export interface PickerContext {
  org: boolean;
  settings: OwnerBotSettings;
  pool: Pool | null;
  options: BotOptions | null;
  /** The bot's home's label, for the owner's-plan sentence. */
  home: string | null;
  /** Where the owner's settings are, for "Inherit"'s link. */
  settingsHref: string;
}

export function credentialContext(ctx: Pick<PickerContext, "org" | "settings" | "pool" | "options">): CredentialContext {
  return {
    org: ctx.org,
    settings: ctx.settings,
    pool: ctx.pool,
    endpoints: Object.fromEntries((ctx.options?.endpoints ?? []).map((e) => [e.id, e.name])),
    gateway: gatewayOf(ctx.settings),
  };
}

/** Endpoints as a picker's options: keys only where the provider is Anthropic's or OpenAI's. */
export function EndpointSelect({ value, onChange, options, label = "Key or endpoint" }: { value: string | null; onChange: (id: string) => void; options: BotOptions | null; label?: string }) {
  const eps = options?.endpoints ?? [];
  if (!eps.length)
    return (
      <p className="rounded-lg border border-dashed border-line px-3 py-2 text-[12.5px] text-muted">
        No endpoints yet. Add one in{" "}
        <Link href="/dashboard/agents" className="text-accent hover:underline">
          Agents → Endpoints
        </Link>
        .
      </p>
    );
  return (
    <Select
      label={label}
      value={value}
      onChange={onChange}
      className="max-w-sm"
      placeholder="Choose a key or endpoint"
      options={eps.map((e) => ({ value: e.id, label: e.name, hint: e.keys_only ? `${e.kind} · an API key` : e.kind, icon: <KeyRound className="size-3.5 text-subtle" /> }))}
    />
  );
}

/** The bot's own picker: Inherit, or one of the four. */
export function BotCredentialPicker({
  bot,
  value,
  onChange,
  ctx,
}: {
  bot: BotForCredential;
  value: { credential: BotCredential; endpoint_id: string | null; teammates: Teammates };
  onChange: (v: { credential: BotCredential; endpoint_id: string | null; teammates: Teammates }) => void;
  ctx: PickerContext;
}) {
  const cc = credentialContext(ctx);
  const eff = effectiveDefault(cc);
  const person = bot.owner_user;
  const set = (p: Partial<typeof value>) => onChange({ ...value, ...p });
  const opts: ChoiceOption<BotCredential>[] = [
    {
      value: "inherit",
      // What it comes to now, in the label itself: "Auto: the model gateway".
      label: `Auto: ${defaultText(eff, ctx.org, ctx.settings.default_endpoint ? (ctx.options?.endpoints.find((e) => e.id === ctx.settings.default_endpoint)?.name ?? null) : null)}`,
      badge: <Tag>Recommended</Tag>,
      means: (
        <>
          {ctx.org ? "The org's default" : "Your default"}, as it is when a turn starts.{" "}
          <Link href={ctx.settingsHref} className="text-fg/80 underline decoration-line-3 underline-offset-2 hover:decoration-fg/60">
            Change it
          </Link>
        </>
      ),
    },
    {
      value: "owner_plan",
      label: person ? `@${person}'s plan` : "Its person's plan",
      means: MEANS.owner_plan(ctx.home),
      disabled: !person,
      why: "An org has no plan of its own. A person's own bot can run on its person's plan.",
    },
    {
      value: "pool",
      label: "The org's pool",
      means: MEANS.pool,
      disabled: !ctx.org || !ctx.pool,
      why: !ctx.org ? "Only an org has a pool." : "This org has no pool. An admin can make one in Settings → Bots → Pool.",
    },
    { value: "gateway", label: "Model gateway", means: MEANS.gateway, disabled: cc.gateway === false, why: NO_GATEWAY },
    { value: "asker_plan", label: "Each asker's plan", means: MEANS.asker_plan, disabled: !ctx.org, why: "A person's bot is only ever asked by its person." },
    {
      value: "endpoint",
      label: "A key or endpoint",
      means: MEANS.endpoint,
      more: (
        <span className="block space-y-2">
          <EndpointSelect value={value.endpoint_id} onChange={(id) => set({ endpoint_id: id })} options={ctx.options} />
          <span className="block text-[12px] leading-snug text-subtle">{MEANS.credits}</span>
        </span>
      ),
    },
  ];
  return (
    <div className="space-y-4">
      <ChoiceList name="credential" label="What its turns run on" value={value.credential} options={opts} onChange={(v) => set({ credential: v, endpoint_id: v === "endpoint" ? (value.endpoint_id ?? ctx.settings.default_endpoint) : value.endpoint_id })} />
      {bot.personal && person && ctx.org && (
        <div>
          <p className="mb-2 text-[12.5px] font-medium">When a teammate asks it</p>
          <ChoiceList
            name="teammates"
            label="When a teammate asks it"
            value={value.teammates}
            onChange={(t) => set({ teammates: t })}
            options={[
              { value: "ask_owner", label: `Ask @${person} each time`, means: `@${person} is asked whose plan the turn runs on. It waits until they answer.` },
              { value: "owner_plan", label: `Run on @${person}'s plan`, means: `Teammates' turns use @${person}'s plan too, and count against its limits.` },
              { value: "asker_plan", label: "Run on the teammate's own plan", means: "A teammate's turn runs on their own plan, set up once in Settings → Bots → You." },
            ]}
          />
        </div>
      )}
      <Preview bot={{ ...bot, credential: value.credential, endpoint_id: value.endpoint_id, teammates: value.teammates }} ctx={ctx} />
    </div>
  );
}

/**
 * What it comes to, as three lines: a turn someone asks for, a teammate's (personal bots), and one
 * no one waits for (a schedule, a check). Each says which setting decided.
 */
export function Preview({ bot, ctx }: { bot: BotForCredential; ctx: PickerContext }) {
  const c = credentialContext(ctx);
  const me = bot.owner_user ?? "you";
  const rows: { who: ReactNode; line: string }[] = [
    { who: bot.personal ? `@${me} asks` : "Someone asks", line: decisionLine(decideCredential(bot, c, { asker: bot.owner_user ?? "you", askerHasPlan: true })) },
  ];
  if (bot.personal && bot.owner_user && ctx.org) rows.push({ who: "A teammate asks", line: decisionLine(decideCredential(bot, c, { asker: "a-teammate", askerHasPlan: true })).replace("@a-teammate's", "the teammate's") });
  rows.push({ who: "No one is waiting", line: decisionLine(decideCredential(bot, c, { asker: null, askerHasPlan: false })) });
  return (
    <dl className="divide-y divide-line rounded-xl border border-line bg-fg/[0.015] text-[12.5px]">
      {rows.map((r, i) => (
        <div key={i} className="flex flex-wrap gap-x-3 gap-y-0.5 px-3.5 py-2">
          <dt className="w-36 shrink-0 text-subtle">{r.who}</dt>
          <dd className="min-w-0 flex-1 text-fg/85">{r.line.replace(/@you's/g, "your")}</dd>
        </div>
      ))}
    </dl>
  );
}

export const modeLabel = (m: CredentialMode, provider = "claude") =>
  m === "pool" ? "The org's pool" : m === "gateway" ? "Model gateway" : m === "owner_plan" ? "Its person's plan" : m === "asker_plan" ? `Each asker's ${providerName(provider)} plan` : "A key or endpoint";
