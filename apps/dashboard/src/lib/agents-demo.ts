/**
 * A simulated owner for `/dashboard/agents?demo`: two machines, projects, threads in every state,
 * subagents, approvals that arrive and wait, and text that streams, all behind the same
 * `AgentsTransport` the relay uses, so the canvas can't tell the difference. For development,
 * screenshots and the marketing page; never talks to the network.
 */

import { avatarSvg } from "@roll/brand/geometry";
import { checkProjectIcon } from "./agents-identity";
import type {
  MachineLifetime,
  EndpointInfo,
  ProviderId,
  NodeId,
  EndpointSpec,
  PullOutcome,
  PullResult,
  Approval,
  ChangeStatus,
  Landing,
  Checkpoint,
  CleanupReport,
  DiskItem,
  Command,
  ContextUsage,
  DiffStat,
  Entity,
  FileChange,
  FsEntry,
  Machine,
  MachineId,
  MachineInfo,
  MachineSettings,
  Mirrored,
  Node,
  NodeBody,
  Project,
  ModelOption,
  ProviderInfo,
  RegistryAgent,
  RegistryInstalled,
  UsageLimits,
  Question,
  Reply,
  Request,
  RequestResponse,
  Run,
  SandboxInfo,
  SandboxPrice,
  SandboxTier,
  State,
  StreamEvent,
  Terminal,
  Thread,
  ThreadId,
  Todo,
} from "./agents-api";
import { DEFAULT_AUTO_SETTLE, EMPTY_INBOX, NO_SETTINGS, POOL_ENDPOINT, reachable, DISK_FEATURE, USAGE_FEATURE } from "./agents-api";
import type { AgentsTransport } from "./agents-client";
import { promptWithNames } from "./agents-compose";
import { DemoAutomations } from "./automations-demo";
import { memoryCanvas, memoryEndpoints, memorySettings, type AgentsServices, type ProjectChoice, type RepoChoice, type RepoGroup } from "./agents-services";
import { offeredProviders, settingsError } from "./machine-settings";
import { checkEndpoint, demoModels, incompatible, setEndpoint, withEndpoints } from "./agents-endpoints";
import { DemoGateway, oldHost } from "./agents-gateway-demo";
import { PLAN_IMPLEMENTATION_PREFIX, planTitle } from "./agents-plan";
import { ApiError } from "./code-api";
import { memoryLinear, type LinearStatus, type LinearTeam } from "./linear-api";
import { demoLookup } from "./lookup-demo";
import type { Sandbox, SandboxOffer, SandboxUsageRow } from "./sandboxes-api";
import { demoSandboxPrice } from "./sandbox-sizes";
import { isMemberId, MAX_MEMBERS, type ChatInstall, type ChatPlatform, type Integrations, type IntegrationsApi } from "./integrations-api";
import { reasoningLevels } from "@/lib/agents-model-options";

// ── the cast ──

/** Codex reports this window for its GPT-5.5 models (`modelContextWindow`). */
const CODEX_WINDOW = 258_400;

/** The demo models' windows, as the daemon's adapters report them (T3's model manifest for Claude). */
const lifetimeEnds = (l: MachineLifetime, used: number) => ("at" in l ? l.at : used + ("idle_minutes" in l ? l.idle_minutes : l.idle_hours * 60) * 60_000);

function contextWindow(model: string | null): number | null {
  if (!model) return null;
  if (model.startsWith("gpt-")) return CODEX_WINDOW;
  if (model.startsWith("claude-")) return /-4-5\b/.test(model) ? 200_000 : 1_000_000;
  return null;
}

/** The demo's Claude options, as the daemon's catalog describes them (T3's model manifest). */
const CLAUDE_EFFORTS = ["low", "medium", "high", "xhigh", "max"];
const ultra = [
  { id: "ultracode", label: "Ultracode", description: "xhigh effort plus multi-agent workflow orchestration" },
  { id: "ultrathink", label: "Ultrathink", description: "Starts each prompt with Ultrathink" },
];
const claudeReasoning = (def: string, extra = ultra): ModelOption => ({ ...reasoningLevels(CLAUDE_EFFORTS, def), choices: [...reasoningLevels(CLAUDE_EFFORTS).choices, ...extra] });
const fastMode: ModelOption = { type: "boolean", id: "fastMode", label: "Fast Mode", description: "Faster output at a higher price", default: false, role: "speed" };
const contextWindowOption = (def: string): ModelOption => ({
  type: "select",
  id: "contextWindow",
  label: "Context Window",
  choices: [
    { id: "200k", label: "200k" },
    { id: "1m", label: "1M" },
  ],
  default: def,
  role: "context_window",
});

const claude = (auth: ProviderInfo["auth"] = "ready"): ProviderInfo => ({
  id: "claude",
  name: "Claude Code",
  installed: true,
  version: "2.1.290",
  auth,
  detail: auth === "ready" ? "Logged in (Max)" : "Run `claude /login`",
  models: [
    { id: "claude-opus-5-5", name: "Claude Opus 5.5", short_name: "Opus 5.5", default: true, options: [claudeReasoning("medium"), fastMode] },
    { id: "claude-sonnet-5", name: "Claude Sonnet 5", short_name: "Sonnet 5", default: false, options: [claudeReasoning("high", ultra.slice(1))] },
    { id: "claude-haiku-5", name: "Claude Haiku 5", short_name: "Haiku 5", default: false, options: [claudeReasoning("medium")] },
    { id: "claude-opus-4-6", name: "Claude Opus 4.6", short_name: "Opus 4.6", default: false, legacy: true, options: [{ ...reasoningLevels(["low", "medium", "high", "max"], "high") }, fastMode, contextWindowOption("1m")] },
    { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", short_name: "Sonnet 4.6", default: false, legacy: true, options: [reasoningLevels(["low", "medium", "high", "max"], "high"), contextWindowOption("200k")] },
    { id: "claude-haiku-4-5", name: "Claude Haiku 4.5", short_name: "Haiku 4.5", default: false, legacy: true, options: [{ type: "boolean", id: "thinking", label: "Thinking", default: true }] },
  ],
  update_required: [{ id: "claude-haiku-5-5", name: "Claude Haiku 5.5", min_version: "2.1.293" }],
  capabilities: { steer: true, fork: true, rollback: false, plan_mode: true, images: true, subagents: true, mode_switch: true, compact: true },
  ...(auth === "ready" ? { usage_limits: demoLimits(38, 71) } : {}),
});

/** An account's limits as Codex and Claude Code report them: a 5-hour session and a week. */
function demoLimits(session: number, weekly: number, plan?: string): UsageLimits {
  const now = Date.now();
  return {
    checked_at: now,
    windows: [
      { id: "primary", kind: "session", label: "Session", used_percent: session, resets_at: now + 2 * 3_600_000 + 10 * 60_000, window_minutes: 300 },
      { id: "secondary", kind: "weekly", label: "Weekly", used_percent: weekly, resets_at: now + 3 * 86_400_000, window_minutes: 10_080 },
    ],
    ...(plan ? { plan } : {}),
  };
}

/** Codex's service tiers, as `model/list` reports them. */
const serviceTier = (def = "default"): ModelOption => ({
  type: "select",
  id: "serviceTier",
  label: "Service Tier",
  choices: [
    { id: "default", label: "Standard" },
    { id: "priority", label: "Fast", description: "2x speed, increased usage" },
  ],
  default: def,
  role: "speed",
});

const codex = (auth: ProviderInfo["auth"] = "ready"): ProviderInfo => ({
  id: "codex",
  name: "Codex",
  installed: true,
  version: "0.164.0",
  auth,
  detail: auth === "ready" ? "Logged in with ChatGPT" : "Run `codex login`",
  models: [
    { id: "gpt-5.5-codex", name: "GPT-5.5 Codex", default: true, options: [reasoningLevels(["low", "medium", "high", "xhigh"], "medium"), serviceTier()] },
    { id: "gpt-5.5", name: "GPT-5.5", default: false, options: [reasoningLevels(["minimal", "low", "medium", "high"], "medium"), serviceTier("priority")] },
    { id: "gpt-5.5-mini", name: "GPT-5.5 Mini", default: false, options: [reasoningLevels(["low", "medium", "high"], "low")], images: false },
  ],
  update_required: [],
  capabilities: { steer: true, fork: true, rollback: true, plan_mode: true, images: true, subagents: true, mode_switch: false, compact: true },
  ...(auth === "ready" ? { usage_limits: demoLimits(12, 46, "pro") } : {}),
});

const gemini: ProviderInfo = {
  id: "acp:gemini",
  name: "Gemini CLI",
  installed: true,
  version: "0.31.0",
  auth: "unknown",
  detail: "ACP agent from the daemon config",
  models: [
    { id: "gemini-3-pro", name: "Gemini 3 Pro", default: true, options: [] },
    { id: "gemini-3-flash", name: "Gemini 3 Flash", default: false, options: [] },
  ],
  update_required: [],
  capabilities: { steer: false, fork: false, rollback: false, plan_mode: false, images: true, subagents: false, mode_switch: false },
};

/** An ACP agent on the PATH that's still being checked, with nothing known yet. */
const grok: ProviderInfo = {
  id: "acp:grok",
  name: "Grok Build",
  installed: false,
  version: null,
  auth: "unknown",
  detail: "`grok` is not installed",
  models: [],
  update_required: [],
  capabilities: { steer: false, fork: false, rollback: false, plan_mode: true, images: true, subagents: false, mode_switch: true },
};

/** OpenCode 2 on its native driver (`opencode serve`): models from its catalog, a variant each. */
const opencode: ProviderInfo = {
  id: "opencode",
  name: "OpenCode",
  installed: true,
  version: "2.0.18",
  auth: "ready",
  detail: "2 models",
  models: [
    { id: "opencode/space-bunny-free", name: "Space Bunny Free", default: true, options: [reasoningLevels(["low", "medium", "high", "xhigh", "max"], "medium")] },
    { id: "anthropic/claude-sonnet-5", name: "Claude Sonnet 5", default: false, options: [reasoningLevels(["low", "high", "max"], "high")] },
  ],
  update_required: [],
  capabilities: { steer: true, fork: true, rollback: true, plan_mode: true, images: true, subagents: true, mode_switch: true, compact: true },
};

/** Pi (`pi --mode rpc`): the models its providers are logged in for, thinking levels per model. */
const pi: ProviderInfo = {
  id: "pi",
  name: "Pi",
  installed: true,
  version: "1.0.0",
  auth: "ready",
  detail: "Logged in for openrouter",
  models: [
    { id: "default", name: "Pi's default", default: true, options: [] },
    { id: "openrouter/deepseek/deepseek-v4-flash", name: "DeepSeek V4 Flash", default: false, options: [reasoningLevels(["off", "high", "xhigh"], "high")] },
  ],
  update_required: [],
  capabilities: { steer: true, fork: true, rollback: true, plan_mode: false, images: true, subagents: false, mode_switch: false, compact: true },
};

/** Muse Code (`muse serve`): Meta's models, reasoning per turn, its own usage window. */
const muse: ProviderInfo = {
  id: "muse",
  name: "Muse Code",
  installed: true,
  version: "1.4.6-R6000.1",
  auth: "unknown",
  detail: "Muse doesn't say whether it's logged in; run `muse login` if a turn fails",
  models: [{ id: "muse-spark-1.3-contributor", name: "Muse Spark 1.3", default: true, options: [reasoningLevels(["low", "medium", "high", "xhigh", "max"], "high")] }],
  update_required: [],
  capabilities: { steer: true, fork: false, rollback: false, plan_mode: false, images: true, subagents: true, mode_switch: false, compact: true },
  usage_limits: {
    checked_at: Date.now(),
    windows: [
      { id: "window", kind: "session", label: "Session", used_percent: 64, resets_at: Date.now() + 95 * 60_000, window_minutes: 300 },
      { id: "weekly", kind: "weekly", label: "Weekly", used_percent: 22, resets_at: Date.now() + 4 * 86_400_000 },
    ],
  },
};

/** Google Antigravity's ACP server, with its own flavour (eager sign-in, questions, subagents). */
const antigravity: ProviderInfo = {
  id: "acp:antigravity",
  name: "Google Antigravity",
  installed: true,
  version: "1.4.5",
  auth: "unknown",
  detail: "Signs in with: Log in with Google",
  models: [
    { id: "gemini-pro-agent", name: "Gemini 3.1 Pro (High)", default: true, options: [reasoningLevels(["low", "high"], "high")] },
    { id: "gemini-3.8-flash", name: "Gemini 3.8 Flash", default: false, options: [] },
  ],
  update_required: [],
  capabilities: { steer: false, fork: false, rollback: false, plan_mode: true, images: true, subagents: true, mode_switch: true },
};

/** What runs on each of the fleet's sandboxes, and opens in a browser. */
const DEMO_PORTS = [[{ port: 3000, name: "next-server" }, { port: 8080, name: "api" }], [], [{ port: 5173, name: "vite" }], []];

const size = (name: string, cpu: number, memory_gb: number, disk_gb: number, tier: SandboxTier = "shared"): SandboxOffer => ({ name, cpu, memory_gb, disk_gb, tier, hourly: demoSandboxPrice(tier, cpu, memory_gb, disk_gb) });
const DEMO_SIZES: SandboxOffer[] = [size("standard", 2, 4, 8), size("large", 4, 8, 16), size("xlarge", 4, 16, 32), size("vm", 2, 4, 8, "vm"), size("vm-large", 4, 8, 16, "vm")];
/** A self-hosted sandbox whose server states no cost. */
const FREE: SandboxPrice = { running: { price_usd: 0 }, stopped: { price_usd: 0 } };

/** How long a demo sandbox with nothing running stays up before it sleeps (scaled by `speed`). */
const DEMO_IDLE_MS = 20_000;

const DEMO_REPOS: RepoChoice[] = [
  { owner: "acme", name: "roll", full_name: "acme/roll", description: "keep the code rolling", visibility: "public", updated_at: 1_762_000_000 },
  { owner: "acme", name: "web", full_name: "acme/web", description: "The marketing site", visibility: "private", updated_at: 1_761_900_000 },
  { owner: "acme", name: "infra", full_name: "acme/infra", description: null, visibility: "private", updated_at: 1_761_800_000 },
  { owner: "acme", name: "docs", full_name: "acme/docs", description: "Guides and the API reference", visibility: "public", updated_at: 1_761_700_000 },
];

/** The orgs the demo person is in: one whose repos their machines clone, one that keeps its repos to its own machines. */
const DEMO_ORG_REPOS: RepoGroup[] = [
  {
    owner: "roll",
    org: true,
    repos: [
      { owner: "roll", name: "roll", full_name: "roll/roll", description: "keep the code rolling", visibility: "private", updated_at: 1_762_100_000 },
      { owner: "roll", name: "site", full_name: "roll/site", description: "roll.sh", visibility: "public", updated_at: 1_761_950_000 },
    ],
  },
  { owner: "northwind", org: true, repos: [], closed: "northwind keeps its repos to its own machines." },
];

/** The demo owner's roll projects: the app's two repos in one, infra in another, an org's repo in a third; docs in none. */
const DEMO_PROJECTS: ProjectChoice[] = [
  { id: "prj_demo_app", name: "Acme app", icon: { kind: "emoji", emoji: "🚀" }, repos: ["acme/web", "acme/roll"] },
  { id: "prj_demo_roll", name: "roll", icon: null, repos: ["roll/roll"] },
  { id: "prj_demo_infra", name: "Infrastructure", icon: null, repos: ["acme/infra"] },
];

/** The demo owner's Linear workspace: roll installed as its agent, deliveries coming in. */
function demoLinear(at = Date.now()): LinearStatus {
  const min = 60_000;
  return {
    connected: true,
    app: { oauth: true, webhook: true, webhook_url: "https://roll.example/v1/code/linear/webhook", redirect_uri: "https://roll.example/v1/code/linear/oauth/callback", secret_key: true },
    connection: {
      kind: "oauth",
      workspace: { id: "org_acme", name: "Acme", url_key: "acme", url: "https://linear.app/acme" },
      user: { id: "usr_roll", name: "roll" },
      agent: true,
      scopes: ["read", "write", "issues:create", "comments:create", "app:assignable", "app:mentionable"],
      status: "ok",
      error: null,
      expires_at: null,
      created_at: at - 9 * 24 * 60 * min,
      created_by: "demo",
      settings: { repos: { ENG: "roll", WEB: "web" }, default_repo: "roll" },
      webhook: { mode: "app", url: "https://roll.example/v1/code/linear/webhook", status: "ok", secret_hint: null, last_delivery_at: at - 2 * min, rejected_at: null, rejected_why: null },
    },
    deliveries: [
      { id: "ldl_demo4", at: at - 2 * min, delivery: "dlv_4", type: "AgentSessionEvent", action: "created", summary: "ENG-142 Speed up the lander's conflict check: Ada assigned roll", result: "recorded", events: 1 },
      { id: "ldl_demo3", at: at - 14 * min, delivery: "dlv_3", type: "Comment", action: "create", summary: "ENG-139: Grace commented", result: "recorded", events: 1 },
      { id: "ldl_demo2", at: at - 15 * min, delivery: "dlv_2", type: "Comment", action: "create", summary: "ENG-139: Grace commented", result: "duplicate", events: 0 },
      { id: "ldl_demo1", at: at - 52 * min, delivery: "dlv_1", type: "Issue", action: "update", summary: "WEB-31 Pricing page copy: moved to In Progress", result: "ignored", events: 0 },
    ],
  };
}

const DEMO_TEAMS: LinearTeam[] = [
  { id: "team_eng", key: "ENG", name: "Engineering" },
  { id: "team_web", key: "WEB", name: "Web" },
  { id: "team_ops", key: "OPS", name: "Operations" },
];

/**
 * The demo's chat ops, in memory: Slack connected to "Acme" (its members editable, disconnecting
 * forgets it), Discord not configured on the server, the GitHub App configured with two repos.
 * Connecting can't leave the demo, so it says why instead.
 */
export function demoIntegrations(): IntegrationsApi {
  const state: Integrations = {
    slack: {
      configured: true,
      installs: [
        {
          id: "chi_demo1",
          team_id: "T04ACME",
          team_name: "Acme",
          bot_user_id: "U07ROLLBOT",
          installer: "U02ADA",
          members: ["U03GRACE"],
          anyone: false,
          created_at: 1_761_500_000_000,
        },
      ],
    },
    discord: { configured: false, installs: [] },
    github: {
      configured: true,
      app_slug: "roll-code",
      install_url: "https://github.com/apps/roll-code/installations/new",
      repos: [
        { repo: "acme/roll", github: "acme-inc/roll", url: "https://github.com/acme-inc/roll", connected: true, mirror: "ok" },
        { repo: "acme/web", github: "acme-inc/web", url: "https://github.com/acme-inc/web", connected: true, mirror: "pending" },
      ],
    },
    sealing: true,
  };
  const find = (platform: ChatPlatform, id: string) => {
    const i = state[platform].installs.find((x) => x.id === id);
    if (!i) throw new ApiError(`integration ${id} not found`, 404, null);
    return i;
  };
  return {
    list: async () => structuredClone(state),
    install: async (_o, platform) => {
      throw new ApiError(`The demo can't connect ${platform === "slack" ? "Slack" : "Discord"}. On your own server, this opens its install page.`, 422, null);
    },
    update: async (_o, platform, id, patch) => {
      const i = find(platform, id);
      const members = patch.members?.map((m) => m.trim()).filter(Boolean);
      if (members && (members.length > MAX_MEMBERS || !members.every(isMemberId))) throw new ApiError("members are at most 200 platform user ids (letters and digits)", 400, null);
      const next: ChatInstall = { ...i, members: members ? [...new Set(members)] : i.members, anyone: patch.anyone ?? i.anyone };
      state[platform].installs = state[platform].installs.map((x) => (x.id === id ? next : x));
      return structuredClone(next);
    },
    remove: async (_o, platform, id) => {
      find(platform, id);
      state[platform].installs = state[platform].installs.filter((x) => x.id !== id);
    },
  };
}

/**
 * What a demo daemon reports about its providers and settings, as `roll agent up` does: the
 * providers that are on (custom models added), and the settings with what they fall back to.
 * `fileEnv` is what its `config.toml` sets, by name.
 */
function demoConfig(home: string, all: readonly ProviderInfo[], set: MachineSettings, fileEnv: Record<string, string[]> = {}): Pick<MachineInfo, "providers" | "settings"> {
  const data = `${home}/.local/share/roll/agent`;
  return {
    providers: offeredProviders(all, set),
    settings: {
      set,
      base: { worktree_dir: `${data}/worktrees`, branch_prefix: "roll", clone_dir: `${home}/roll`, pull_every: 60, max_depth: 3, max_children: 6, git_name: home.startsWith("/Users/") ? "Ada Lovelace" : null, git_email: null },
      providers: all.map((p) => ({ id: p.id, name: p.name, binary: p.id.startsWith("acp:") ? p.id.slice(4) : null, args: p.id.startsWith("acp:") ? 1 : 0, env: fileEnv[p.id] ?? [] })),
      config_path: `${data}/config.toml`,
      registry: [],
    },
  };
}

const CDN = "https://cdn.agentclientprotocol.com/registry/v1/latest";
/**
 * The ACP registry as the demo daemons list it (`registry.list`): real agents in every state a row
 * can be in. `same` is the providers that are the agent already (the daemon's `registry::same_as`).
 */
const DEMO_REGISTRY: (RegistryAgent & { same?: string[] })[] = [
  { id: "goose", name: "goose", version: "1.57.0", description: "A local, extensible, open source AI agent that automates engineering tasks", repository: "https://github.com/block/goose", icon: `${CDN}/goose.svg`, kinds: ["binary"], installable: true, integrity: "sha256" },
  { id: "auggie", name: "Auggie CLI", version: "0.37.0", description: "Augment Code's coding agent in the terminal", website: "https://www.augmentcode.com", icon: `${CDN}/auggie.svg`, kinds: ["npx"], installable: true, integrity: "registry" },
  { id: "kimi", name: "Kimi CLI", version: "1.52.0", description: "Moonshot AI's agent for the command line", repository: "https://github.com/MoonshotAI/kimi-cli", icon: `${CDN}/kimi.svg`, kinds: ["binary"], installable: true, integrity: "sha256" },
  { id: "mistral-vibe", name: "Mistral Vibe", version: "3.0.4", description: "Mistral's open-source coding assistant", repository: "https://github.com/mistralai/mistral-vibe", icon: `${CDN}/mistral-vibe.svg`, kinds: ["binary"], installable: true, integrity: "sha256" },
  { id: "fast-agent", name: "fast-agent", version: "0.10.1", description: "Define, prompt and test MCP-enabled agents and workflows", website: "https://fast-agent.ai", icon: `${CDN}/fast-agent.svg`, kinds: ["uvx"], installable: false, integrity: "registry" },
  { id: "junie", name: "Junie", version: "3959.5.0", description: "JetBrains' coding agent", website: "https://www.jetbrains.com/junie", icon: `${CDN}/junie.svg`, kinds: ["binary"], installable: true, integrity: "none" },
  { id: "cline", name: "Cline", version: "3.0.74", description: "Autonomous coding agent", repository: "https://github.com/cline/cline", icon: `${CDN}/cline.svg`, kinds: ["npx"], installable: true, integrity: "registry" },
  { id: "github-copilot-cli", name: "GitHub Copilot", version: "1.0.105", description: "GitHub's coding agent in your terminal", repository: "https://github.com/github/copilot-cli", icon: `${CDN}/github-copilot-cli.svg`, kinds: ["npx"], installable: true, integrity: "registry", same: ["acp:copilot"] },
  { id: "gemini", name: "Gemini CLI", version: "0.67.0", description: "Google's open-source AI agent", repository: "https://github.com/google-gemini/gemini-cli", icon: `${CDN}/gemini.svg`, kinds: ["npx"], installable: true, integrity: "registry" },
  { id: "grok-build", name: "Grok Build", version: "1.0.77", description: "xAI's coding agent", icon: `${CDN}/grok-build.svg`, kinds: ["npx"], installable: true, integrity: "registry", same: ["acp:grok"] },
  { id: "opencode", name: "OpenCode", version: "2.2.5", description: "The open source coding agent", website: "https://opencode.ai", icon: `${CDN}/opencode.svg`, kinds: ["binary"], installable: true, integrity: "sha256", same: ["opencode"] },
  { id: "antigravity-acp", name: "Google Antigravity", version: "1.4.5", description: "Google's agent-first coding environment", icon: `${CDN}/antigravity-acp.svg`, kinds: ["binary"], installable: true, integrity: "sha256", same: ["acp:antigravity"] },
];

const MBP = "mch_demo_ada";
/** The demo daemons' seal key (a test key's public half): the demo never opens what is sealed to it. */
const DEMO_SEAL_KEY = "KMIZzg7UJuV-Nxs3gUarEXCHzKlAkKSSSCaXrdLz4zg";
const BOX = "mch_demo_box";
/** The demo owner's always-on server: it runs roll's model gateway for the other machines. */
const SRV = "mch_demo_srv";
/** A local Docker sandbox on ai-server: it has no login of its own and uses the gateway. */
const DOCK = "mch_demo_dock";
/** A sandbox that hosts the org's CLIProxyAPI pool; build-box and ai-sandbox reach it through roll's relay. */
const POOLBOX = "mch_demo_pool";
/** A machine's endpoint at its port forwarded to the pool (the relay sets it on joining). */
const poolEndpoint = (providers: ProviderId[], at: number): EndpointInfo => ({
  id: POOL_ENDPOINT,
  name: "demo's pool",
  kind: "cliproxy",
  base_url: "http://127.0.0.1:41873",
  providers,
  key: "sealed",
  models: demoModels("cliproxy"),
  checked_at: at,
});
/** The demo owner's CLIProxyAPI: set on ada-mbp for Gemini CLI, and kept as a profile (the default for new sandboxes). */
const DEMO_CLIPROXY: EndpointSpec = { id: "cliproxy", name: "CLIProxyAPI", kind: "cliproxy", base_url: "http://100.64.0.7:8317", providers: ["acp:gemini"] };

const DIFF_QUEUE = `@@ -88,13 +88,17 @@ impl Queue {
     pub async fn claim(&self, repo: &RepoId) -> Result<Option<Claim>> {
-        let lease = self.leases.get(repo);
-        if lease.is_some_and(|l| l.expires_at > now()) {
-            return Ok(None);
-        }
-        self.leases.insert(repo.clone(), Lease::new(now() + LEASE));
+        // One write closure: read and claim together, so two nodes can't both win.
+        self.db
+            .write(|tx| {
+                let held = tx.lease(repo)?;
+                if held.is_some_and(|l| l.expires_at > tx.now()) {
+                    return Ok(None);
+                }
+                tx.put_lease(repo, Lease::new(tx.now() + LEASE))?;
+                Ok(Some(Claim::new(repo)))
+            })
+            .await
-        Ok(Some(Claim::new(repo)))
     }
`;

const DIFF_TEST = `@@ -210,6 +210,22 @@ async fn two_nodes_claim_once() {
+#[tokio::test]
+async fn claim_is_atomic_under_contention() {
+    let (a, b) = two_nodes().await;
+    let repo = repo("acme/web");
+    let (x, y) = tokio::join!(a.claim(&repo), b.claim(&repo));
+    assert_eq!(x.unwrap().is_some() as u8 + y.unwrap().is_some() as u8, 1);
+}
`;

const DIFF_STATUS = `@@ -40,6 +40,12 @@ pub struct StatusArgs {
     /// Only this repo.
     pub repo: Option<String>,
+    /// Print the status as JSON.
+    #[arg(long)]
+    pub json: bool,
 }
@@ -71,4 +77,8 @@ pub async fn status(args: StatusArgs) -> Result<()> {
-    print_table(&status);
+    if args.json {
+        println!("{}", serde_json::to_string_pretty(&status)?);
+    } else {
+        print_table(&status);
+    }
`;

const DIFF_NEXT = `@@ -1,6 +1,6 @@
 {
   "dependencies": {
-    "next": "16.3.2",
+    "next": "16.4.1",
     "react": "19.3.0",
`;

const fc = (path: string, change: FileChange["change"], diff: string): FileChange => ({ path, change, diff });

/** The demo's whole-thread count: the lines so far plus a run's. */
function addStat(a: DiffStat | null | undefined, b: DiffStat): DiffStat {
  return { files: (a?.files ?? 0) + b.files, additions: (a?.additions ?? 0) + b.additions, deletions: (a?.deletions ?? 0) + b.deletions };
}

function stat(files: FileChange[]): DiffStat {
  let additions = 0;
  let deletions = 0;
  for (const f of files) {
    for (const l of (f.diff ?? "").split("\n")) {
      if (l.startsWith("+")) additions++;
      else if (l.startsWith("-")) deletions++;
    }
  }
  return { files: files.length, additions, deletions };
}

// ── scripts: what each simulated run does ──

type Step =
  | { say: string }
  | { think: string }
  | { plan: string }
  | { todos: Todo[] }
  | { tool: { name: string; kind: "command" | "edit" | "read" | "search" | "web" | "mcp" | "other"; title: string; input?: unknown; output?: string; files?: FileChange[]; exit?: number; ms?: number } }
  | { sub: { agent: string; prompt: string; steps: Step[]; result: string; model?: string } }
  | { ask: Pick<Approval, "action" | "title" | "decisions"> & Partial<Approval> }
  | { questions: Question[] }
  | { wait: number }
  /** The provider compacts the context (T3's compaction row): to `after` tokens, a quarter of it by default. */
  | { compact: { after?: number } }
  /** Hand tasks to subagents through roll's orchestrator MCP: each is a thread of its own under this one. */
  | { delegate: DemoTask[] };

/** A task an orchestrator delegates (`delegate_task`): a child thread that runs `steps`. */
interface DemoTask {
  title: string;
  task: string;
  provider: string;
  model: string;
  steps: Step[];
}

/** One line of a goal, for titles and briefs. */
function gist(goal: string, max = 60) {
  const line = goal.trim().split("\n")[0].replace(/[.!?]+$/, "");
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

/**
 * What an orchestrator does with a goal: look at the project, plan, tell the user, hand three
 * parts to subagents in their own worktrees (on the machine's other provider where it has one),
 * and end its turn; each result wakes it (`reviewScript`).
 */
function orchestratorScript(goal: string, providers: readonly string[]): Step[] {
  const g = gist(goal);
  const other = providers.includes("codex") ? ["codex", "gpt-5.5-codex"] : ["claude", "claude-sonnet-5"];
  const tasks: DemoTask[] = [
    {
      title: `Build: ${gist(goal, 40)}`,
      task: `Implement this in the project: ${g}.\n\nFollow the patterns around it and keep the change small. Done when it builds and the existing tests pass; report the files you changed.`,
      provider: "claude",
      model: "claude-opus-5-5",
      steps: [
        { think: "Find where this belongs before touching anything." },
        { tool: { name: "Grep", kind: "search", title: "settings", output: "src/dashboard/settings/page.tsx\nsrc/components/settings-form.tsx\n", ms: 900 } },
        { tool: { name: "Read", kind: "read", title: "src/components/settings-form.tsx", ms: 800 } },
        { tool: { name: "Edit", kind: "edit", title: "src/components/settings-form.tsx", files: [fc("src/components/settings-form.tsx", "modify", "@@ -12,3 +12,9 @@\n   return (\n     <form>\n+      <ThemeSwitch />\n")], ms: 1100 } },
        { tool: { name: "Bash", kind: "command", title: "pnpm build", output: "▲ Next.js 16.4.1\n✓ Compiled successfully in 9.8s\n", exit: 0, ms: 1800 } },
        { say: `Done: ${g}. Changed \`src/components/settings-form.tsx\`; the build passes and the existing tests are green.` },
      ],
    },
    {
      title: `Tests: ${gist(goal, 40)}`,
      task: `Write tests for: ${g}.\n\nCover the main path and one edge case, next to the existing tests. Done when they pass.`,
      provider: other[0],
      model: other[1],
      steps: [
        { tool: { name: "shell", kind: "read", title: "ls src/**/*.test.tsx", output: "src/components/settings-form.test.tsx\n", exit: 0, ms: 700 } },
        { tool: { name: "apply_patch", kind: "edit", title: "src/components/settings-form.test.tsx", files: [fc("src/components/settings-form.test.tsx", "modify", "@@ -40,0 +41,8 @@\n+it(\"remembers the choice\", async () => {\n+  render(<SettingsForm />);\n+});\n")], ms: 1000 } },
        {
          ask: {
            action: "command",
            title: "Run `pnpm test settings`",
            command: "pnpm test settings",
            reason: "Run the new tests",
            tool: "shell",
            input: { command: "pnpm test settings" },
            decisions: ["accept", "accept_for_session", "decline", "cancel"],
          },
        },
        { tool: { name: "shell", kind: "command", title: "pnpm test settings", output: " ✓ src/components/settings-form.test.tsx (6 tests) 412ms\n\n Test Files  1 passed (1)\n      Tests  6 passed (6)\n", exit: 0 } },
        { say: "Added two tests in `src/components/settings-form.test.tsx` (the main path and a reload); all 6 pass." },
      ],
    },
    {
      title: `Docs: ${gist(goal, 40)}`,
      task: `Document this for users: ${g}.\n\nOne short section in the docs where the feature lives, and a line in the changelog.`,
      provider: "claude",
      model: "claude-sonnet-5",
      steps: [
        { tool: { name: "Read", kind: "read", title: "docs/settings.md", ms: 700 } },
        { tool: { name: "Edit", kind: "edit", title: "docs/settings.md", files: [fc("docs/settings.md", "modify", "@@ -20,0 +21,4 @@\n+## Appearance\n+\n+Pick light, dark or the system's theme.\n")], ms: 900 } },
        { tool: { name: "Edit", kind: "edit", title: "CHANGELOG.md", files: [fc("CHANGELOG.md", "modify", "@@ -1,0 +2,1 @@\n+- Settings: choose the theme.\n")], ms: 600 } },
        { say: "Documented it in `docs/settings.md` (Appearance) and added a changelog line." },
      ],
    },
  ];
  return [
    { think: `The goal: "${g}". Look at how the project is laid out before splitting it up.` },
    { tool: { name: "Bash", kind: "command", title: "git ls-files | head -40", output: "README.md\nsrc/dashboard/settings/page.tsx\nsrc/components/settings-form.tsx\nsrc/components/settings-form.test.tsx\ndocs/settings.md\n", exit: 0, ms: 900 } },
    { tool: { name: "Read", kind: "read", title: "README.md", ms: 700 } },
    { plan: `1. Build it (Claude Code, own worktree)\n2. Tests for it (${other[0] === "codex" ? "Codex" : "Claude Code"}, own worktree)\n3. Docs and changelog (Claude Code, own worktree)\n4. Check each result, then sum up` },
    { say: "The plan: three agents in parallel, each in its own worktree so they never collide. I'll check each result as it comes in." },
    { tool: { name: "orchestrator_capabilities", kind: "mcp", title: "roll · orchestrator_capabilities", ms: 500 } },
    { delegate: tasks },
  ];
}

/** An orchestrator woken by results: check them, and sum up once nothing is left. */
function reviewScript(titles: string[], left: number): Step[] {
  const done = titles.join(", ");
  return left > 0
    ? [
        { think: `${done} finished. Look at the diff before trusting it.` },
        { tool: { name: "Bash", kind: "command", title: "git diff --stat main...", output: " 2 files changed, 14 insertions(+), 1 deletion(-)\n", exit: 0, ms: 900 } },
        { say: `${done}: done and checked. Waiting on ${left} more.` },
      ]
    : [
        { think: "Everything is back. Run the whole suite on the combined work." },
        { tool: { name: "Bash", kind: "command", title: "pnpm test", output: " Test Files  14 passed (14)\n      Tests  128 passed (128)\n", exit: 0, ms: 1600 } },
        { say: `All done. ${titles.length > 1 ? `${done} finished` : `${done} finished last`}; every part is in its own branch, the whole suite passes, and nothing is left open.` },
      ];
}

const flakyScript: Step[] = [
  { think: "The test claims a lease twice from two nodes. If the read and the write aren't in one transaction, both can see no lease and both claim it." },
  { say: "I'll start by reading the queue claim path and the test that flakes." },
  { tool: { name: "Read", kind: "read", title: "crates/code-control/src/queue.rs", input: { file_path: "crates/code-control/src/queue.rs" }, ms: 700 } },
  {
    todos: [
      { text: "Reproduce the flake", status: "in_progress" },
      { text: "Make claim() atomic", status: "pending" },
      { text: "Add a contention test", status: "pending" },
    ],
  },
  {
    sub: {
      agent: "Explore",
      prompt: "Find every caller of Queue::claim and how each handles None",
      steps: [
        { tool: { name: "Grep", kind: "search", title: "claim\\(", input: { pattern: "claim\\(" }, output: "src/queue.rs:88\nsrc/lander.rs:212\nsrc/cluster.rs:57\n", ms: 900 } },
        { tool: { name: "Read", kind: "read", title: "crates/code-control/src/lander.rs", ms: 800 } },
      ],
      result: "3 callers; all treat None as \"someone else holds it\" and retry after 250 ms.",
      model: "claude-haiku-5-5",
    },
  },
  { tool: { name: "Bash", kind: "command", title: "cargo test -p code-control claim -- --test-threads 16", input: { command: "cargo test -p code-control claim -- --test-threads 16" }, output: "running 4 tests\ntest queue::two_nodes_claim_once ... FAILED\n\nfailures:\n  left: 2\n right: 1\n\ntest result: FAILED. 3 passed; 1 failed\n", exit: 101, ms: 2200 } },
  { say: "Reproduced: with 16 threads both nodes win the claim about one run in ten. The read and the insert are two statements, so I'll put them in one `db.write` closure." },
  {
    tool: {
      name: "Edit",
      kind: "edit",
      title: "crates/code-control/src/queue.rs",
      files: [fc("crates/code-control/src/queue.rs", "modify", DIFF_QUEUE)],
      ms: 900,
    },
  },
  {
    tool: {
      name: "Edit",
      kind: "edit",
      title: "crates/code-control/tests/concurrency.rs",
      files: [fc("crates/code-control/tests/concurrency.rs", "modify", DIFF_TEST)],
      ms: 700,
    },
  },
  {
    todos: [
      { text: "Reproduce the flake", status: "completed" },
      { text: "Make claim() atomic", status: "completed" },
      { text: "Add a contention test", status: "in_progress" },
    ],
  },
  {
    ask: {
      action: "command",
      title: "Run `cargo test -p code-control`",
      command: "cargo test -p code-control",
      cwd: "/Users/ada/roll",
      reason: "Check the fix across the whole crate",
      tool: "Bash",
      input: { command: "cargo test -p code-control" },
      decisions: ["accept", "accept_for_session", "decline", "cancel"],
    },
  },
  { tool: { name: "Bash", kind: "command", title: "cargo test -p code-control", input: { command: "cargo test -p code-control" }, output: "running 412 tests\n...\ntest queue::claim_is_atomic_under_contention ... ok\ntest queue::two_nodes_claim_once ... ok\n\ntest result: ok. 412 passed; 0 failed; finished in 38.2s\n", exit: 0, ms: 2600 } },
  {
    todos: [
      { text: "Reproduce the flake", status: "completed" },
      { text: "Make claim() atomic", status: "completed" },
      { text: "Add a contention test", status: "completed" },
    ],
  },
  { say: "Fixed. `claim()` now reads and writes the lease in one `db.write` closure, so two nodes can't both win, and `claim_is_atomic_under_contention` races 16 claims to prove it. All 412 tests pass." },
];

const auditScript: Step[] = [
  { say: "Auditing every caller of `claim()` for the retry behaviour." },
  { tool: { name: "shell", kind: "command", title: "rg -n 'claim\\(' crates", output: "crates/code-control/src/queue.rs:88\ncrates/code-control/src/lander.rs:212\ncrates/code-control/src/cluster.rs:57\n", exit: 0, ms: 1100 } },
  { tool: { name: "read", kind: "read", title: "crates/code-control/src/cluster.rs", ms: 900 } },
  { say: "All three callers back off and retry; `cluster.rs` also checks `owns_repo` first, which is right." },
];

const ciScript: Step[] = [
  { think: "The repo runs GitHub Actions; roll checks read `roll.toml` from the default branch. A plan first, since this is plan mode." },
  { tool: { name: "shell", kind: "read", title: "cat .github/workflows/ci.yml", output: "name: ci\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n", exit: 0, ms: 800 } },
  {
    plan: "## Move CI to roll checks\n\n1. Add `roll.toml` with a `test` check running `pnpm test` in `node:22`.\n2. Make `test` a required check on `main`.\n3. Keep the GitHub workflow for one week, then delete it.\n\nNothing changes until you approve the plan.",
  },
  { ask: { action: "plan", title: "Carry out the plan", decisions: ["accept", "decline"] } },
  { tool: { name: "apply_patch", kind: "edit", title: "roll.toml", files: [fc("roll.toml", "add", '@@ -0,0 +1,4 @@\n+[checks.test]\n+image = "node:22"\n+run = "pnpm install && pnpm test"\n+required = true\n')], ms: 900 } },
  { say: "Added `roll.toml` with a required `test` check. The GitHub workflow stays for now." },
];

/** A plan a Codex run ended with in plan mode: no approval, the composer offers Implement (T3). */
const BILLING_PLAN =
  "# Export invoices as CSV\n\n1. Add `GET /v1/billing/invoices.csv` in `crates/billing/src/http.rs`, streaming rows from the `invoices` table (one owner, a date range).\n2. Reuse `InvoiceRow` for the columns: number, date, amount, currency, status.\n3. Add an **Export CSV** button beside the invoice list in `apps/dashboard/src/components/billing/invoices.tsx`.\n4. Test the route in `crates/billing/tests/http.rs` (empty range, one invoice, 10 000 invoices streamed).\n\nNothing changes until you say so.";

/** T3's "Implement": the plan comes back as a message in build mode, and the agent carries it out. */
function implementScript(plan: string): Step[] {
  const title = planTitle(plan) ?? "the plan";
  return [
    { think: `Carrying out "${title}" step by step.` },
    { todos: [{ text: "Add the route", status: "in_progress" }, { text: "Add the button", status: "pending" }, { text: "Test it", status: "pending" }] },
    { tool: { name: "apply_patch", kind: "edit", title: "crates/billing/src/http.rs", files: [fc("crates/billing/src/http.rs", "modify", "@@ -40,3 +40,9 @@\n     .route(\"/v1/billing/invoices\", get(list))\n+    .route(\"/v1/billing/invoices.csv\", get(export_csv))\n")], ms: 900 } },
    { todos: [{ text: "Add the route", status: "completed" }, { text: "Add the button", status: "in_progress" }, { text: "Test it", status: "pending" }] },
    { tool: { name: "apply_patch", kind: "edit", title: "apps/dashboard/src/components/billing/invoices.tsx", files: [fc("apps/dashboard/src/components/billing/invoices.tsx", "modify", "@@ -12,2 +12,3 @@\n       <h2>Invoices</h2>\n+      <a href={csvUrl}>Export CSV</a>\n")], ms: 800 } },
    { tool: { name: "shell", kind: "command", title: "cargo test -p billing invoices_csv", output: "running 3 tests\ntest invoices_csv_empty_range ... ok\ntest invoices_csv_one ... ok\ntest invoices_csv_streams_10k ... ok\n\ntest result: ok. 3 passed; 0 failed\n", exit: 0, ms: 1800 } },
    { todos: [{ text: "Add the route", status: "completed" }, { text: "Add the button", status: "completed" }, { text: "Test it", status: "completed" }] },
    { say: `Done: ${title.toLowerCase()}. The route streams rows, the button sits beside the invoice list, and three tests cover it.` },
  ];
}

/** In plan mode a follow-up refines the plan (T3's "Refine"): a new plan, still nothing changed. */
function refineScript(note: string): Step[] {
  return [
    { think: `Revising the plan: "${note.slice(0, 80)}".` },
    { plan: `${BILLING_PLAN.replace("\n\nNothing changes until you say so.", "")}\n5. ${note.trim().replace(/\.$/, "")}.\n\nNothing changes until you say so.` },
    { say: "Updated the plan." },
  ];
}

const nextScript: Step[] = [
  { say: "Upgrading Next.js. One decision first." },
  {
    questions: [
      {
        id: "scope",
        header: "Scope",
        question: "How far should the upgrade go?",
        options: [
          { label: "Patch only", description: "16.3.2 → 16.3.9, no code changes" },
          { label: "Minor", description: "16.4.1, adopt the new proxy API" },
        ],
        multi: false,
      },
      {
        id: "checks",
        header: "Checks",
        question: "What should I run afterwards?",
        options: [
          { label: "Typecheck", description: null },
          { label: "Unit tests", description: null },
          { label: "Playwright", description: null },
        ],
        multi: true,
      },
    ],
  },
  { tool: { name: "Bash", kind: "command", title: "pnpm up next@16.4.1", output: "Packages: +2 -2\nDone in 3.1s\n", exit: 0, ms: 1400 } },
  { tool: { name: "Edit", kind: "edit", title: "apps/web/package.json", files: [fc("apps/web/package.json", "modify", DIFF_NEXT)], ms: 600 } },
  { say: "Upgraded to Next 16.4.1; typecheck and unit tests pass." },
];

/** Work the demo starts by itself when it's quiet, so the canvas keeps rolling. */
const autoRuns: { prompt: string; steps: Step[] }[] = [
  {
    prompt: "Add a test for the empty-repo case in `roll code status`",
    steps: [
      { tool: { name: "Read", kind: "read", title: "crates/roll-cli/tests/code.rs", ms: 700 } },
      { tool: { name: "Edit", kind: "edit", title: "crates/roll-cli/tests/code.rs", files: [fc("crates/roll-cli/tests/code.rs", "modify", "@@ -12,0 +13,5 @@\n+#[test]\n+fn status_of_an_empty_repo() {\n+    let out = roll([\"code\", \"status\", \"--json\"]);\n+    assert_eq!(out[\"head\"], serde_json::Value::Null);\n+}\n")], ms: 900 } },
      {
        ask: {
          action: "command",
          title: "Run `cargo test -p roll-cli code`",
          command: "cargo test -p roll-cli code",
          reason: "Run the new test",
          decisions: ["accept", "accept_for_session", "decline", "cancel"],
        },
      },
      { tool: { name: "Bash", kind: "command", title: "cargo test -p roll-cli code", output: "running 10 tests\ntest status_of_an_empty_repo ... ok\n\ntest result: ok. 10 passed\n", exit: 0 } },
      { say: "Added `status_of_an_empty_repo`; it passes." },
    ],
  },
  {
    prompt: "Tidy the README's quick start",
    steps: [
      { think: "Shorter steps, one command each." },
      { tool: { name: "Edit", kind: "edit", title: "README.md", files: [fc("README.md", "modify", "@@ -3,1 +3,1 @@\n-Run the following commands in order to get started:\n+Get started:\n")], ms: 800 } },
      { say: "The quick start is three commands now." },
    ],
  },
];

const followUps: Record<string, string[]> = {
  default: [
    "Done. I kept the change small and added a test for it.",
    "Looked into it: the behaviour comes from the retry loop in `lander.rs`. I left a note there and didn't change anything else.",
  ],
};

// ── the simulation ──

interface Sim {
  thread: ThreadId;
  run: string;
  stopped: boolean;
  answer?: (r: RequestResponse) => void;
  /** A `/compact` run: steering it queues instead (T3). */
  compacting?: boolean;
}

const now = () => Date.now();
let seq = 0;
const id = (prefix: string) => `${prefix}demo${(++seq).toString(36).padStart(6, "0")}`;


/** A delegated task's result waiting to wake its orchestrator. */
interface Wake {
  text: string;
  task: NodeId;
}
/** `?demo=fleet`'s sandboxes. */
const FLEET_NAMES = ["api-build", "api-tests", "bench-1", "bench-2", "bot-rollie-8mzg74", "ci-linux", "ci-musl", "docs-preview", "e2e-chrome", "e2e-webkit", "fuzz-parser", "image-build", "lint", "load-test", "migrations", "nightly", "pg-upgrade", "release", "repro-3121", "search-index", "staging-seed", "wasm-build"];

export class DemoOwner implements AgentsTransport {
  private cursor = 0;
  private machines = new Map<MachineId, Machine>();
  private records = new Map<string, Mirrored>();
  private log: StreamEvent[] = [];
  private subs = new Set<{ threads: Set<string>; on: (ev: StreamEvent, id: number | null) => void }>();
  private sims = new Map<ThreadId, Sim>();
  /** Worktrees with local changes: cleanup keeps them. */
  private dirtyWorktrees = new Set<ThreadId>();
  /** Delegated threads still working: the orchestrator they report to and its task node. */
  private tasks = new Map<ThreadId, { parent: ThreadId; node: Node; title: string }>();
  /** Results waiting for a busy orchestrator's turn to end (the daemon's queued wake). */
  private wakes = new Map<ThreadId, Wake[]>();
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private started = false;
  /** The demo's canvas arrangement: kept for as long as the page is open. */
  private canvas = memoryCanvas();
  /** The demo owner's agents settings, the same. */
  private settings = memorySettings();
  /** The demo owner's endpoint profiles (never a key), the same. */
  private endpoints = memoryEndpoints([
    { ...DEMO_CLIPROXY, providers: ["claude", "codex", "acp:gemini"], sandbox_default: true, updated_at: Date.now() - 86_400_000 },
    // No machine uses it yet: the canvas offers it (a key asked for on connecting).
    { id: "openrouter", name: "OpenRouter", kind: "openai", base_url: "https://openrouter.ai/api/v1", providers: ["codex"], updated_at: Date.now() - 172_800_000 },
  ]);
  private noEndpoints = memoryEndpoints([]);
  /** The demo owner's Slack, Discord and GitHub, the same. */
  private integrations = demoIntegrations();
  /** The demo owner's Linear workspace (connected). */
  private linear = memoryLinear(demoLinear(), DEMO_TEAMS);
  /** What the demo's pickers list (`lookup-demo.ts`). */
  private lookup = demoLookup();
  /** Every provider each demo machine has, on or off (its info lists the ones on). */
  private allProviders = new Map<MachineId, ProviderInfo[]>();
  /** The machines on the org's pool, and what each sends through it (their `roll-pool` endpoint). */
  private poolMachines = new Map<MachineId, ProviderId[]>();
  /** The demo's model gateway on ai-server (`agents-gateway-demo.ts`): the host's commands and the plan routes. */
  private gateway = new DemoGateway({
    machines: () => (this.start(), this.machines),
    setInfo: (mid, info, emit = true) => {
      const m = this.machines.get(mid);
      if (!m?.info?.settings) return;
      const { gateway: _g, ...settings } = m.info.settings;
      const next = { ...m, info: { ...m.info, settings: info ? { ...settings, gateway: info } : settings } };
      this.machines.set(mid, next);
      if (emit) this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
    },
    command: (machine, c) => this.command(machine, `gw_${Date.now()}`, c),
    work: () =>
      [...this.records.values()]
        .filter((r) => r.entity.kind === "thread")
        .map((r) => ({ machine: r.machine, project: (r.entity as unknown as Thread).project, thread: (r.entity as unknown as Thread).id })),
    after: (ms, fn) => this.after(ms, fn),
  });
  /** The demo's automations and their runs (`automations-demo.ts`): runs start threads here. */
  private automations = new DemoAutomations({
    emit: (ev) => this.emit(ev),
    next: () => ++this.cursor,
    machines: () => (this.start(), [...this.machines.values()]),
    projects: () =>
      [...this.records.values()]
        .filter((r) => r.entity.kind === "project")
        .map((r) => {
          const p = r.entity as unknown as Project;
          return { id: p.id, name: p.name, machine: r.machine, repo: p.repo ? `${p.repo.owner}/${p.repo.repo}` : null };
        }),
    command: (machine, c) => this.command(machine, `auto_${Date.now()}`, c),
    threadStatus: (tid) => this.get<Thread>("thread", tid)?.status,
    after: (ms, fn) => this.after(ms, fn),
    empty: () => this.empty,
  });
  /**
   * `speed` scales every delay (tests run the demo fast); `keepAlive` starts new work whenever
   * the canvas goes quiet; `empty` starts with no machines (`?demo=empty`: the empty canvas);
   * `busy` gives one project many threads (`?demo=busy`); `many` adds that many threads across
   * the projects (`?demo=1000`: the list and the board at scale).
   */
  constructor(
    private speed = 1,
    private keepAlive = true,
    private empty = false,
    /** `?demo=busy`: one project (web) with 30 more threads, to see the canvas at scale. */
    private busy = false,
    private many = 0,
    /** Nothing steps: no runs start (the canvas checker's frozen data, `&still`). */
    private still = false,
    /** `?demo=fleet`: many more sandboxes on the gateway, most with nothing on them, some with a terminal. */
    private fleet = false,
    /** `?demo=fleet&agents`: with agents working on all of them. */
    private fleetAgents = false,
    /** `&machines=100`: how many sandboxes. */
    fleetSize = FLEET_NAMES.length,
    /** `?demo=fleet&churn`: agents running commands on them all the time, and sandboxes that sleep, restart and are replaced. */
    private churning = false,
  ) {
    this.fleetNames = Array.from({ length: fleetSize }, (_, i) => FLEET_NAMES[i % FLEET_NAMES.length]! + (i < FLEET_NAMES.length ? "" : `-${Math.floor(i / FLEET_NAMES.length) + 1}`));
  }
  private fleetNames: string[];

  // ── records ──

  private get<T>(kind: Entity["kind"], rid: string): T | undefined {
    const m = this.records.get(`${kind}:${rid}`);
    return m ? (m.entity as unknown as T) : undefined;
  }

  private emit(ev: StreamEvent) {
    if (ev.type !== "delta" && ev.type !== "usage") {
      this.log.push(ev);
      if (this.log.length > 4000) this.log.splice(0, 1000);
    }
    for (const s of this.subs) if (this.visible(ev, s.threads)) s.on(ev, "cursor" in ev ? ev.cursor : null);
  }

  private visible(ev: StreamEvent, threads: Set<string>) {
    if (ev.type === "delta") return ev.delta.type === "terminal" || threads.has(ev.delta.thread);
    if (ev.type !== "entity") return true;
    const e = ev.entity;
    if (e.kind === "node" || e.kind === "checkpoint") return threads.has(e.thread);
    return true;
  }

  private put<K extends Exclude<Entity["kind"], "removed">>(kind: K, value: Extract<Entity, { kind: K }> extends infer E ? Omit<E, "kind"> : never, machine: MachineId) {
    const entity = { kind, ...value } as unknown as Entity;
    const m: Mirrored = { cursor: ++this.cursor, machine, entity };
    this.records.set(`${kind}:${entity.id}`, m);
    this.emit({ type: "entity", ...m });
  }

  private remove(kind: Exclude<Entity["kind"], "removed">, rid: string, thread: ThreadId | null) {
    const m = this.records.get(`${kind}:${rid}`);
    if (!m) return;
    this.records.delete(`${kind}:${rid}`);
    this.emit({ type: "entity", cursor: ++this.cursor, machine: m.machine, entity: { kind: "removed", entity: kind, id: rid, thread } });
  }

  private machineOf(thread: ThreadId): MachineId {
    return this.records.get(`thread:${thread}`)?.machine ?? MBP;
  }

  private thread(tid: ThreadId) {
    return this.get<Thread>("thread", tid);
  }

  private patchThread(tid: ThreadId, patch: Partial<Thread>) {
    const t = this.thread(tid);
    if (!t) return;
    const { kind: _k, ...rest } = t as Thread & { kind?: string };
    const next: Thread = { ...rest, ...patch, updated_at: now() };
    // A request or a failure ends a snooze early, as the daemon does.
    if (next.inbox.snooze && ((patch.pending_requests ?? 0) > 0 || patch.status === "error")) next.inbox = { ...next.inbox, snooze: null, woke_at: now() };
    this.put("thread", next, this.machineOf(tid));
  }

  /** The inbox changed. `touch: false` keeps `updated_at` (opening a conversation isn't activity). */
  private patchInbox(tid: ThreadId, patch: Partial<Thread["inbox"]>, touch = true) {
    const t = this.thread(tid);
    if (!t) return;
    const { kind: _k, ...rest } = t as Thread & { kind?: string };
    this.put("thread", { ...rest, inbox: { ...t.inbox, ...patch }, updated_at: touch ? now() : t.updated_at }, this.machineOf(tid));
  }

  /** What keeps a thread in the inbox whatever the user wants (the daemon's checks). */
  private parkable(t: Thread, what: string, running: boolean): Reply | null {
    const no = (why: string): Reply => ({ type: "error", code: "conflict", message: `the thread ${why} before ${what}` });
    if (t.archived_at) return no("is archived: unarchive it");
    if (t.pending_requests > 0) return no("is waiting on an approval or question: answer it");
    if (t.queued.length) return no("has a queued message: send it or remove it from the queue");
    if (running && t.status !== "idle" && t.status !== "error") return no("is still running: stop it");
    return null;
  }

  /** Wake a snooze when its time comes (the daemon's sweep). */
  private wakeAt(tid: ThreadId, until: number) {
    const ms = until - now();
    if (ms > 2 ** 31 - 1) return;
    this.after(Math.max(0, ms), () => {
      if (this.thread(tid)?.inbox.snooze?.until === until) this.patchInbox(tid, { snooze: null, woke_at: until });
    });
  }

  /** Auto-pull's rules, pretended: a dirty checkout is skipped, a clean one comes up to date. */
  private demoPull(pid: string, machine: MachineId): PullResult | null {
    const p = this.get<Project>("project", pid);
    if (!p) return null;
    const branch = p.git?.branch ?? "main";
    const outcome: PullOutcome = p.git?.dirty
      ? { status: "skipped", reason: "local_changes", message: "the checkout has uncommitted changes" }
      : p.pull?.outcome.status === "pulled" || p.pull?.outcome.status === "up_to_date"
        ? { status: "up_to_date", branch }
        : { status: "pulled", branch, from: p.git?.head ?? "f35f34cf", to: "9fceb02d", commits: 2 };
    const pull = { at: now(), outcome };
    const { kind: _k, ...rest } = p as Project & { kind?: string };
    const git = p.git && outcome.status === "pulled" ? { ...p.git, head: outcome.to } : p.git;
    this.put("project", { ...rest, git, pull, updated_at: now() }, machine);
    return pull;
  }

  private patchRun(rid: string, patch: Partial<Run>) {
    const r = this.get<Run & { kind: string }>("run", rid);
    if (!r) return;
    const { kind: _k, ...rest } = r;
    this.put("run", { ...rest, ...patch }, this.machineOf(r.thread));
  }

  private putNode(n: Node) {
    this.put("node", n, this.machineOf(n.thread));
  }

  // ── transport ──

  async state(threads: readonly ThreadId[]): Promise<State> {
    this.start();
    const want = new Set(threads);
    const entities = [...this.records.values()].filter((m) => {
      const e = m.entity;
      return !(e.kind === "node" || e.kind === "checkpoint") || want.has(e.thread);
    });
    return { cursor: this.cursor, machines: [...this.machines.values()], entities: entities.sort((a, b) => a.cursor - b.cursor) };
  }

  stream(threads: readonly ThreadId[], after: () => number, on: (ev: StreamEvent, id: number | null) => void, onOpen: (open: boolean) => void) {
    this.start();
    const sub = { threads: new Set(threads), on };
    const from = after();
    for (const ev of this.log) if ("cursor" in ev && ev.cursor > from && this.visible(ev, sub.threads)) on(ev, ev.cursor);
    this.subs.add(sub);
    const t = setTimeout(() => onOpen(true), 0);
    return () => {
      clearTimeout(t);
      this.subs.delete(sub);
    };
  }

  async command(machine: MachineId, _id: string, command: Command): Promise<Reply> {
    await this.sleep(120);
    // Like the relay: a command to an asleep (or stopped) sandbox wakes it and waits for it.
    const m = this.machines.get(machine);
    if (m && !m.online && reachable(m)) await this.wake(machine);
    if (!this.machines.get(machine)?.online) return { type: "error", code: "machine_offline", message: "the machine isn't connected" };
    if (isGateway(command)) return this.gateway.handle(machine, command);
    // A download and an unpack, or a package install: long enough to see "Installing…".
    if (command.type === "registry.install") await this.sleep(1600);
    try {
      return this.handle(machine, command);
    } catch (e) {
      return { type: "error", code: "invalid", message: e instanceof Error ? e.message : String(e) };
    }
  }

  /** Start an asleep sandbox (`starting` on the stream) and wait until it's connected again. */
  private async wake(machine: MachineId) {
    const s = [...this.sandboxes.values()].find((x) => x.machine === machine);
    if (!s || s.desired === "deleted") return;
    this.lastBusy.set(machine, now());
    if (s.status === "stopped") {
      this.setSandbox(s.id, { status: "starting", desired: "running", stopped_reason: null, last_active_at: now() });
      this.after(2500, () => this.setSandbox(s.id, { status: "running" }, { online: true, last_seen: now() }));
    }
    for (let i = 0; i < 40 && !this.machines.get(machine)?.online; i++) await this.sleep(150);
  }

  /** Sandboxes nothing runs on go to sleep, like the relay's reconciler does after `ROLL_SANDBOX_IDLE_STOP`. */
  private nap() {
    this.after(2000, () => {
      const t = now();
      for (const s of this.sandboxes.values()) {
        if (s.status !== "running" || s.desired !== "running" || !this.machines.get(s.machine)?.online) continue;
        const busy = [...this.records.values()].some((r) => r.machine === s.machine && r.entity.kind === "thread" && (r.entity.status === "starting" || r.entity.status === "running"));
        const since = this.lastBusy.get(s.machine);
        if (busy || since === undefined) this.lastBusy.set(s.machine, t);
        else if (t - since >= DEMO_IDLE_MS * this.speed) this.setSandbox(s.id, { status: "stopped", desired: "asleep", stopped_reason: "idle", last_active_at: since }, { online: false, last_seen: t });
      }
      this.nap();
    });
  }

  /** Stop every timer (tests, and leaving the page). */
  dispose() {
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
    for (const s of this.sims.values()) s.stopped = true;
  }

  private sleep(ms: number) {
    return new Promise<void>((resolve) => {
      const t = setTimeout(() => {
        this.timers.delete(t);
        resolve();
      }, ms * this.speed);
      this.timers.add(t);
    });
  }

  // ── services: sandboxes, repos, work items (what `agents-services.ts` asks the API for) ──

  private sandboxes = new Map<string, Sandbox>();
  /** When each sandbox machine last had a thread starting or running (it sleeps a while after). */
  private lastBusy = new Map<MachineId, number>();

  private sandboxMachine(s: Sandbox, patch: Partial<Machine>) {
    const m = this.machines.get(s.machine);
    if (!m) return;
    const sandbox: SandboxInfo = { ...(m.sandbox?.local && { local: true }), size: s.size.name, tier: s.size.tier, status: s.status, ...(s.hourly && { hourly: s.hourly }), ...(s.disk_max_gb && { disk: { gb: s.size.disk_gb, max_gb: s.disk_max_gb } }) };
    if (s.status === "stopped") sandbox.stopped_reason = s.desired === "stopped" ? "owner" : "idle";
    const next: Machine = { ...m, ...patch, sandbox };
    this.machines.set(m.id, next);
    this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
  }

  private setSandbox(sid: string, patch: Partial<Sandbox>, machine: Partial<Machine> = {}) {
    const s = this.sandboxes.get(sid);
    if (!s) return undefined;
    const next = { ...s, ...patch, updated_at: now() };
    this.sandboxes.set(sid, next);
    this.sandboxMachine(next, machine);
    return next;
  }

  /** The demo's answers to `AgentsServices`, in memory like everything else here. */
  services(): AgentsServices {
    const owner = this;
    const sandbox = (sid: string) => {
      const s = owner.sandboxes.get(sid);
      if (!s) throw new ApiError("no such sandbox", 404, null);
      return s;
    };
    return {
      automations: owner.automations.api(),
      sandboxes: {
        async list() {
          owner.start();
          return { sandboxes: [...owner.sandboxes.values()].filter((s) => s.desired !== "deleted"), sizes: DEMO_SIZES, max: 5, unlimited: false, asleep_free_gb: 40, enabled: true, local: false, copies: true };
        },
        async create(_o, req = {}) {
          owner.start();
          if ([...owner.sandboxes.values()].filter((s) => s.desired !== "deleted").length >= 5) throw new ApiError("at the limit of 5 sandboxes", 422, null);
          const { hourly, ...size } = DEMO_SIZES.find((z) => z.name === (req.copy_of ? sandbox(req.copy_of).size.name : req.size)) ?? DEMO_SIZES[0];
          const sid = id("sbx_");
          const mid = id("mch_");
          const name = req.name?.trim() || `sandbox-${owner.sandboxes.size + 1}`;
          const s: Sandbox = { id: sid, name, machine: mid, size, hourly, status: "creating", desired: "running", stopped_reason: null, error: null, created_at: now(), updated_at: now(), last_active_at: now(), project: null, account: "usr_demo", update_available: false, image_pending: false, image_failed: false, plan_limit: null, copy_of: req.copy_of ?? null };
          owner.sandboxes.set(sid, s);
          const t = req.temporary;
          owner.machines.set(mid, {
            id: mid,
            name,
            online: false,
            info: null,
            sandbox: null,
            appearance: { color: req.color, role: req.role, tags: req.tags },
            ...(t && { temporary: { lifetime: t, expires_at: lifetimeEnds(t, now()) } }),
            created_at: now(),
            last_seen: null,
          });
          owner.sandboxMachine(s, {});
          const keys = new Set(Object.keys(req.env ?? {}));
          // It boots for a few seconds, then connects like any machine (and, with the gateway's
          // `new_sandboxes` on, joins it as the relay does on its hello).
          owner.after(4500, () => {
            owner.setSandbox(
              sid,
              { status: "running" },
              {
                online: true,
                last_seen: now(),
                info: {
                  hostname: name,
                  os: "linux",
                  arch: "x86_64",
                  version: "0.1.0",
                  home: "/home/roll",
                  seal_key: DEMO_SEAL_KEY,
                  ...owner.catalog(mid, "/home/roll", [claude(keys.has("ANTHROPIC_API_KEY") ? "ready" : "missing"), codex(keys.has("OPENAI_API_KEY") ? "ready" : "missing")]),
                },
              },
            );
            void owner.gateway.joinNew(mid).catch(() => {});
          });
          return { sandbox: s, machine: owner.machines.get(mid)! };
        },
        async start(_o, sid) {
          sandbox(sid);
          owner.lastBusy.set(sandbox(sid).machine, now());
          owner.after(1500, () => owner.setSandbox(sid, {}, { online: true, last_seen: now() }));
          return owner.setSandbox(sid, { status: "running", desired: "running", stopped_reason: null, last_active_at: now() })!;
        },
        async update(_o, sid) {
          sandbox(sid);
          return owner.setSandbox(sid, { update_available: false, image_pending: false, image_failed: false })!;
        },
        async disk(_o, sid, to) {
          const s = sandbox(sid);
          const disk_gb = to.gb ?? s.size.disk_gb;
          return owner.setSandbox(sid, { size: { ...s.size, disk_gb }, disk_max_gb: Math.max(to.max_gb ?? s.disk_max_gb ?? disk_gb, disk_gb) })!;
        },
        async sharePort(_o, sid, port, to) {
          const m = owner.machines.get(sandbox(sid).machine)!;
          const ports = (m.sandbox?.public_ports ?? []).filter((p) => p !== port);
          return owner.setSandbox(sid, {}, { sandbox: { ...m.sandbox!, public_ports: to ? [...ports, port] : ports } })!;
        },
        async stop(_o, sid) {
          sandbox(sid);
          return owner.setSandbox(sid, { status: "stopped", desired: "stopped", stopped_reason: "owner" }, { online: false, last_seen: now() })!;
        },
        async remove(_o, sid) {
          const s = sandbox(sid);
          owner.setSandbox(sid, { status: "deleting", desired: "deleted" }, { online: false });
          owner.after(1500, () => {
            owner.machines.delete(s.machine);
            owner.emit({ type: "machine_removed", cursor: ++owner.cursor, machine: s.machine });
          });
          return owner.sandboxes.get(sid)!;
        },
        async usage(_o, month) {
          const rows: SandboxUsageRow[] = [...owner.sandboxes.values()].map((s) => {
            const hours = s.status === "running" ? Math.max(0.01, (now() - s.created_at) / 3_600_000) : 0;
            const rate = s.hourly?.running ?? { price_usd: 0 };
            return {
              sandbox: s.id,
              name: s.name,
              size: s.size.name,
              running_ms: Math.round(hours * 3_600_000),
              running_hours: hours,
              stopped_ms: 0,
              stopped_hours: 0,
              price_usd: hours * rate.price_usd,
            };
          });
          const sum = (f: (r: SandboxUsageRow) => number) => rows.reduce((a, r) => a + f(r), 0);
          return {
            owner: "demo",
            month: month ?? new Date().toISOString().slice(0, 7),
            sandboxes: rows,
            totals: {
              running_ms: sum((r) => r.running_ms),
              running_hours: sum((r) => r.running_hours),
              stopped_ms: 0,
              stopped_hours: 0,
              price_usd: sum((r) => r.price_usd),
            },
          };
        },
      },
      async repos() {
        return DEMO_REPOS;
      },
      async repoGroups() {
        return [{ owner: "acme", org: false, repos: DEMO_REPOS }, ...DEMO_ORG_REPOS];
      },
      async projects() {
        return DEMO_PROJECTS;
      },
      async createProject(_o, machine, req) {
        await owner.sleep(600);
        const home = owner.machines.get(machine)?.info?.home ?? "/home/roll";
        return owner.command(machine, req.id, { type: "project.add", path: req.path || `${home}/roll/acme/${req.repo.name}`, name: req.name, clone: { owner: "acme", repo: req.repo.name } });
      },
      async takeWork(_o, thread, req) {
        if (!owner.thread(thread)) throw new ApiError("no such thread", 404, null);
        const given = "work" in req ? req.work : null;
        const repo = given?.includes("#") ? given.split("#")[0] : "repo" in req ? req.repo : "acme/roll";
        const number = given?.includes("#") ? Number(given.split("#")[1]) : 60 + (seq % 20);
        const item = { id: `wi_demo${number}`, repo, number, title: given ? "Make `roll agent status` show sandboxes" : "Speed up the lander's conflict check" };
        owner.patchThread(thread, { work: item });
        return item;
      },
      async releaseWork(_o, thread) {
        owner.patchThread(thread, { work: null });
      },
      machines: {
        async rename(_o, mid, name) {
          const m = owner.machines.get(mid);
          if (!m) throw new ApiError("no such machine", 404, null);
          const next = { ...m, name: name.trim() || m.name };
          owner.machines.set(mid, next);
          owner.emit({ type: "machine", cursor: ++owner.cursor, machine: next });
          return next;
        },
        async style(_o, mid, style) {
          const m = owner.machines.get(mid);
          if (!m) throw new ApiError("no such machine", 404, null);
          const appearance = { ...m.appearance };
          if (style.color !== undefined) appearance.color = style.color ?? undefined;
          if (style.kind !== undefined) appearance.kind = style.kind ?? undefined;
          if (style.role !== undefined) appearance.role = style.role ?? undefined;
          if (style.tags !== undefined) appearance.tags = style.tags;
          const next: Machine = { ...m, appearance };
          // As the relay keeps a lifetime: idle hours count from now (the demo's last use).
          if (style.temporary !== undefined) next.temporary = style.temporary ? { lifetime: style.temporary, expires_at: lifetimeEnds(style.temporary, now()) } : undefined;
          owner.machines.set(mid, next);
          owner.emit({ type: "machine", cursor: ++owner.cursor, machine: next });
          return next;
        },
        async remove(_o, mid) {
          if (!owner.machines.delete(mid)) throw new ApiError("no such machine", 404, null);
          owner.emit({ type: "machine_removed", cursor: ++owner.cursor, machine: mid });
        },
        async installCode() {
          owner.start();
          const mid = id("mch_");
          // As if someone ran the command: the computer connects a few seconds later.
          owner.after(6000, () => {
            const name = "ada-mbp";
            const m: Machine = {
              id: mid,
              name,
              online: true,
              sandbox: null,
              appearance: {},
              created_at: now(),
              last_seen: now(),
              info: { hostname: `${name}.local`, os: "macos", arch: "aarch64", version: "0.1.0", home: "/Users/ada", seal_key: DEMO_SEAL_KEY, ...owner.catalog(mid, "/Users/ada", [claude("ready"), codex("ready")]) },
            };
            owner.machines.set(mid, m);
            owner.emit({ type: "machine", cursor: ++owner.cursor, machine: m });
          });
          return { code: `rli_${"demo".padEnd(32, "0")}`, machine: mid, expires_at: now() + 900_000 };
        },
      },
      canvas: owner.canvas,
      settings: owner.settings,
      integrations: owner.integrations,
      linear: owner.linear,
      lookup: owner.lookup,
      // A first-run owner (`?demo=empty`) has no profiles yet: its first sandbox needs model access.
      endpoints: owner.empty ? owner.noEndpoints : owner.endpoints,
      gateway: owner.gateway.api(),
      // The org's pool on a sandbox, for its bots and its machines: build-box and ai-sandbox are on it.
      pool: {
        get: async () => {
          if (owner.empty) return null;
          owner.start();
          const machines = [...owner.poolMachines].map(([machine, providers]) => ({ machine, providers, error: null }));
          return { state: "ready", host: { kind: "sandbox", id: POOLBOX, label: "pool" }, pool_for: "bots_and_members", accounts: [{ provider: "claude" }, { provider: "claude" }, { provider: "codex" }], machines };
        },
        join: async (_o, { machine, providers }) => {
          const m = owner.machines.get(machine);
          if (!m?.info?.settings) throw new ApiError("no such machine", 404, null);
          if (machine === POOLBOX) throw new ApiError("pool hosts the pool: its own bots reach it there.", 400, null);
          const ps = (providers ?? ["claude", "codex"]) as ProviderId[];
          owner.poolMachines.set(machine, ps);
          // As the relay does it: the port first, then the endpoint a moment later.
          owner.after(600, () => owner.layEndpoints(machine, setEndpoint(owner.machines.get(machine)?.info?.settings?.endpoints ?? [], poolEndpoint(ps, now()))));
        },
        leave: async (_o, machine) => {
          owner.poolMachines.delete(machine);
          owner.after(400, () => owner.layEndpoints(machine, (owner.machines.get(machine)?.info?.settings?.endpoints ?? []).filter((e) => e.id !== POOL_ENDPOINT)));
        },
        ownerKind: async () => "org",
        onNewSandbox: async () => {
          throw new Error("The demo has its pool already: it's on the sandbox called pool.");
        },
      },
    };
  }

  /** A demo machine's providers and settings (none set yet), keeping the full list for `machine.configure`. */
  private catalog(mid: MachineId, home: string, all: ProviderInfo[], fileEnv?: Record<string, string[]>) {
    this.allProviders.set(mid, all);
    return { ...demoConfig(home, all, {}, fileEnv), file_attachments: true, features: [USAGE_FEATURE, DISK_FEATURE] };
  }

  // ── seed ──

  private start() {
    if (this.started) return;
    this.started = true;
    if (this.empty) return;
    const t0 = now() - 3_600_000;
    this.machines.set(MBP, {
      id: MBP,
      name: "ada-mbp",
      online: true,
      info: { hostname: "ada-mbp", os: "macos", arch: "aarch64", version: "0.1.0", home: "/Users/ada", seal_key: DEMO_SEAL_KEY, ...this.catalog(MBP, "/Users/ada", [claude(), codex(), opencode, pi, antigravity, gemini, grok], { claude: ["ANTHROPIC_API_KEY"] }) },
      sandbox: null,
      // Picked in its settings (the rest of the demo shows colours made from the record).
      appearance: { color: "slate", role: "development", tags: ["laptop"] },
      created_at: t0,
      last_seen: now(),
    });
    // Gemini CLI on ada-mbp goes through the owner's CLIProxyAPI ("Endpoints").
    this.layEndpoints(MBP, [{ ...DEMO_CLIPROXY, key: "sealed", models: demoModels("cliproxy"), checked_at: t0 }], false);
    this.machines.set(BOX, {
      id: BOX,
      name: "build-box",
      online: true,
      info: { hostname: "build-box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", seal_key: DEMO_SEAL_KEY, ...this.catalog(BOX, "/home/roll", [codex(), claude("missing"), muse]) },
      sandbox: { size: "standard", tier: "shared", status: "running", hourly: DEMO_SIZES[0].hourly },
      appearance: { role: "checks", color: "violet" },
      // A temporary one: the card's quiet countdown and Keep.
      temporary: { lifetime: { idle_hours: 24 }, expires_at: t0 + 5 * 3_600_000 },
      created_at: t0,
      last_seen: now(),
    });
    this.sandboxes.set("sbx_demo_box", {
      id: "sbx_demo_box",
      name: "build-box",
      machine: BOX,
      size: DEMO_SIZES[0],
      hourly: DEMO_SIZES[0].hourly,
      status: "running",
      desired: "running",
      stopped_reason: null,
      error: null,
      created_at: t0 - 6 * 86_400_000,
      updated_at: t0,
      last_active_at: t0,
      project: null,
      account: null,
      update_available: false,
      image_pending: false,
      image_failed: false,
      plan_limit: null,
    });
    // An always-on server that runs the model gateway; the laptop's Claude Code and Codex and the
    // sandbox's Codex send their requests through it (docs/code/gateway.md).
    this.machines.set(SRV, {
      id: SRV,
      name: "ai-server",
      online: true,
      info: { hostname: "ai-server", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/ada", seal_key: DEMO_SEAL_KEY, ...this.catalog(SRV, "/home/ada", [claude(), codex()]) },
      sandbox: null,
      appearance: { color: "teal", kind: "server", role: "management", tags: ["eu"] },
      created_at: t0,
      last_seen: now(),
    });
    // `&old-gateway`: the gateway's computer is a sandbox made before sign-ins (`=machine`: the person's own).
    if (oldHost() && new URLSearchParams(location.search).get("old-gateway") !== "machine") {
      this.machines.set(SRV, { ...this.machines.get(SRV)!, sandbox: { size: "standard", tier: "shared", status: "running", hourly: DEMO_SIZES[0].hourly } });
      this.sandboxes.set("sbx_demo_srv", { ...this.sandboxes.get("sbx_demo_box")!, id: "sbx_demo_srv", name: "ai-server", machine: SRV, created_at: t0 - 30 * 86_400_000 });
    }
    this.machines.set(DOCK, {
      id: DOCK,
      name: "ai-sandbox",
      online: true,
      info: { hostname: "ai-sandbox", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", seal_key: DEMO_SEAL_KEY, ...this.catalog(DOCK, "/home/roll", [claude("missing"), codex("missing")]) },
      sandbox: { local: true, size: "standard", tier: "shared", status: "running", hourly: FREE },
      appearance: {},
      created_at: t0,
      last_seen: now(),
    });
    this.sandboxes.set("sbx_demo_dock", {
      id: "sbx_demo_dock",
      name: "ai-sandbox",
      machine: DOCK,
      size: DEMO_SIZES[0],
      hourly: FREE,
      status: "running",
      desired: "running",
      stopped_reason: null,
      error: null,
      created_at: t0 - 86_400_000,
      updated_at: t0,
      last_active_at: t0,
      project: null,
      account: null,
      update_available: false,
      image_pending: false,
      image_failed: false,
      plan_limit: null,
    });
    // The org's pool, on a sandbox of its own (its image carries the proxy).
    this.machines.set(POOLBOX, {
      id: POOLBOX,
      name: "pool",
      online: true,
      info: { hostname: "pool", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", seal_key: DEMO_SEAL_KEY, pool: "v8.1.4", ...this.catalog(POOLBOX, "/home/roll", [claude("missing"), codex("missing")]) },
      sandbox: { size: "standard", tier: "shared", status: "running", hourly: DEMO_SIZES[0].hourly },
      appearance: {},
      created_at: t0,
      last_seen: now(),
    });
    this.sandboxes.set("sbx_demo_pool", {
      id: "sbx_demo_pool",
      name: "pool",
      machine: POOLBOX,
      size: DEMO_SIZES[0],
      hourly: DEMO_SIZES[0].hourly,
      status: "running",
      desired: "running",
      stopped_reason: null,
      error: null,
      created_at: t0 - 2 * 86_400_000,
      updated_at: t0,
      last_active_at: t0,
      project: null,
      account: null,
      update_available: false,
      image_pending: false,
      image_failed: false,
      plan_limit: null,
    });
    // Claude Code on build-box isn't signed in: it goes through the CLIProxyAPI too, and its Codex
    // through the org's pool.
    this.poolMachines.set(BOX, ["codex"]);
    this.poolMachines.set(DOCK, ["claude"]);
    this.layEndpoints(BOX, [{ ...DEMO_CLIPROXY, providers: ["claude"], key: "sealed", models: demoModels("cliproxy"), checked_at: t0 }, poolEndpoint(["codex"], t0)], false);
    const fleet = this.fleet ? this.seedFleet(t0) : [];
    this.gateway.seed(SRV, [{ machine: SRV }, { machine: MBP, providers: ["claude", "codex"] }, { machine: DOCK, providers: ["codex"] }, ...fleet.map((machine) => ({ machine }))]);
    for (const mid of [SRV, MBP, DOCK, ...fleet]) {
      const ep = this.gateway.endpointFor(mid);
      if (ep) this.layEndpoints(mid, setEndpoint(this.machines.get(mid)?.info?.settings?.endpoints ?? [], ep), false);
    }
    // ai-sandbox's Claude Code runs on the pool's accounts.
    this.layEndpoints(DOCK, setEndpoint(this.machines.get(DOCK)?.info?.settings?.endpoints ?? [], poolEndpoint(["claude"], t0)), false);
    this.cursor = 4;
    this.nap();

    const project = (pid: string, name: string, path: string, branch: string, dirty: boolean, repo: string | null, over: Partial<Project> = {}): Project => ({
      id: pid,
      name,
      path,
      repo: repo ? { owner: "acme", repo } : null,
      git: { branch, head: "f35f34cf", remote: repo ? `https://roll.sh/acme/${repo}.git` : null, dirty },
      settings: { ...NO_SETTINGS },
      pull: null,
      logo: null,
      created_at: t0,
      updated_at: t0,
      ...over,
    });
    this.put(
      "project",
      project("prj_demo_roll", "roll", "/Users/ada/roll", "main", true, "roll", {
        settings: {
          auto_pull: true,
          defaults: { provider: "claude", runtime_mode: "full_access", worktree: true },
          scripts: [
            { id: "setup", name: "Install", command: "pnpm install", icon: "configure", on_worktree: true },
            { id: "test", name: "Test", command: "cargo test -p roll-cli", icon: "test", on_worktree: false },
          ],
          auto_settle: DEFAULT_AUTO_SETTLE,
        },
        // What the daemon finds in the roll repo: its favicon (the Horizon on its tile).
        logo: { path: "public/favicon.svg", url: svgUrl(avatarSvg({ size: 64 })) },
        pull: {
          at: t0 - 6 * 60_000,
          outcome: { status: "skipped", reason: "local_changes", message: "the checkout has uncommitted changes" },
        },
      }),
      MBP,
    );
    this.put(
      "project",
      project("prj_demo_web", "web", "/Users/ada/web", "main", false, "web", {
        settings: { ...NO_SETTINGS, auto_pull: true },
        pull: { at: t0 - 14 * 60_000, outcome: { status: "pulled", branch: "main", from: "8ea39e4d", to: "f35f34cf", commits: 3 } },
      }),
      MBP,
    );
    this.put("project", project("prj_demo_infra", "infra", "/home/roll/infra", "main", false, "infra", { settings: { ...NO_SETTINGS, color: "teal", icon: { kind: "emoji", emoji: "🧰" } } }), BOX);
    // Projects with no thread yet: their cards launch the first agent.
    this.put("project", project("prj_demo_docs", "handbook", "/Users/ada/handbook", "main", false, "handbook"), MBP);
    this.put("project", project("prj_demo_design", "brand", "/Users/ada/brand", "main", false, null, { settings: { ...NO_SETTINGS, color: "violet" } }), MBP);
    this.put("project", project("prj_demo_dotfiles", "dotfiles", "/Users/ada/.dotfiles", "main", true, null), MBP);
    this.put("project", project("prj_demo_tf", "terraform", "/home/roll/terraform", "main", false, null, { settings: { ...NO_SETTINGS, icon: { kind: "emoji", emoji: "🌍" } } }), BOX);

    const base = (tid: string, pid: string, title: string, provider: string, model: string, over: Partial<Thread> = {}): Omit<Thread, never> => ({
      id: tid,
      project: pid,
      title,
      provider,
      model,
      effort: provider === "claude" ? "high" : "medium",
      options: {},
      runtime_mode: "full_access",
      interaction_mode: "default",
      cwd: `/Users/ada/${pid === "prj_demo_web" ? "web" : "roll"}`,
      worktree: null,
      status: "idle",
      lineage: null,
      orchestrator: false,
      active_run: null,
      queued: [],
      run_count: 0,
      pending_requests: 0,
      diff: null,
      plan_ready: false,
      activity: null,
      usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null },
      context: null,
      error: null,
      change: null,
      work: null,
      created_at: t0,
      updated_at: t0,
      archived_at: null,
      inbox: { ...EMPTY_INBOX },
      ...over,
    });

    // A finished thread with history, and a fork of it.
    const done = base("thr_demo_json", "prj_demo_roll", "Add --json to roll code status", "codex", "gpt-5.5-codex", {
      created_at: t0 + 1000,
      change: { repo: "acme/roll", number: 41, status: "ready", url: "/acme/roll/changes/41", detail: "All 3 checks passed" },
      work: { id: "wi_demo38", repo: "acme/roll", number: 38, title: "roll code status --json" },
      worktree: { path: "/Users/ada/.local/share/roll/agent/worktrees/prj_demo_roll/thr_demo_json", branch: "roll/add-json-to-status", base: "f35f34cf", removed_at: null },
    });
    this.put("thread", done, MBP);
    // `?demo=1000`: that many more threads, to see the surface at scale (statuses spread like a busy owner's).
    const places = [["prj_demo_roll", MBP], ["prj_demo_web", MBP], ["prj_demo_docs", MBP], ["prj_demo_infra", BOX]] as const;
    const verbs = ["Fix", "Add", "Refactor", "Document", "Speed up", "Test", "Migrate", "Remove"];
    const things = ["the billing webhook", "search ranking", "the avatar upload", "dark mode", "the rate limiter", "markdown preview", "API pagination", "the session timeout", "i18n strings", "the flaky e2e test"];
    for (let i = 0; i < this.many; i++) {
      const [pid, m] = places[i % places.length];
      const r = (i * 7919) % 100;
      const status = r < 4 ? "waiting" : r < 12 ? "running" : r < 16 ? "error" : "idle";
      this.put(
        "thread",
        base(`thr_many_${i}`, pid, `${verbs[i % verbs.length]} ${things[(i >> 3) % things.length]} (${i})`, i % 3 ? "claude" : "codex", i % 3 ? "claude-opus-5-5" : "gpt-5.5-codex", {
          status,
          pending_requests: status === "waiting" ? 1 : 0,
          error: status === "error" ? "The run failed" : null,
          queued: r === 20 ? [{ id: `msg_many_${i}`, text: "and then the docs", attachments: [], created_at: t0 } as unknown as Thread["queued"][number]] : [],
          activity: status === "running" ? "Reading the code" : null,
          usage: { input_tokens: 1000 + i * 37, output_tokens: 200 + i * 11, cached_tokens: 0, cost_usd: (i % 50) / 100 },
          change: r > 90 ? { repo: "acme/roll", number: 100 + i, status: r > 95 ? "ready" : "checking", url: "/acme/roll/changes/1", detail: null } : null,
          created_at: t0 - i * 60_000,
          updated_at: t0 - i * 60_000,
        }),
        m,
      );
    }
    // `&agents`: an agent (or three) working in a checkout on every sandbox.
    if (this.fleet && this.fleetAgents) {
      const work = ["Fix the billing webhook", "Speed up the image build", "Port the parser tests", "Chase the flaky queue test", "Bisect the slow query", "Upgrade the toolchain", "Write the migration guide", "Fuzz the decoder"];
      for (let i = 0; i < this.fleetNames.length; i++) {
        const mid = `mch_fleet_${i}`;
        const pid = `prj_fleet_${i}`;
        const repo = ["api", "web", "infra"][i % 3]!;
        this.put("project", project(pid, repo, `/home/roll/${repo}`, "main", false, repo), mid);
        for (let j = 0; j < (i % 5 === 0 ? 3 : 1); j++) {
          const r = (i * 3 + j) % 11;
          const status = !this.machines.get(mid)?.online ? "idle" : r === 0 ? "error" : r === 4 ? "idle" : "running";
          this.put("thread", base(`thr_fleet_${i}_${j}`, pid, work[(i + j) % work.length]!, j % 2 ? "codex" : "claude", j % 2 ? "gpt-5.5-codex" : "claude-opus-5-5", { status, error: status === "error" ? "The run failed" : null, activity: status === "running" ? "Running cargo test" : null, created_at: t0 + i * 1000 + j, updated_at: t0 + i * 1000 + j, cwd: `/home/roll/${repo}` }), mid);
        }
      }
    }
    this.completedRun("thr_demo_json", 1, "Add a --json flag to `roll code status`", "Added `--json` to `roll code status`: it prints the same fields as the table, pretty-printed. `roll-cli/tests/code.rs` covers both outputs.", [fc("crates/roll-cli/src/code/status.rs", "modify", DIFF_STATUS)], t0 + 2000);
    this.put(
      "thread",
      base("thr_demo_fork", "prj_demo_roll", "Try a compact table instead", "claude", "claude-sonnet-5", {
        created_at: t0 + 5000,
        lineage: { parent: "thr_demo_json", relation: "fork", root: "thr_demo_json", from_run: "run_demo_json1" },
      }),
      MBP,
    );

    // The busy ones.
    this.put("thread", base("thr_demo_flaky", "prj_demo_roll", "Fix the flaky queue test", "claude", "claude-opus-5-5", { created_at: t0 + 9000 }), MBP);
    this.put("thread", base("thr_demo_next", "prj_demo_web", "Upgrade to Next 16.4", "claude", "claude-opus-5-5", { created_at: t0 + 8000 }), MBP);
    this.put("thread", base("thr_demo_ci", "prj_demo_infra", "Move CI to roll checks", "codex", "gpt-5.5-codex", { created_at: t0 + 7000, interaction_mode: "plan", cwd: "/home/roll/infra" }), BOX);
    this.plannedRun(base("thr_demo_billing", "prj_demo_web", "Plan the CSV invoice export", "codex", "gpt-5.5-codex", { created_at: t0 + 6000, interaction_mode: "plan" }));
    this.put("thread", base("thr_demo_old", "prj_demo_web", "Spike: edge middleware", "codex", "gpt-5.5", { created_at: t0, archived_at: t0 + 100 }), MBP);

    // `?demo=busy`: one busy project, as an owner's canvas gets after a few weeks (the canvas folds
    // its quiet threads; its space groups them by status).
    if (this.busy) {
      const topics = ["Fix the login redirect", "Speed up the image grid", "Add dark mode to settings", "Port the pricing page", "Audit the cookie banner", "Translate the onboarding", "Retry failed webhooks", "Lazy-load the charts", "Tidy the 404 page", "Cache the blog index"];
      for (let i = 0; i < 30; i++) {
        const tid = `thr_demo_busy${i}`;
        const at = t0 - (i + 1) * 47 * 60_000;
        const title = `${topics[i % topics.length]}${i >= topics.length ? ` (${Math.floor(i / topics.length) + 1})` : ""}`;
        this.put("thread", base(tid, "prj_demo_web", title, i % 3 ? "claude" : "codex", i % 3 ? "claude-sonnet-5" : "gpt-5.5-codex", { created_at: at, updated_at: at, cwd: "/Users/ada/web", ...(i === 4 ? { status: "error" as const, error: "the dev server didn't start" } : {}) }), MBP);
        // Every third one finished a run nobody has opened yet (green).
        if (i % 3 === 0) {
          this.put("run", { id: `run_demo_busy${i}`, thread: tid, ordinal: 1, provider: "claude", model: "claude-sonnet-5", status: "completed", prompt: title, attachments: [], steers: [], requested_at: at, started_at: at, completed_at: at + 90_000, checkpoint: null, stat: null, usage: { input_tokens: 9_000, output_tokens: 1_200, cached_tokens: 0, cost_usd: null }, context: null, error: null }, MBP);
          this.patchThread(tid, { run_count: 1, updated_at: at + 90_000 });
        }
      }
    }

    // The inbox: settled threads (by hand, after days without activity, a landed change),
    // a snoozed one, and one whose snooze just woke.
    const DAY = 86_400_000;
    const shelved = (tid: string, pid: string, title: string, provider: string, model: string, ago: number, inbox: Partial<Thread["inbox"]>, over: Partial<Thread> = {}) => {
      const at = now() - ago;
      const machine = pid === "prj_demo_infra" ? BOX : MBP;
      this.put("thread", base(tid, pid, title, provider, model, { created_at: at - 600_000, updated_at: at, run_count: 1, inbox: { ...EMPTY_INBOX, visited_at: at, ...inbox }, ...over }), machine);
      const usage = { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null };
      this.put("run", { id: `run_${tid}`, thread: tid, ordinal: 1, provider, model, status: "completed", prompt: title, attachments: [], steers: [], requested_at: at - 600_000, started_at: at - 600_000, completed_at: at, checkpoint: null, stat: null, usage, context: null, error: null }, machine);
      this.putNode({ id: `nod_${tid}`, thread: tid, run: `run_${tid}`, parent: null, ordinal: 1, status: "completed", started_at: at - 1000, completed_at: at, body: { type: "message", text: `Done: ${title.toLowerCase()}.` } });
    };
    const settled = (by: "user" | "inactivity" | "landed", ago: number) => ({ settle: { state: "settled" as const, at: now() - ago, by } });
    // Worktrees on the shelf: one cleanup already removed (its branch stays), one with local changes it keeps.
    const wt = (tid: string, slugged: string, removed_at: number | null = null) => ({
      worktree: { path: `/Users/ada/.local/share/roll/agent/worktrees/prj_demo_roll/${tid}`, branch: `roll/${slugged}`, base: "f35f34cf", removed_at },
      cwd: `/Users/ada/.local/share/roll/agent/worktrees/prj_demo_roll/${tid}`,
    });
    shelved("thr_demo_tokio", "prj_demo_roll", "Bump tokio to 1.48", "codex", "gpt-5.5-codex", 2 * DAY, settled("landed", 2 * DAY), {
      change: { repo: "acme/roll", number: 39, status: "landed", url: "/acme/roll/changes/39", detail: null },
      ...wt("thr_demo_tokio", "bump-tokio", now() - DAY),
    });
    shelved("thr_demo_docs", "prj_demo_roll", "Document the merge queue", "claude", "claude-opus-5-5", 4 * DAY, settled("inactivity", 4 * DAY), wt("thr_demo_docs", "document-the-merge-queue"));
    this.dirtyWorktrees.add("thr_demo_docs");
    shelved("thr_demo_zoom", "prj_demo_web", "Tune the canvas zoom curve", "claude", "claude-sonnet-5", 26 * 3_600_000, settled("user", 26 * 3_600_000));
    const older = ["Rename the queue metrics", "Drop the legacy blob cache", "Fix a typo in the CLI help", "Trim the Docker image", "Pin the Rust toolchain", "Cache pnpm in CI", "Split the e2e suite", "Retry flaky clone tests", "Add a --quiet flag", "Upgrade Geist", "Fix the 404 page", "Tidy the README"];
    older.forEach((title, i) => {
      const ago = (6 + i * 2) * DAY;
      shelved(`thr_demo_old${i}`, i % 3 === 2 ? "prj_demo_web" : "prj_demo_roll", title, i % 2 ? "claude" : "codex", i % 2 ? "claude-sonnet-5" : "gpt-5.5-codex", ago, settled("inactivity", ago));
    });
    const tomorrow = new Date(now() + DAY);
    tomorrow.setHours(9, 0, 0, 0);
    shelved("thr_demo_e2e", "prj_demo_web", "Review the flaky e2e retries", "codex", "gpt-5.5", 3 * 3_600_000, { snooze: { until: tomorrow.getTime(), at: now() - 3 * 3_600_000 } });
    // Big, and idle for longer than its prompt cache lives: its composer offers T3's "Compact and send".
    shelved("thr_demo_keys", "prj_demo_infra", "Rotate the staging keys", "claude", "claude-opus-5-5", 2 * DAY, { visited_at: now() - 2 * DAY, woke_at: now() - 20 * 60_000 }, {
      context: { used_tokens: 312_400, max_tokens: 1_000_000, total_processed_tokens: null, cache_ttl_ms: 3_600_000, auto_compact_at: 467_000 },
    });

    this.measure();
    if (this.fleet && this.churning) this.churn();
    if (this.keepAlive) this.idle();
    if (this.still) {
      // Frozen (`&still`): the three busy threads stay running where they are, nothing steps.
      for (const id of ["thr_demo_flaky", "thr_demo_next", "thr_demo_ci"]) this.patchThread(id, { status: "running", activity: "Reading the code" });
      return;
    }
    this.after(400, () => this.begin("thr_demo_flaky", "The queue test fails one time in ten. Find out why and fix it.", flakyScript));
    this.after(1200, () => this.begin("thr_demo_next", "Upgrade the web app to Next 16.4", nextScript));
    this.after(2000, () => this.begin("thr_demo_ci", "Move our CI from GitHub Actions to roll checks", ciScript));
  }

  /** Bytes "Free up space" cleared on each machine. */
  private freed = new Map<MachineId, number>();

  /** What `disk.look` finds on a demo machine that wasn't cleared. */
  private diskItems(machine: MachineId): DiskItem[] {
    if (this.freed.has(machine)) return [];
    const home = this.machines.get(machine)?.info?.home ?? "/home/roll";
    const gb = (n: number) => Math.round(n * 1024 ** 3);
    return [
      { path: `${home}/roll/target`, kind: "build", bytes: gb(14.2) },
      { path: `${home}/web/target`, kind: "build", bytes: gb(6.1), in_use: true },
      { path: `${home}/web/node_modules`, kind: "packages", bytes: gb(1.8) },
      { path: `${home}/.cargo/registry`, kind: "downloads", bytes: gb(1.1) },
      { path: `${home}/.npm/_cacache`, kind: "downloads", bytes: gb(0.6) },
    ];
  }

  /** What each machine that's up is using, every few seconds: busier while agents run on it. */
  private measure(round = 0) {
    [...this.machines.values()].forEach((m, i) => {
      if (!m.online || !m.info) return;
      const running = [...this.records.values()].filter((r) => r.machine === m.id && r.entity.kind === "thread" && r.entity.status === "running").length;
      const wave = (n: number) => (Math.sin(i * 7.3 + n * 2.1 + round * 0.9) + 1) / 2;
      const size = [...this.sandboxes.values()].find((s) => s.machine === m.id)?.size;
      const total = (size?.memory_gb ?? 32) * 1024 ** 3;
      const disk = (size?.disk_gb ?? 40) * 1024 ** 3;
      const full = m.name === "image-build" ? 0.93 : 0.15 + (i % 9) * 0.09;
      const cpu = Math.min(100, Math.round(running ? 35 + running * 12 + wave(0) * 40 : wave(0) * 6));
      const used = total * Math.min(0.96, (running ? 0.35 : 0.12) + Math.abs(Math.sin(i * 3.7)) * 0.55);
      this.emit({ type: "usage", machine: m.id, usage: { cpu, memory: { used: Math.round(used), total }, disk: { used: Math.max(0, Math.round(full * disk) - (this.freed.get(m.id) ?? 0)), total: disk }, ...(m.name === "image-build" && { cleared: { at: Date.now() - 7_200_000, bytes: 5.2 * 1024 ** 3 } }), ...(m.sandbox?.preview && { ports: DEMO_PORTS[i % DEMO_PORTS.length] }) } });
    });
    if (!this.still || round < 2) this.after(3000, () => this.measure(round + 1));
  }

  /** `?demo=fleet`: the sandboxes an agent rents to build and test on. Every third has a terminal, half are asleep. */
  private seedFleet(t0: number): MachineId[] {
    const colors = ["yellow", "green", "teal", "pink", "red", "violet", "blue", "slate"] as const;
    return this.fleetNames.map((name, i) => {
      const mid = `mch_fleet_${i}`;
      const asleep = i % 3 !== 0 && i % 2 === 0;
      const size = DEMO_SIZES[i % 2];
      this.machines.set(mid, {
        id: mid,
        name,
        online: !asleep,
        info: { hostname: name, os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", seal_key: DEMO_SEAL_KEY, ...this.catalog(mid, "/home/roll", [claude(), codex()]) },
        sandbox: { size: size.name, tier: size.tier, status: asleep ? "stopped" : "running", ...(asleep && { stopped_reason: "idle" as const }), hourly: size.hourly, disk: { gb: size.disk_gb, max_gb: name === "image-build" ? size.disk_gb : 100 }, preview: `https://sbx-demo${i}-{port}.roll.site`, public_ports: i === 0 ? [3000] : undefined },
        appearance: { color: colors[i % colors.length] },
        created_at: t0 + i,
        last_seen: now(),
      });
      // Their disks grow by themselves, but for one its owner stopped.
      const disk = { disk_max_gb: name === "image-build" ? size.disk_gb : 100, disk_limit_gb: 128 };
      this.sandboxes.set(`sbx_fleet_${i}`, { ...this.sandboxes.get("sbx_demo_box")!, ...disk, id: `sbx_fleet_${i}`, name, machine: mid, size, hourly: size.hourly, status: asleep ? "stopped" : "running", desired: asleep ? "stopped" : "running", stopped_reason: asleep ? "idle" : null });
      if (i % 3 === 0) {
        const over = i % 2 === 1;
        this.put("terminal", { id: `trm_fleet_${i}`, project: null, thread: null, cwd: "/home/roll", title: over ? "cargo test --workspace" : "bash", status: over ? "exited" : "running", exit_code: over ? 101 : null, cols: 100, rows: 26, created_at: t0 + i }, mid);
      }
      return mid;
    });
  }

  /**
   * `?demo=fleet&churn`: what an agent renting sandboxes does to a canvas, faster than life. Every
   * few hundred ms a command starts or ends somewhere; every few seconds a sandbox sleeps, wakes,
   * restarts, is replaced by one of the same name, or is thrown away while another is rented.
   */
  private churn(turn = 0) {
    const names = this.fleetNames.map((_, i) => `mch_fleet_${i}`);
    const pick = (n: number) => names[(turn * 7 + n * 5) % names.length]!;
    const on = pick(0);
    if (this.machines.get(on)?.online) {
      const tid = `trm_churn_${turn}`;
      const code = turn % 4 === 1 ? 101 : 0;
      const term: Terminal = { id: tid, project: null, thread: null, cwd: "/home/roll", title: `bash -c 'cargo test -p crate-${turn % 9}'`, status: "running", exit_code: null, cols: 100, rows: 26, created_at: now() };
      this.put("terminal", term, on);
      this.after(60, () => this.emit({ type: "delta", machine: on, delta: { type: "terminal", terminal: tid, data: b64(`   Compiling crate-${turn % 9} v0.1.0\r\n`) } }));
      this.after(300 + (turn % 5) * 700, () => this.records.has(`terminal:${tid}`) && this.put("terminal", { ...term, status: "exited", exit_code: code }, on));
      this.after(6000 + (turn % 3) * 3000, () => this.records.has(`terminal:${tid}`) && this.remove("terminal", tid, null));
    }
    const box = (mid: string) => [...this.sandboxes.values()].find((s) => s.machine === mid);
    if (turn % 5 === 0) {
      const mid = pick(1);
      const s = box(mid);
      if (s?.status === "stopped") {
        this.setSandbox(s.id, { status: "starting", desired: "running", stopped_reason: null });
        this.after(900, () => this.setSandbox(s.id, { status: "running" }, { online: true, last_seen: now() }));
      } else if (s) this.setSandbox(s.id, { status: "stopped", desired: "running", stopped_reason: "idle" }, { online: false });
    }
    if (turn % 11 === 3) {
      // Restarted: gone for a moment, then back.
      const m = this.machines.get(pick(2));
      if (m?.online) {
        this.emit({ type: "machine", cursor: ++this.cursor, machine: { ...m, online: false } });
        this.after(700, () => this.machines.get(m.id)?.online && this.emit({ type: "machine", cursor: ++this.cursor, machine: this.machines.get(m.id)! }));
      }
    }
    if (turn % 17 === 8) {
      // Replaced: deleted, and one with its name (or, every other time, a new one) a moment later.
      const mid = pick(3);
      const m = this.machines.get(mid);
      const s = box(mid);
      if (m && s) {
        for (const r of [...this.records.values()]) if (r.machine === mid) this.records.delete(`${r.entity.kind}:${(r.entity as { id: string }).id}`);
        this.machines.delete(mid);
        this.sandboxes.delete(s.id);
        this.emit({ type: "machine_removed", cursor: ++this.cursor, machine: mid });
        const i = names.indexOf(mid);
        const name = turn % 2 ? `job-${turn}` : m.name;
        this.after(1200, () => {
          const id = `${mid}_${turn}`;
          this.fleetNames[i] = name;
          this.sandboxes.set(`sbx_${id}`, { ...s, id: `sbx_${id}`, name, machine: id, status: "creating", desired: "running", stopped_reason: null });
          this.machines.set(id, { ...m, id, name, online: false, created_at: now() });
          this.setSandbox(`sbx_${id}`, {});
          this.after(1500, () => this.setSandbox(`sbx_${id}`, { status: "running" }, { online: true, last_seen: now() }));
        });
      }
    }
    this.after(450, () => this.churn(turn + 1));
  }

  /** When fewer than two threads are working, give an idle one something to do. */
  private idle(turn = 0) {
    this.after(7000, () => {
      if (this.sims.size < 2) {
        const idle = [...this.records.values()]
          .filter((m) => m.entity.kind === "thread" && m.entity.status === "idle" && m.entity.interaction_mode !== "plan" && m.entity.archived_at === null && !m.entity.inbox.settle && !m.entity.inbox.snooze && this.machines.get(m.machine)?.online)
          .map((m) => m.entity.id);
        const tid = idle[turn % Math.max(1, idle.length)];
        const run = autoRuns[turn % autoRuns.length];
        if (tid) this.begin(tid, run.prompt, run.steps);
      }
      this.idle(turn + 1);
    });
  }

  private after(ms: number, fn: () => void) {
    void this.sleep(ms).then(fn);
  }

  /**
   * A thread in plan mode whose run ended with a plan (Codex: no approval), after Codex compacted
   * the context on its own mid-run: the composer shows "Plan ready" with Implement, and the
   * transcript the compaction row.
   */
  private plannedRun(thread: Thread) {
    const at = now() - 25 * 60_000;
    const tid = thread.id;
    const rid = "run_demo_billing1";
    this.put("thread", { ...thread, updated_at: at + 140_000 }, MBP);
    const usage = { input_tokens: 412_000, output_tokens: 9_400, cached_tokens: 301_000, cost_usd: null };
    const context: ContextUsage = { used_tokens: 61_900, max_tokens: CODEX_WINDOW, total_processed_tokens: 503_400 };
    this.put("run", { id: rid, thread: tid, ordinal: 1, provider: "codex", model: "gpt-5.5-codex", status: "completed", prompt: "Plan a CSV export for invoices: the API route, a button in the dashboard, and tests.", attachments: [], steers: [], requested_at: at, started_at: at, completed_at: at + 140_000, checkpoint: null, stat: null, usage, context, error: null }, MBP);
    let o = 0;
    const node = (body: NodeBody, ms: number) => this.putNode({ id: id("nod_"), thread: tid, run: rid, parent: null, ordinal: ++o, status: "completed", started_at: at + ms, completed_at: at + ms + 4000, body });
    const read = (path: string, ms: number) => node({ type: "tool", name: "shell", kind: "read", title: `sed -n 1,400p ${path}`, input: null, output: "…", exit_code: 0, files: [] }, ms);
    node({ type: "reasoning", text: "Find where invoices are listed and how the billing routes stream rows." }, 2000);
    read("crates/billing/src/http.rs", 8000);
    read("crates/billing/src/invoices.rs", 16_000);
    read("apps/dashboard/src/components/billing/invoices.tsx", 30_000);
    node({ type: "compaction", before_tokens: 238_600, after_tokens: 52_300, error: null }, 52_000);
    read("crates/billing/tests/http.rs", 90_000);
    node({ type: "plan", text: BILLING_PLAN }, 120_000);
    node({ type: "message", text: "That's the plan. Say **Implement** to carry it out, or tell me what to change." }, 136_000);
    this.patchThread(tid, { run_count: 1, usage, context, activity: null, plan_ready: true, updated_at: at + 140_000 });
  }

  /** A probe after a login: the providers `which` picks that were logged out are logged in. */
  private logIn(machine: MachineId, which: (p: ProviderInfo) => boolean) {
    const m = this.machines.get(machine);
    if (!m?.info) return;
    const all = (this.allProviders.get(machine) ?? m.info.providers).map((p) => (p.auth === "missing" && which(p) ? { ...p, auth: "ready" as const, detail: "Logged in" } : p));
    this.allProviders.set(machine, all);
    const set = m.info.settings?.set ?? {};
    const next = { ...m, info: { ...m.info, providers: withEndpoints(offeredProviders(all, set), m.info.settings?.endpoints ?? []) } };
    this.machines.set(machine, next);
    this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
  }

  private completedRun(tid: ThreadId, ordinal: number, prompt: string, answer: string, files: FileChange[], at: number) {
    const rid = `run_demo_json${ordinal}`;
    const s = stat(files);
    const cid = `chk_demo_json${ordinal}`;
    const usage = { input_tokens: 41_200, output_tokens: 3_900, cached_tokens: 30_100, cost_usd: null };
    const context: ContextUsage = { used_tokens: 31_800, max_tokens: CODEX_WINDOW, total_processed_tokens: 45_100 };
    this.put("run", { id: rid, thread: tid, ordinal, provider: "codex", model: "gpt-5.5-codex", status: "completed", prompt, attachments: [], steers: [], requested_at: at, started_at: at, completed_at: at + 52_000, checkpoint: cid, stat: s, usage, context, error: null }, MBP);
    let o = 0;
    const node = (body: NodeBody) => this.putNode({ id: id("nod_"), thread: tid, run: rid, parent: null, ordinal: ++o, status: "completed", started_at: at, completed_at: at + 1000, body });
    node({ type: "reasoning", text: "The status command builds a `Status` struct and prints a table; serde is already a dependency." });
    node({ type: "tool", name: "shell", kind: "read", title: "sed -n 1,120p crates/roll-cli/src/code/status.rs", input: null, output: "pub struct StatusArgs {\n…", exit_code: 0, files: [] });
    node({ type: "tool", name: "apply_patch", kind: "edit", title: "crates/roll-cli/src/code/status.rs", input: null, output: null, exit_code: null, files });
    node({ type: "tool", name: "shell", kind: "command", title: "cargo test -p roll-cli code::status", input: null, output: "test result: ok. 9 passed; 0 failed\n", exit_code: 0, files: [] });
    node({ type: "message", text: answer });
    this.put("checkpoint", { id: `chk_demo_json0`, thread: tid, run: null, ordinal: 0, commit: "f35f34cf", stat: { files: 0, additions: 0, deletions: 0 }, created_at: at }, MBP);
    this.put("checkpoint", { id: cid, thread: tid, run: rid, ordinal, commit: "9fceb02d0ae598e9", stat: s, created_at: at + 52_000 }, MBP);
    const whole = this.thread(tid)?.diff;
    this.patchThread(tid, { run_count: ordinal, usage, context, activity: null, updated_at: at + 52_000, diff: addStat(whole, s) });
  }

  // ── running a script ──

  /** A message starts a run: `/compact` compacts where the provider can (T3), anything else gets a reply. */
  private sendMessage(tid: ThreadId, text: string, attachments: Run["attachments"] = []) {
    const t = this.thread(tid);
    if (!t) return;
    const caps = this.allProviders.get(this.machineOf(tid))?.find((p) => p.id === t.provider)?.capabilities;
    if (text.trim() === "/compact" && !attachments.length && caps?.compact) {
      this.begin(tid, text, [{ compact: {} }]);
      const sim = this.sims.get(tid);
      if (sim) sim.compacting = true;
      return;
    }
    this.begin(tid, text, this.reply(text, t.interaction_mode), attachments);
  }

  /** Start a run on an idle thread. */
  private begin(tid: ThreadId, prompt: string, script: Step[], attachments: Run["attachments"] = [], delivers: NodeId[] = []) {
    const t = this.thread(tid);
    if (!t) return;
    const ordinal = t.run_count + 1;
    const rid = id("run_");
    const sim: Sim = { thread: tid, run: rid, stopped: false };
    this.sims.set(tid, sim);
    this.put(
      "run",
      { id: rid, thread: tid, ordinal, provider: t.provider, model: t.model, status: "running", prompt, attachments, steers: [], ...(delivers.length ? { delivers } : {}), requested_at: now(), started_at: now(), completed_at: null, checkpoint: null, stat: null, usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null }, context: null, error: null },
      this.machineOf(tid),
    );
    // Any new run is activity: off the settled shelf.
    this.patchThread(tid, { status: "running", active_run: rid, run_count: ordinal, activity: "Thinking", error: null, plan_ready: false, inbox: { ...t.inbox, settle: null } });
    void this.play(sim, script, { ordinal: 0, files: [] }).then(() => this.finish(sim));
  }

  private async play(sim: Sim, steps: Step[], ctx: { ordinal: number; files: FileChange[] }, parent: string | null = null): Promise<void> {
    for (const step of steps) {
      if (sim.stopped) return;
      // A subagent says what it's doing (Claude's `task_progress`).
      if (parent !== null) this.progress(parent, step);
      await this.step(sim, step, ctx, parent);
      // Subagents work in their own context; the thread's grows with its own steps, and past
      // 92 % of the window the provider compacts it (Claude and Codex do).
      if (parent === null && !sim.stopped && !("compact" in step) && this.growContext(sim)) await this.step(sim, { compact: {} }, ctx, null);
      await this.sleep(350);
    }
  }

  private progress(parent: string, step: Step) {
    const n = this.get<Node>("node", parent);
    if (n?.body.type !== "subagent" || !("tool" in step)) return;
    const t = step.tool;
    const line = t.kind === "read" ? `Reading ${t.title}` : t.kind === "search" ? `Searching ${t.title}` : t.kind === "command" ? `Running ${t.title}` : t.title;
    this.putNode({ ...n, body: { ...n.body, progress: line } });
  }

  /**
   * Each model call carries the whole conversation, so the context grows a few thousand tokens a
   * step (the first call starts with the system prompt and tools). Says whether it passed 92 % of
   * the window, where the provider compacts it.
   */
  private growContext(sim: Sim): boolean {
    const t = this.thread(sim.thread);
    if (!t) return false;
    const max = contextWindow(t.model);
    const before = t.context?.used_tokens ?? (t.provider === "claude" ? 21_400 : 13_800);
    const used = before + 1_500 + Math.floor(Math.random() * 6_000);
    const processed = t.provider === "codex" ? (t.context?.total_processed_tokens ?? 0) + used : null;
    const context: ContextUsage = { used_tokens: used, max_tokens: max, total_processed_tokens: processed };
    this.patchRun(sim.run, { context });
    this.patchThread(sim.thread, { context });
    return max !== null && used > max * 0.92;
  }

  private node(sim: Sim, ctx: { ordinal: number }, body: NodeBody, parent: string | null, status: Node["status"] = "running"): Node {
    const n: Node = { id: id("nod_"), thread: sim.thread, run: sim.run, parent, ordinal: ++ctx.ordinal, status, started_at: now(), completed_at: null, body };
    this.putNode(n);
    return n;
  }

  private done(n: Node, body: NodeBody = n.body, status: Node["status"] = "completed") {
    this.putNode({ ...n, body, status, completed_at: now() });
  }

  /** Stream `text` into a message/reasoning/plan node, re-upserting it every ~500 ms like the daemon. */
  private async pour(sim: Sim, n: Node, text: string, field: "text" | "output" = "text") {
    const machine = this.machineOf(sim.thread);
    let sent = 0;
    let lastUpsert = now();
    while (sent < text.length && !sim.stopped) {
      const take = Math.min(text.length - sent, 3 + Math.floor(Math.random() * 6));
      const chunk = text.slice(sent, sent + take);
      sent += take;
      this.emit({ type: "delta", machine, delta: { type: field, thread: sim.thread, node: n.id, text: chunk } });
      if (now() - lastUpsert > 500) {
        lastUpsert = now();
        const body = field === "text" ? { ...(n.body as { type: "message"; text: string }), text: text.slice(0, sent) } : { ...(n.body as Extract<NodeBody, { type: "tool" }>), output: text.slice(0, sent) };
        this.putNode({ ...n, body });
      }
      await this.sleep(field === "text" ? 32 : 60);
    }
  }

  private async step(sim: Sim, step: Step, ctx: { ordinal: number; files: FileChange[] }, parent: string | null) {
    const activity = (a: string | null) => this.patchThread(sim.thread, { activity: a });
    if ("say" in step || "think" in step || "plan" in step) {
      const [type, text] = "say" in step ? (["message", step.say] as const) : "think" in step ? (["reasoning", step.think] as const) : (["plan", step.plan] as const);
      if (!parent) activity(type === "message" ? "Writing" : type === "plan" ? "Planning" : "Thinking");
      const n = this.node(sim, ctx, { type, text: "" }, parent);
      await this.pour(sim, n, text);
      this.done(n, { type, text });
      return;
    }
    if ("todos" in step) {
      const existing = [...this.records.values()].find((m) => m.entity.kind === "node" && m.entity.run === sim.run && m.entity.body.type === "todos");
      if (existing) {
        const n = existing.entity as Node & { kind: string };
        const { kind: _k, ...rest } = n;
        const allDone = step.todos.every((t) => t.status === "completed");
        this.putNode({ ...rest, body: { type: "todos", items: step.todos }, status: allDone ? "completed" : "running", completed_at: allDone ? now() : null });
      } else this.node(sim, ctx, { type: "todos", items: step.todos }, parent);
      return;
    }
    if ("tool" in step) {
      const tl = step.tool;
      if (!parent) activity(tl.kind === "edit" ? `Editing ${tl.title}` : tl.kind === "command" ? `Running ${tl.title}` : tl.kind === "read" ? `Reading ${tl.title}` : tl.title);
      const n = this.node(sim, ctx, { type: "tool", name: tl.name, kind: tl.kind, title: tl.title, input: tl.input ?? null, output: null, exit_code: null, files: [] }, parent);
      if (tl.output && tl.kind === "command") await this.pour(sim, n, tl.output, "output");
      else await this.sleep(tl.ms ?? 800);
      if (sim.stopped) return;
      if (tl.files) ctx.files.push(...tl.files);
      this.done(n, { type: "tool", name: tl.name, kind: tl.kind, title: tl.title, input: tl.input ?? null, output: tl.output ?? null, exit_code: tl.exit ?? (tl.kind === "command" ? 0 : null), files: tl.files ?? [] }, tl.exit && tl.exit !== 0 ? "failed" : "completed");
      return;
    }
    if ("sub" in step) {
      if (!parent) activity(`Delegating to ${step.sub.agent}`);
      const body = { type: "subagent" as const, agent: step.sub.agent, prompt: step.sub.prompt, child: null, result: null, model: step.sub.model ?? null };
      const n = this.node(sim, ctx, body, parent);
      await this.play(sim, step.sub.steps, ctx, n.id);
      this.done(n, { ...body, result: step.sub.result, progress: null });
      return;
    }
    if ("compact" in step) {
      // T3's compaction row: running, then the window before → after; the meter drops.
      activity("Compacting context");
      const t = this.thread(sim.thread)!;
      const before = t.context?.used_tokens ?? null;
      const n = this.node(sim, ctx, { type: "compaction", before_tokens: before, after_tokens: null, error: null }, null);
      await this.sleep(1600);
      if (sim.stopped) return;
      const after = step.compact.after ?? Math.round((before ?? 40_000) * 0.24);
      const context: ContextUsage = { used_tokens: after, max_tokens: t.context?.max_tokens ?? contextWindow(t.model), total_processed_tokens: t.context?.total_processed_tokens ?? null };
      this.patchRun(sim.run, { context });
      this.patchThread(sim.thread, { context });
      this.done(n, { type: "compaction", before_tokens: before, after_tokens: after, error: null });
      return;
    }
    if ("ask" in step || "questions" in step) {
      const rid = id("req_");
      const body: Request["body"] =
        "ask" in step
          ? { type: "approval", command: null, cwd: null, reason: null, tool: null, files: [], ...step.ask, input: step.ask.input ?? null }
          : { type: "questions", questions: step.questions };
      const n = this.node(sim, ctx, { type: "request", request: rid }, parent, "waiting");
      const req: Request = { id: rid, thread: sim.thread, run: sim.run, node: n.id, status: "pending", body, created_at: now(), resolved_at: null, resolved_by: null, response: null };
      this.put("request", req, this.machineOf(sim.thread));
      const t = this.thread(sim.thread)!;
      this.patchThread(sim.thread, { status: "waiting", pending_requests: t.pending_requests + 1, activity: body.type === "approval" ? `Waiting: ${body.title}` : "Waiting for your answer" });
      this.patchRun(sim.run, { status: "waiting" });
      this.followTask(sim.thread, "waiting");
      const answer = await new Promise<RequestResponse>((resolve) => (sim.answer = resolve));
      this.followTask(sim.thread, "running");
      sim.answer = undefined;
      this.done(n, n.body);
      this.put("request", { ...req, status: "resolved", resolved_at: now(), resolved_by: "ada", response: answer }, this.machineOf(sim.thread));
      const t2 = this.thread(sim.thread)!;
      this.patchThread(sim.thread, { status: "running", pending_requests: Math.max(0, t2.pending_requests - 1), activity: "Working" });
      this.patchRun(sim.run, { status: "running" });
      if (answer.type === "decision" && (answer.decision === "decline" || answer.decision === "cancel")) {
        if (answer.decision === "cancel") {
          sim.stopped = true;
          this.stopRun(sim, "interrupted");
          return;
        }
        const m = this.node(sim, ctx, { type: "message", text: "" }, parent);
        const text = answer.message ? `Understood: ${answer.message}. I'll leave it there.` : "Okay, I won't run that. Stopping here.";
        await this.pour(sim, m, text);
        this.done(m, { type: "message", text });
        sim.stopped = true;
        this.finish({ ...sim, stopped: false });
      }
      return;
    }
    if ("wait" in step) await this.sleep(step.wait);
    if ("delegate" in step) {
      activity(`Delegating to ${step.delegate.length} agents`);
      const parent = this.thread(sim.thread)!;
      const machine = this.machineOf(sim.thread);
      const project = this.get<Project>("project", parent.project);
      for (const [i, task] of step.delegate.entries()) {
        const n = this.node(sim, ctx, { type: "subagent", agent: task.provider, prompt: task.task, child: null, result: null }, null);
        const tid = id("thr_");
        const path = project?.path ?? parent.cwd;
        this.put(
          "thread",
          {
            ...parent,
            id: tid,
            title: task.title,
            provider: task.provider,
            model: task.model,
            effort: null,
            interaction_mode: "default",
            cwd: `${path}/../.roll-worktrees/${tid}`,
            worktree: { path: `${path}/../.roll-worktrees/${tid}`, branch: `roll/${slug(task.title)}`, base: "f35f34cf", removed_at: null },
            status: "idle",
            lineage: { parent: parent.id, relation: "subagent", root: parent.lineage?.root ?? parent.id, from_run: sim.run },
            orchestrator: false,
            active_run: null,
            queued: [],
            run_count: 0,
            pending_requests: 0,
            diff: null,
            plan_ready: false,
            activity: null,
            usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null },
            context: null,
            error: null,
            change: null,
            work: null,
            created_at: now(),
            updated_at: now(),
            archived_at: null,
          },
          machine,
        );
        const node = { ...n, body: { type: "subagent" as const, agent: task.provider, prompt: task.task, child: tid, result: null } };
        this.putNode(node);
        this.tasks.set(tid, { parent: parent.id, node, title: task.title });
        this.after(300 + i * 900, () => this.begin(tid, task.task, task.steps));
        await this.sleep(250);
      }
    }
  }

  /** A delegated thread's task node follows it: waiting while it waits on you. */
  private followTask(tid: ThreadId, status: "running" | "waiting") {
    const task = this.tasks.get(tid);
    if (!task) return;
    task.node = { ...task.node, status };
    this.putNode(task.node);
  }

  /** A delegated thread finished: its node gets the result, and the result wakes the orchestrator. */
  private taskDone(tid: ThreadId, run: string) {
    const task = this.tasks.get(tid);
    if (!task) return;
    this.tasks.delete(tid);
    const answer = [...this.records.values()]
      .map((m) => m.entity)
      .filter((e): e is Node & { kind: "node" } => e.kind === "node" && e.run === run && e.parent === null && e.body.type === "message")
      .sort((a, b) => b.ordinal - a.ordinal)[0];
    const result = answer?.body.type === "message" ? answer.body.text : "Done.";
    this.putNode({ ...task.node, status: "completed", completed_at: now(), body: { ...(task.node.body as Extract<NodeBody, { type: "subagent" }>), result } });
    const wake: Wake = { text: `Delegated task ${task.node.id} (${task.title}) [completed]:\n${result}`, task: task.node.id };
    if (this.sims.has(task.parent)) this.wakes.set(task.parent, [...(this.wakes.get(task.parent) ?? []), wake]);
    else this.wakeOrchestrator(task.parent, [wake]);
  }

  private wakeOrchestrator(parent: ThreadId, results: Wake[]) {
    const titles = results.map((r) => /\((.*?)\) \[/.exec(r.text)?.[1] ?? "A task");
    const left = [...this.tasks.values()].filter((t) => t.parent === parent).length;
    // Like the daemon: the run says whose results it delivers (`Run.delivers`).
    this.after(400, () =>
      this.begin(
        parent,
        results.map((r) => r.text).join("\n\n"),
        reviewScript(titles, left),
        [],
        results.map((r) => r.task),
      ),
    );
  }

  private finish(sim: Sim) {
    if (sim.stopped || this.sims.get(sim.thread)?.run !== sim.run) return;
    this.sims.delete(sim.thread);
    const t = this.thread(sim.thread);
    if (!t) return;
    const files = this.filesOf(sim.run);
    const s = stat(files);
    const prev = [...this.records.values()].filter((m) => m.entity.kind === "checkpoint" && m.entity.thread === sim.thread).length;
    const machine = this.machineOf(sim.thread);
    if (prev === 0) this.put("checkpoint", { id: id("chk_"), thread: sim.thread, run: null, ordinal: 0, commit: "f35f34cf", stat: { files: 0, additions: 0, deletions: 0 }, created_at: now() }, machine);
    const run = this.get<Run>("run", sim.run)!;
    const cid = id("chk_");
    this.put("checkpoint", { id: cid, thread: sim.thread, run: sim.run, ordinal: run.ordinal, commit: Math.random().toString(16).slice(2, 18), stat: s, created_at: now() }, machine);
    const usage = { input_tokens: 38_000 + Math.floor(Math.random() * 30_000), output_tokens: 2_000 + Math.floor(Math.random() * 4_000), cached_tokens: 22_000, cost_usd: t.provider === "claude" ? 0.18 + Math.random() * 0.4 : null };
    this.patchRun(sim.run, { status: "completed", completed_at: now(), checkpoint: cid, stat: s, usage });
    const total = {
      input_tokens: t.usage.input_tokens + usage.input_tokens,
      output_tokens: t.usage.output_tokens + usage.output_tokens,
      cached_tokens: t.usage.cached_tokens + usage.cached_tokens,
      cost_usd: usage.cost_usd === null ? t.usage.cost_usd : (t.usage.cost_usd ?? 0) + usage.cost_usd,
    };
    const [next, ...rest] = t.queued;
    // T3's actionable proposed plan: the run completed with one.
    const planned = [...this.records.values()].some((m) => m.entity.kind === "node" && m.entity.run === sim.run && m.entity.body.type === "plan" && m.entity.body.text.trim() !== "");
    // The whole thread (the daemon diffs its base against the new checkpoint; the demo adds the run's lines).
    this.patchThread(sim.thread, { status: "idle", active_run: null, activity: null, usage: total, queued: rest, plan_ready: planned, diff: addStat(t.diff, s) });
    this.taskDone(sim.thread, sim.run);
    const woken = this.wakes.get(sim.thread);
    if (woken) {
      this.wakes.delete(sim.thread);
      this.wakeOrchestrator(sim.thread, woken);
    } else if (next) this.after(500, () => this.sendMessage(sim.thread, next.text, next.attachments));
  }

  private filesOf(run: string): FileChange[] {
    const out = new Map<string, FileChange>();
    for (const m of this.records.values()) {
      const e = m.entity;
      if (e.kind === "node" && e.run === run && e.body.type === "tool") for (const f of e.body.files) out.set(f.path, f);
    }
    return [...out.values()];
  }

  private stopRun(sim: Sim, status: Run["status"]) {
    this.sims.delete(sim.thread);
    for (const m of [...this.records.values()]) {
      const e = m.entity;
      if (e.kind === "request" && e.run === sim.run && e.status === "pending") {
        const { kind: _k, ...rest } = e;
        this.put("request", { ...rest, status: "cancelled", resolved_at: now() }, m.machine);
      }
      if (e.kind === "node" && e.run === sim.run && (e.status === "running" || e.status === "waiting")) {
        const { kind: _k, ...rest } = e;
        this.putNode({ ...rest, status: "interrupted", completed_at: now() });
      }
    }
    this.patchRun(sim.run, { status, completed_at: now() });
    this.patchThread(sim.thread, { status: "idle", active_run: null, activity: null, pending_requests: 0 });
  }

  private reply(prompt: string, mode: Thread["interaction_mode"] = "default"): Step[] {
    // T3's "Implement": the plan comes back as the message, in build mode.
    if (prompt.startsWith(PLAN_IMPLEMENTATION_PREFIX)) return implementScript(prompt.slice(PLAN_IMPLEMENTATION_PREFIX.length));
    // In plan mode a follow-up refines the plan (T3's "Refine").
    if (mode === "plan") return refineScript(prompt);
    const canned = followUps.default[prompt.length % followUps.default.length];
    return [
      { think: `The user asked: "${prompt.slice(0, 80)}". Look at the code first.` },
      { tool: { name: "Read", kind: "read", title: "README.md", ms: 700 } },
      { tool: { name: "Bash", kind: "command", title: "cargo check", output: "    Checking roll-cli v0.1.0\n    Finished `dev` profile in 4.12s\n", exit: 0 } },
      { say: canned },
    ];
  }

  // ── commands ──

  private handle(machine: MachineId, c: Command): Reply {
    switch (c.type) {
      case "message.send": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        // A message brings the thread back: off the settled shelf, out of its snooze.
        if (t.inbox.settle || t.inbox.snooze) this.patchInbox(c.thread, { settle: null, snooze: null });
        // A cleaned-up worktree comes back from its branch.
        if (t.worktree?.removed_at) this.patchThread(c.thread, { worktree: { ...t.worktree, removed_at: null } });
        const busy = t.status !== "idle" && t.status !== "error";
        if (!busy) {
          this.sendMessage(c.thread, c.text, c.attachments ?? []);
          return { type: "ok" };
        }
        // A compaction can't be steered: the message waits behind it (T3).
        if (c.mode === "steer" && !this.sims.get(c.thread)?.compacting) {
          const r = t.active_run && this.get<Run>("run", t.active_run);
          if (r) this.patchRun(r.id, { steers: [...r.steers, promptWithNames(c.text, c.attachments)] });
          return { type: "ok" };
        }
        const q = { id: id("q_"), text: c.text, attachments: c.attachments ?? [], at: now() };
        this.patchThread(c.thread, { queued: [...t.queued, q] });
        return { type: "created", id: q.id };
      }
      case "message.unqueue": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        this.patchThread(c.thread, { queued: t.queued.filter((q) => q.id !== c.message) });
        return { type: "ok" };
      }
      case "message.edit": {
        const t = this.thread(c.thread);
        const q = t?.queued.find((m) => m.id === c.message);
        if (!t || !q) return notFound("queued message");
        if (!c.text.trim() && !(c.attachments ?? q.attachments).length) return { type: "error", code: "invalid", message: "the message is empty; remove it from the queue instead" };
        this.patchThread(c.thread, { queued: t.queued.map((m) => (m.id === c.message ? { ...m, text: c.text, attachments: c.attachments ?? m.attachments } : m)) });
        return { type: "ok" };
      }
      case "message.reorder": {
        const t = this.thread(c.thread);
        const q = t?.queued.find((m) => m.id === c.message);
        if (!t || !q || (c.before && !t.queued.some((m) => m.id === c.before))) return notFound("queued message");
        if (c.before === c.message) return { type: "ok" };
        const rest = t.queued.filter((m) => m.id !== c.message);
        const at = c.before ? rest.findIndex((m) => m.id === c.before) : rest.length;
        this.patchThread(c.thread, { queued: [...rest.slice(0, at), q, ...rest.slice(at)] });
        return { type: "ok" };
      }
      case "message.promote": {
        const t = this.thread(c.thread);
        const q = t?.queued.find((m) => m.id === c.message);
        if (!t || !q) return notFound("queued message");
        const sim = this.sims.get(c.thread);
        if (sim?.compacting) return { type: "error", code: "conflict", message: "the conversation is being compacted; the message goes once that's done" };
        this.patchThread(c.thread, { queued: t.queued.filter((m) => m.id !== c.message) });
        if (!sim) {
          // A held queue: this one runs now, and the rest drains after it.
          this.sendMessage(c.thread, q.text, q.attachments);
          return { type: "ok" };
        }
        const r = t.active_run && this.get<Run>("run", t.active_run);
        if (r) this.patchRun(r.id, { steers: [...r.steers, promptWithNames(q.text, q.attachments)] });
        return { type: "ok" };
      }
      case "run.interrupt": {
        const sim = this.sims.get(c.thread);
        if (sim) {
          sim.stopped = true;
          this.stopRun(sim, "interrupted");
        }
        // Stopping an orchestrator stops what it delegated (T3's Stop); cancelled tasks wake nobody.
        this.wakes.delete(c.thread);
        for (const [child, task] of [...this.tasks]) {
          if (task.parent !== c.thread) continue;
          this.tasks.delete(child);
          this.putNode({ ...task.node, status: "interrupted", completed_at: now() });
          const s = this.sims.get(child);
          if (s) {
            s.stopped = true;
            this.stopRun(s, "interrupted");
          }
        }
        return { type: "ok" };
      }
      case "request.respond": {
        const q = this.get<Request>("request", c.request);
        if (!q || q.status !== "pending") return { type: "error", code: "conflict", message: "the request was already answered" };
        const sim = this.sims.get(q.thread);
        sim?.answer?.(c.response);
        return { type: "ok" };
      }
      case "thread.create": {
        const p = this.get<Project>("project", c.project);
        if (!p) return notFound("project");
        const tid = id("thr_");
        const prompt = c.prompt ?? "";
        const attachments = c.attachments ?? [];
        const title = c.title ?? (prompt ? promptWithNames(prompt, attachments).split("\n")[0].slice(0, 60) : attachments[0]?.name ?? "New thread");
        this.put(
          "thread",
          {
            id: tid,
            project: c.project,
            title,
            provider: c.provider,
            model: c.model ?? null,
            effort: c.effort ?? null,
            options: c.options ?? {},
            runtime_mode: c.runtime_mode ?? "full_access",
            interaction_mode: c.interaction_mode ?? "default",
            cwd: p.path,
            worktree: c.worktree ? { path: `${p.path}/../.roll-worktrees/${tid}`, branch: `roll/${slug(title)}`, base: "f35f34cf", removed_at: null } : null,
            status: "idle",
            lineage: null,
            orchestrator: c.orchestrator ?? false,
            active_run: null,
            queued: [],
            run_count: 0,
            pending_requests: 0,
            diff: null,
            plan_ready: false,
            activity: null,
            usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null },
            context: null,
            error: null,
            change: null,
            work: null,
            created_at: now(),
            updated_at: now(),
            archived_at: null,
            inbox: { ...EMPTY_INBOX },
          },
          machine,
        );
        const providers = (this.machines.get(machine)?.info?.providers ?? []).filter((p) => p.installed).map((p) => p.id);
        if (prompt || attachments.length) this.after(300, () => this.begin(tid, prompt, c.orchestrator ? orchestratorScript(prompt, providers) : this.reply(prompt, c.interaction_mode), attachments));
        return { type: "created", id: tid };
      }
      case "thread.configure": {
        const { type: _t, thread, ...patch } = c;
        if (!this.thread(thread)) return notFound("thread");
        this.patchThread(thread, Object.fromEntries(Object.entries(patch).filter(([, v]) => v !== undefined)));
        return { type: "ok" };
      }
      case "thread.fork": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        const tid = id("thr_");
        const { kind: _k, ...rest } = t as Thread & { kind?: string };
        this.put(
          "thread",
          {
            ...rest,
            id: tid,
            title: `${t.title} (fork)`,
            status: "idle",
            active_run: null,
            queued: [],
            pending_requests: 0,
            diff: null,
            plan_ready: false,
            activity: null,
            run_count: 0,
            usage: { input_tokens: 0, output_tokens: 0, cached_tokens: 0, cost_usd: null },
            // The parent's context at the fork point, until the fork's own conversation reports.
            context: (c.at ? this.get<Run>("run", c.at)?.context : t.context) ?? null,
            lineage: { parent: t.id, relation: "fork", root: t.lineage?.root ?? t.id, from_run: c.at ?? t.active_run ?? null },
            created_at: now(),
            updated_at: now(),
          },
          machine,
        );
        return { type: "created", id: tid };
      }
      case "thread.archive":
        this.patchThread(c.thread, { archived_at: now() });
        return { type: "ok" };
      case "thread.settle": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        const refused = this.parkable(t, "settling", true);
        if (refused) return refused;
        this.patchInbox(c.thread, { settle: t.inbox.settle?.state === "settled" ? t.inbox.settle : { state: "settled", at: now(), by: "user" }, snooze: null });
        return { type: "ok" };
      }
      case "thread.unsettle": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        if (!c.restore) this.patchInbox(c.thread, { settle: { state: "active", at: now() } });
        // Undoing the user's settle, while it stands: the inbox as it was.
        else if (t.inbox.settle?.state === "settled" && t.inbox.settle.by === "user" && c.restore.settle?.state !== "settled") {
          const snooze = t.inbox.snooze ?? (c.restore.snooze && c.restore.snooze.until > now() ? c.restore.snooze : null);
          this.patchInbox(c.thread, { settle: c.restore.settle, snooze });
          if (snooze) this.wakeAt(c.thread, snooze.until);
        }
        return { type: "ok" };
      }
      case "thread.snooze": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        if (c.until <= now()) return { type: "error", code: "invalid", message: "choose a time in the future to snooze until" };
        const refused = this.parkable(t, "snoozing", false);
        if (refused) return refused;
        this.patchInbox(c.thread, { snooze: { until: c.until, at: now() }, settle: t.inbox.settle?.state === "settled" ? null : t.inbox.settle });
        this.wakeAt(c.thread, c.until);
        return { type: "ok" };
      }
      case "thread.unsnooze":
        if (!this.thread(c.thread)) return notFound("thread");
        this.patchInbox(c.thread, { snooze: null });
        return { type: "ok" };
      case "thread.visit":
        if (!this.thread(c.thread)) return notFound("thread");
        this.patchInbox(c.thread, { visited_at: now() }, false);
        return { type: "ok" };
      case "thread.auto_settle":
        if (!this.thread(c.thread)) return notFound("thread");
        this.patchInbox(c.thread, { manual: !c.enabled });
        return { type: "ok" };
      case "thread.change_ended": {
        const t = this.thread(c.thread);
        if (!t) return notFound("thread");
        if (!t.inbox.settle && !t.inbox.manual && !t.inbox.snooze && !t.archived_at && !this.parkable(t, "settling", true))
          this.patchInbox(c.thread, { settle: { state: "settled", at: t.updated_at, by: c.landed ? "landed" : "closed" } });
        return { type: "ok" };
      }
      case "thread.unarchive":
        this.patchThread(c.thread, { archived_at: null });
        return { type: "ok" };
      case "thread.delete": {
        const sim = this.sims.get(c.thread);
        if (sim) sim.stopped = true;
        for (const m of [...this.records.values()]) {
          const e = m.entity;
          if (e.kind !== "removed" && e.kind !== "project" && e.kind !== "thread" && "thread" in e && e.thread === c.thread) this.remove(e.kind, e.id, c.thread);
        }
        this.remove("thread", c.thread, c.thread);
        return { type: "ok" };
      }
      case "checkpoint.rollback": {
        const cp = this.get<Checkpoint>("checkpoint", c.checkpoint);
        if (!cp) return notFound("checkpoint");
        const t = this.thread(c.thread);
        if (t && t.status !== "idle") return { type: "error", code: "conflict", message: "the thread is running" };
        for (const m of this.records.values()) {
          const e = m.entity;
          if (e.kind === "run" && e.thread === c.thread && e.ordinal > cp.ordinal && e.status !== "rolled_back") this.patchRun(e.id, { status: "rolled_back" });
        }
        return { type: "ok" };
      }
      case "thread.publish": {
        const t = this.thread(c.thread);
        const repo = t && this.get<Project>("project", t.project)?.repo;
        if (!repo) return { type: "published", branch: t?.worktree?.branch ?? "roll/demo", commit: "4b825dc6", change: null, url: null, landing: null };
        const number = t.change?.number ?? 42 + (seq % 50);
        const url = `/${repo.owner}/${repo.repo}/changes/${number}`;
        const change = (status: ChangeStatus, detail: string | null) =>
          this.patchThread(c.thread, { change: { repo: `${repo.owner}/${repo.repo}`, number, status, url, detail } });
        change("checking", "2 of 3 checks running");
        if (c.land) {
          this.after(2500, () => change("queued", "1st in the merge queue"));
          // Landed: the relay tells the daemon, which settles the thread.
          this.after(6000, () => {
            change("landed", null);
            this.handle(machine, { type: "thread.change_ended", thread: c.thread, landed: true });
          });
        } else this.after(4000, () => change("ready", "All 3 checks passed"));
        const landing: Landing | null = c.land ? { status: "queued", message: "Queued: it lands once its batch passes the checks.", blockers: [] } : null;
        return { type: "published", branch: t.worktree?.branch ?? `roll/${slug(t.title)}`, commit: "4b825dc6", change: number, url, landing };
      }
      case "diff.get": {
        const runs = c.run ? [c.run] : [...this.records.values()].filter((m) => m.entity.kind === "run" && m.entity.thread === c.thread).map((m) => m.entity.id);
        const files = runs.flatMap((r) => this.filesOf(r));
        return { type: "diff", stat: stat(files), files, truncated: false };
      }
      case "git.status": {
        const t = this.thread(c.thread);
        const files = [...this.records.values()].filter((m) => m.entity.kind === "run" && m.entity.thread === c.thread).flatMap((m) => this.filesOf(m.entity.id));
        return { type: "git_status", branch: t?.worktree?.branch ?? "main", ahead: 0, behind: 0, files };
      }
      case "fs.list":
        return { type: "entries", entries: demoDir(c.path) };
      case "fs.read":
        return { type: "file", path: c.path, text: "# roll\n\nkeep the code rolling\n", size: 27 };
      case "fs.write": {
        if (!this.thread(c.thread)) return notFound("thread");
        const path = c.path.trim().replace(/^\/+/, "");
        if (!path || path.split("/").includes("..")) return { type: "error", code: "invalid", message: "the path leaves the workspace" };
        return { type: "written", path };
      }
      case "project.add": {
        const pid = id("prj_");
        // A clone with no path goes where the daemon puts it (`~/roll/<owner>/<repo>`), named after the repo.
        const home = this.machines.get(machine)?.info?.home ?? "/Users/ada";
        const path = c.path || (c.clone ? `${home}/roll/${c.clone.owner}/${c.clone.repo}` : c.path);
        const name = c.name ?? c.clone?.repo ?? path.split("/").filter(Boolean).pop() ?? "project";
        this.put(
          "project",
          {
            id: pid,
            name,
            path,
            repo: c.clone ?? null,
            git: { branch: "main", head: "f35f34cf", remote: null, dirty: false },
            settings: { ...NO_SETTINGS },
            pull: null,
            logo: null,
            created_at: now(),
            updated_at: now(),
          },
          machine,
        );
        return { type: "created", id: pid };
      }
      case "project.remove":
        this.remove("project", c.project, null);
        return { type: "ok" };
      case "project.update": {
        const p = this.get<Project>("project", c.project);
        if (!p) return notFound("project");
        // The icon checked as the daemon does; a `file` icon keeps the logo it has (the demo has no files to read).
        const checked = c.settings?.icon ? checkProjectIcon(c.settings.icon) : null;
        if (checked && "error" in checked) return { type: "error", code: "invalid", message: checked.error };
        const icon = checked && checked.icon.kind !== "auto" ? checked.icon : undefined;
        const settings = c.settings
          ? { auto_pull: c.settings.auto_pull, defaults: c.settings.defaults ?? {}, scripts: c.settings.scripts ?? [], auto_settle: c.settings.auto_settle ?? DEFAULT_AUTO_SETTLE, color: c.settings.color, icon }
          : p.settings;
        const next = { ...p, name: c.name?.trim() || p.name, settings, updated_at: now() };
        this.put("project", next, machine);
        if (settings.auto_pull && !p.settings.auto_pull) this.after(600, () => this.demoPull(c.project, machine));
        return { type: "ok" };
      }
      case "project.pull": {
        const result = this.demoPull(c.project, machine);
        return result ? { type: "pulled", ...result } : notFound("project");
      }
      case "project.cleanup": {
        // The daemon's checks, as far as the demo knows: busy threads and dirty worktrees stay.
        if (!this.get<Project>("project", c.project)) return notFound("project");
        const report: CleanupReport = { removed: [], kept: [] };
        for (const m of [...this.records.values()]) {
          const t = m.entity;
          if (t.kind !== "thread" || t.project !== c.project || !t.worktree || t.worktree.removed_at !== null) continue;
          if (t.inbox.settle?.state !== "settled" && t.archived_at === null) continue;
          if (t.status !== "idle" && t.status !== "error") report.kept.push({ thread: t.id, reason: "busy" });
          else if (this.dirtyWorktrees.has(t.id)) report.kept.push({ thread: t.id, reason: "local_changes" });
          else {
            this.patchThread(t.id, { worktree: { ...t.worktree, removed_at: now() } });
            report.removed.push(t.id);
          }
        }
        return { type: "cleaned", ...report };
      }
      case "terminal.open": {
        const tid = id("trm_");
        const p = c.project ? this.get<Project>("project", c.project) : undefined;
        const th = c.thread ? this.thread(c.thread) : undefined;
        const cwd = th?.cwd ?? p?.path ?? this.machines.get(machine)?.info?.home ?? "/";
        const term: Terminal = { id: tid, project: c.project ?? null, thread: c.thread ?? null, cwd, title: c.command ?? "zsh", status: "running", exit_code: null, cols: c.cols, rows: c.rows, created_at: now() };
        this.put("terminal", term, machine);
        const out = (s: string) => this.emit({ type: "delta", machine, delta: { type: "terminal", terminal: tid, data: b64(s) } });
        this.after(200, () => {
          if (c.command) {
            out(`\x1b[2m$ ${c.command}\x1b[0m\r\n`);
            out("Opening the browser to log in…\r\nIf it doesn't open, visit \x1b[4mhttps://claude.ai/oauth/device\x1b[0m and enter \x1b[1mWXYZ-2345\x1b[0m\r\n");
          } else out(`\x1b[2mroll demo shell · ${cwd}\x1b[0m\r\n$ `);
        });
        // The demo's login "completes" on its own; the daemon checks the providers again when a
        // terminal exits while one is logged out (`terminals.rs`), so the machine shows it.
        const bin = c.command?.split(" ")[0];
        if (bin && (this.allProviders.get(machine) ?? this.machines.get(machine)?.info?.providers ?? []).some((p) => p.auth === "missing" && p.id.replace(/^acp:/, "") === bin)) {
          this.after(4000, () => {
            if (!this.records.has(`terminal:${tid}`)) return;
            out("\r\n\x1b[32m✓\x1b[0m Logged in.\r\n");
            this.put("terminal", { ...term, status: "exited", exit_code: 0 }, machine);
            this.logIn(machine, (p) => p.id.replace(/^acp:/, "") === bin);
          });
        }
        return { type: "created", id: tid };
      }
      case "terminal.input": {
        const m = this.records.get(`terminal:${c.terminal}`);
        if (!m) return notFound("terminal");
        const text = atobSafe(c.data).replace(/\r/g, "\r\n$ ");
        this.emit({ type: "delta", machine: m.machine, delta: { type: "terminal", terminal: c.terminal, data: b64(text) } });
        return { type: "ok" };
      }
      case "terminal.resize":
        return { type: "ok" };
      case "terminal.close":
        this.remove("terminal", c.terminal, null);
        return { type: "ok" };
      case "terminal.scrollback":
        if (c.terminal.startsWith("trm_fleet_")) return { type: "scrollback", data: b64("roll@sandbox:~$ cargo test --workspace\r\n   Compiling api v0.1.0 (/home/roll/api)\r\n    Finished `test` profile in 41.20s\r\n     Running unittests src/lib.rs\r\n\r\ntest billing::rounds_up ... FAILED\r\ntest queue::lands_in_order ... ok\r\n\r\ntest result: FAILED. 41 passed; 1 failed\r\n") };
        return { type: "scrollback", data: "" };
      case "disk.look":
        return { type: "disk_found", items: this.diskItems(machine) };
      case "disk.clear": {
        const gone = this.diskItems(machine).filter((i) => !i.in_use && c.paths.includes(i.path));
        const freed = gone.reduce((n, i) => n + i.bytes, 0);
        this.freed.set(machine, (this.freed.get(machine) ?? 0) + freed);
        return { type: "disk_cleared", freed };
      }
      case "provider.refresh":
        this.logIn(machine, () => true);
        return { type: "ok" };
      case "machine.configure": {
        const m = this.machines.get(machine);
        if (!m?.info) return notFound("machine");
        const error = settingsError(c.settings);
        if (error) return { type: "error", code: "invalid", message: error };
        const all = this.allProviders.get(machine) ?? m.info.providers;
        const fileEnv = Object.fromEntries((m.info.settings?.providers ?? []).map((p) => [p.id, p.env]));
        const config = demoConfig(m.info.home, all, c.settings, fileEnv);
        const endpoints = m.info.settings?.endpoints ?? [];
        const gateway = m.info.settings?.gateway;
        const registry = m.info.settings?.registry ?? [];
        const next = { ...m, info: { ...m.info, providers: withEndpoints(config.providers, endpoints), settings: config.settings && { ...config.settings, endpoints, registry, ...(gateway ? { gateway } : {}) } } };
        this.machines.set(machine, next);
        this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
        return { type: "ok" };
      }
      // Endpoints as the daemon keeps them: the demo can't open a sealed key (nothing can but the
      // daemon), so it only notes that one is set.
      case "endpoint.set": {
        const m = this.machines.get(machine);
        if (!m?.info?.settings) return notFound("machine");
        const checked = checkEndpoint(c.endpoint);
        if ("error" in checked) return { type: "error", code: "invalid", message: checked.error };
        const all = this.allProviders.get(machine) ?? m.info.providers;
        for (const p of checked.spec.providers ?? []) {
          if (!all.some((x) => x.id === p)) return { type: "error", code: "invalid", message: `no provider ${p} on this machine` };
          const why = incompatible(p, checked.spec.kind);
          if (why) return { type: "error", code: "invalid", message: `${why}: use an endpoint it speaks or CLIProxyAPI` };
        }
        if (checked.spec.key_ref && c.key?.type === "set") return { type: "error", code: "invalid", message: "an endpoint's key is sealed or a 1Password reference, not both" };
        const list = m.info.settings.endpoints ?? [];
        const old = list.find((e) => e.id === checked.spec.id);
        if (!old && list.length >= 32) return { type: "error", code: "invalid", message: "a machine has at most 32 endpoints" };
        const kept = old?.key === "sealed" ? "sealed" : "none";
        const key = checked.spec.key_ref ? "reference" : c.key?.type === "set" ? "sealed" : c.key?.type === "clear" ? "none" : kept;
        const next: EndpointInfo = { ...checked.spec, key, models: demoModels(checked.spec.kind), checked_at: now() };
        this.layEndpoints(machine, setEndpoint(list, next));
        return { type: "ok" };
      }
      case "endpoint.remove": {
        const m = this.machines.get(machine);
        const list = m?.info?.settings?.endpoints ?? [];
        if (!list.some((e) => e.id === c.endpoint)) return notFound("endpoint");
        this.layEndpoints(machine, list.filter((e) => e.id !== c.endpoint));
        return { type: "ok" };
      }
      case "gateway.configure":
      case "gateway.key":
      case "gateway.client.issue":
      case "gateway.client.revoke":
      case "gateway.client.limits":
      case "gateway.test":
      case "gateway.remove":
      case "gateway.status":
      case "gateway.usage":
      case "gateway.log":
      case "gateway.log.body":
      case "gateway.signin.start":
      case "gateway.signin.finish":
      case "gateway.signin.status":
      case "gateway.signin.cancel":
      case "gateway.account.remove":
      case "gateway.account.pause":
      case "gateway.restart":
      case "gateway.export":
      case "gateway.import":
        // `command` hands these to the demo gateway before they get here.
        return { type: "error", code: "internal", message: "the demo's gateway answers gateway commands" };
      // roll's relay sends these from roll secrets; the demo has no relay.
      case "gateway.upstream_key":
      case "endpoint.key":
        return { type: "error", code: "invalid", message: "endpoint.key comes from roll's relay only" };
      case "bot.start":
        return { type: "error", code: "invalid", message: "bot.start comes from roll's relay only" };
      case "bot.lower":
        return { type: "error", code: "invalid", message: "bot.lower comes from roll's relay only" };
      case "pool.setup":
      case "pool.settings":
      case "pool.status":
      case "pool.signin.start":
      case "pool.signin.finish":
      case "pool.signin.status":
      case "pool.signin.cancel":
      case "pool.account.set":
      case "pool.account.remove":
      case "pool.client":
      case "pool.client.revoke":
      case "pool.cooldown.reset":
      case "pool.remove":
        return { type: "error", code: "invalid", message: "the pool's commands come from roll's relay only" };
      case "forward.listen":
      case "forward.close":
        return { type: "error", code: "invalid", message: "forwarded ports come from roll's relay only" };
      case "endpoint.check": {
        const e = this.machines.get(machine)?.info?.settings?.endpoints?.find((x) => x.id === c.endpoint);
        if (!e) return notFound("endpoint");
        if (e.kind === "custom") return { type: "endpoint_checked", ok: false, models: 0, ms: 0, error: "a custom endpoint doesn't list models: add them as custom models" };
        return { type: "endpoint_checked", ok: true, models: (e.models ?? []).length, ms: 140 };
      }
      // The ACP registry as a daemon lists, installs and removes it (`registry.rs`).
      case "registry.list": {
        const m = this.machines.get(machine);
        if (!m?.info?.settings) return notFound("machine");
        const all = this.allProviders.get(machine) ?? m.info.providers;
        const installed = m.info.settings.registry ?? [];
        const agents = DEMO_REGISTRY.map(({ same, ...a }): RegistryAgent => {
          const mine = installed.find((i) => i.id === a.id);
          const offered = mine?.provider ?? [`acp:${a.id}`, ...(same ?? [])].find((id) => all.some((p) => p.id === id && p.installed));
          return { ...a, installed: mine?.version, offered };
        });
        return { type: "registry", agents, fetched_at: now() - 90_000 };
      }
      case "registry.install": {
        const m = this.machines.get(machine);
        if (!m?.info?.settings) return notFound("machine");
        const a = DEMO_REGISTRY.find((x) => x.id === c.agent);
        if (!a) return { type: "error", code: "not_found", message: `the ACP registry has no agent ${c.agent}` };
        const all = this.allProviders.get(machine) ?? m.info.providers;
        const installed = m.info.settings.registry ?? [];
        if (installed.some((i) => i.id === a.id)) return { type: "ok" };
        if (!a.installable) return { type: "error", code: "provider", message: `installing ${a.name}: ${a.name} needs uv on this machine's PATH` };
        const other = [`acp:${a.id}`, ...(a.same ?? [])].find((id) => all.some((p) => p.id === id && p.installed));
        if (other) return { type: "error", code: "conflict", message: `${a.name} is on this machine already, as the provider ${other}` };
        const p: ProviderInfo = {
          id: `acp:${a.id}`,
          name: a.name,
          installed: true,
          version: a.version,
          auth: "unknown",
          detail: "Signs in with: Log in",
          models: [],
          update_required: [],
          capabilities: { steer: false, fork: false, rollback: false, plan_mode: true, images: true, subagents: false, mode_switch: true },
        };
        const entry: RegistryInstalled = { id: a.id, version: a.version, provider: p.id, kind: a.kinds?.[0] ?? "binary", installed_at: now() };
        this.layRegistry(machine, [...all, p], [...installed, entry]);
        return { type: "ok" };
      }
      case "registry.remove": {
        const m = this.machines.get(machine);
        const installed = m?.info?.settings?.registry ?? [];
        const gone = installed.find((i) => i.id === c.agent);
        if (!m?.info || !gone) return { type: "error", code: "not_found", message: `${c.agent} wasn't installed from the ACP registry on this machine` };
        const all = (this.allProviders.get(machine) ?? m.info.providers).filter((p) => p.id !== gone.provider);
        this.layRegistry(machine, all, installed.filter((i) => i.id !== c.agent));
        return { type: "ok" };
      }
    }
  }

  /** A machine's providers and registry installs replaced, as its daemon's `hello` would say them. */
  private layRegistry(machine: MachineId, all: ProviderInfo[], registry: RegistryInstalled[]) {
    const m = this.machines.get(machine);
    if (!m?.info?.settings) return;
    this.allProviders.set(machine, all);
    const s = m.info.settings;
    const data = `${m.info.home}/.local/share/roll/agent`;
    const bases = all.map(
      (p) =>
        s.providers.find((b) => b.id === p.id) ?? {
          id: p.id,
          name: p.name,
          binary: `${data}/acp/tools/${p.id.slice(4)}/${p.version}/${m.info!.os === "macos" ? "darwin" : m.info!.os}-${m.info!.arch}/${p.id.slice(4)}`,
          args: 1,
          env: [],
        },
    );
    const providers = withEndpoints(offeredProviders(all, s.set), s.endpoints ?? []);
    const next = { ...m, info: { ...m.info, providers, settings: { ...s, providers: bases, registry } } };
    this.machines.set(machine, next);
    this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
  }

  /** A machine's endpoints replaced, and its providers as the daemon would report them. */
  private layEndpoints(machine: MachineId, endpoints: EndpointInfo[], emit = true) {
    const m = this.machines.get(machine);
    if (!m?.info?.settings) return;
    const all = this.allProviders.get(machine) ?? m.info.providers;
    const providers = withEndpoints(offeredProviders(all, m.info.settings.set), endpoints);
    const next = { ...m, info: { ...m.info, providers, settings: { ...m.info.settings, endpoints } } };
    this.machines.set(machine, next);
    if (emit) this.emit({ type: "machine", cursor: ++this.cursor, machine: next });
  }
}

const notFound = (what: string): Reply => ({ type: "error", code: "not_found", message: `no such ${what}` });

const isGateway = (c: Command): c is Extract<Command, { type: `gateway.${string}` }> => c.type.startsWith("gateway.");

/** An SVG as a `data:` URL, as the daemon sends a project's logo. */
const svgUrl = (svg: string) => `data:image/svg+xml;base64,${btoa(svg)}`;

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "")
    .slice(0, 40);

function b64(s: string) {
  const bytes = new TextEncoder().encode(s);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
}

function atobSafe(s: string) {
  try {
    const bin = atob(s);
    return new TextDecoder().decode(Uint8Array.from(bin, (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}

function demoDir(path: string): FsEntry[] {
  const dirs: Record<string, string[]> = {
    "/Users/ada": ["roll", "web", "notes", "scratch", ".config"],
    "/home/roll": ["infra", "cache"],
  };
  const names = dirs[path.replace(/\/$/, "")] ?? ["src", "docs", "tests"];
  return [...names.map((name) => ({ name, dir: true, size: 0 })), { name: "README.md", dir: false, size: 1204 }];
}

