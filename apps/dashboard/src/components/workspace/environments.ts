import { SERVICE_NAME, type EnvironmentPut, type Service } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import type { PreviewSettings } from "@/lib/previews-api";
import type { Environment as Kept } from "@/lib/secrets-api";
import { envName } from "../resource/service/words";
import type { May } from "./may";

/** Where roll's MCP gateway runs its servers. rolld lets nothing else have it (docs/apps/README.md, "The mcp environment"). */
const GATEWAYS = "mcp";
/** A project's apps, without the servers of the MCP gateway: what runs in those is the gateway's to change. */
export const appsOf = (services: readonly Service[]) => services.filter((s) => !has(s, GATEWAYS));
/** Without those of previews, which come and go by themselves. */
const own = (app: Service) => app.environments.filter((e) => !e.ephemeral);
export const has = (app: Service, env: string) => app.environments.some((e) => e.name === env);

export type Place = {
  name: string;
  apps: Service[];
  /** The ones of them that nothing was ever deployed to there. */
  waits: Service[];
  /** What Secrets keeps by the same name: its values are what the apps get. */
  kept?: Kept;
};
/** Those nearly every project has come first, then the rest by name. */
const FIRST = [PRODUCTION, "staging", "development"];
const place = (name: string) => (FIRST.includes(name) ? FIRST.indexOf(name) : FIRST.length);
export const inOrder = (names: Iterable<string>) => [...new Set(names)].sort((a, b) => place(a) - place(b) || a.localeCompare(b, undefined, { numeric: true }));
/** Every environment there is, once: the apps' and those of Secrets. */
export function environmentsOf(services: readonly Service[], secrets: readonly Kept[] = []): Place[] {
  const apps = appsOf(services);
  return inOrder([PRODUCTION, ...secrets.map((k) => k.slug), ...apps.flatMap(own).map((e) => e.name)]).flatMap((name) => {
    const inIt = apps.filter((a) => own(a).some((e) => e.name === name));
    const kept = secrets.find((k) => k.slug === name);
    return inIt.length || kept ? [{ name, apps: inIt, waits: inIt.filter((a) => own(a).some((e) => e.name === name && !e.latest && !e.active)), kept }] : [];
  });
}

/** What's wrong with a name for one, if anything (crates/apps-control's `check_name`, and what's taken by others). */
export function wrongName(name: string): string | undefined {
  if (!SERVICE_NAME.test(name)) return "Small letters, digits and dashes, up to 32";
  if (name === GATEWAYS) return "roll keeps that name for MCP servers";
  if (name.startsWith("pv-")) return "Names with pv- are for previews";
}

/** Which of a linked kind there's a copy of for each environment (docs/apps/README.md, "An environment's own data"). */
const COPIED = ["postgres", "redis", "nosql", "search", "bucket", "stream", "queue"];
const dataOf = (app: Service) => (app.links ?? []).filter((l) => l.kind !== "service");
const fromCode = (app: Service) => app.source.kind === "repo" || app.source.kind === "git";
export const anyCode = (apps: readonly Service[]) => apps.some(fromCode);

/** Whether somebody may make one in an app. A developer's rights don't reach a new one where an app has data: rolld refuses that. */
export function makes(app: Service, may: May, env: string): boolean {
  const key = `service:${app.id}`;
  return may.on(key, "write", env) || (!dataOf(app).length && own(app).some((e) => e.name !== PRODUCTION && may.on(key, "write", e.name)));
}

export type Ask = { name: string; branch: string; /** Whose variables it starts with. */ from?: string };
const keyOf = (l: { kind: string; ref: string }) => `${l.kind}:${l.ref}`;
/** What apps keep data in, by the canvas's keys. */
export const dataKeys = (apps: readonly Service[]) => new Set(apps.flatMap(dataOf).map(keyOf));
/** What an app is sent for it. `apart`: without what it would share with Production. `copies`: the protected ones that are copied with everything in them. */
export const bodyOf = (app: Service, { branch, from }: Ask, apart = false, copies: readonly string[] = []): EnvironmentPut => ({
  ...(branch && fromCode(app) && { branch }),
  ...(from && has(app, from) && { variables_from: from }),
  // With data of its own, rolld leaves out what there's no copy of.
  ...(apart && { data: "branch" as const }),
  // Its apps share one copy, which the first of them makes: each says it.
  ...(copies.some((k) => dataKeys([app]).has(k)) && { copies: copies.filter((k) => dataKeys([app]).has(k)) }),
});

/** What a project's previews copy and mask. rolld makes a new environment's copies by the same rule. */
export type Rule = Pick<PreviewSettings, "data" | "resources" | "masking" | "empty_environments">;
/** `masked`: all of it, and what looks like people's data masked. `part`: some of the rows, masked as well. */
export type How = "masked" | "part" | "unmasked" | "empty";
/** How one is copied, or that the rule leaves it out. `null`: there's no such rule here, so nothing masks. Undefined while that isn't known. */
function copyOf({ kind, ref }: { kind: string; ref: string }, rule: Rule | null | undefined): How | "left" | undefined {
  if (rule === undefined) return;
  const mode = rule ? (rule.resources[keyOf({ kind, ref })] ?? rule.data) : "branch";
  // roll-previews' `mode_of`: a kind that hasn't the way asked for isn't copied at all.
  if (mode === "skip" || (mode === "subset" && kind !== "postgres") || (mode === "schema" && !["postgres", "nosql", "stream", "queue"].includes(kind))) return "left";
  // Messages waiting in a queue are never copied.
  if (mode === "schema" || kind === "queue") return "empty";
  if (!rule || !["postgres", "nosql", "search"].includes(kind)) return "unmasked";
  return mode === "subset" ? "part" : "masked";
}

/** Protected, so it starts empty. */
export type Guarded = {
  key: string;
  what: string;
  /** Whoever looks may have everything in it copied. */
  may: boolean;
  /** What looks like people's data is masked in a copy. */
  masked: boolean;
  /** The project's own people don't open it by their role here. */
  elsewhere?: boolean;
  /** Those that use it. */
  apps: Service[];
};
export type Data = {
  guarded: Guarded[];
  /** Each gets a copy, which all apps of the environment share. `kept`: how many columns somebody chose to leave unmasked. */
  copied: { what: string; how?: How; kept: number }[];
  /** Not there for an app: by the project's rule, or as it can't be copied and the app has other data too. */
  left: { app: string; what: string; rule: boolean }[];
  /** All of an app's data can't be copied: it would use Production's. */
  shared: { id: string; app: string; what: string[] }[];
};
/** What happens with the data of the apps that get it. `nameOf`: a card's name, by its key. `there`: what the environment has its own of already. */
export function dataFor(apps: readonly Service[], nameOf: (key: string) => string | undefined, rule?: Rule | null, there: ReadonlySet<string> = new Set()): Data {
  const out: Data = { guarded: [], copied: [], left: [], shared: [] };
  const name = (l: { kind: string; ref: string }) => nameOf(keyOf(l)) ?? l.ref;
  const links = apps.flatMap((app) => dataOf(app).map((l) => ({ ...l, app: app.name, key: keyOf(l) })));
  const empty = rule?.empty_environments ?? [];
  for (const l of COPIED.flatMap((kind) => links.filter((l) => l.kind === kind))) {
    const how = copyOf(l, rule);
    // Of a queue nothing in it is copied anyway.
    const guard = how !== "empty" && empty.find((e) => e.resource === l.key);
    if (how === "left") out.left.push({ app: l.app, what: name(l), rule: true });
    else if (links.find((o) => o.key === l.key) !== l) continue;
    else if (guard) {
      if (!there.has(l.key)) out.guarded.push({ key: l.key, what: nameOf(l.key) ?? guard.name, may: guard.may_copy, masked: how === "masked", apps: apps.filter((a) => dataKeys([a]).has(l.key)) });
    } else out.copied.push({ what: name(l), how, kept: Object.values(rule?.masking[l.key] ?? {}).filter((m) => m === "keep").length });
  }
  for (const app of apps) {
    const all = dataOf(app);
    const alone = all.filter((l) => !COPIED.includes(l.kind)).map(name);
    if (alone.length && alone.length === all.length) out.shared.push({ id: app.id, app: app.name, what: alone });
    else out.left.push(...alone.map((what) => ({ app: app.name, what, rule: false })));
  }
  return out;
}

type Live = NonNullable<Service["environments"][number]["active"]>;
export type Promotion = { /** What runs in the one, and goes. */ next?: Live; /** What runs in the other now. */ now?: Live; /** Why it can't go. */ why?: string; /** The same code runs in both. */ same: boolean };
/** What putting an app's `from` live in `to` would do. */
export function promotionOf(app: Service, from: string, to: string, may: May): Promotion {
  const [one, other] = [from, to].map((n) => own(app).find((e) => e.name === n));
  const next = one?.active ?? undefined;
  const now = other?.active ?? undefined;
  const same = !!next?.revision && next.revision === now?.revision;
  const why = !next
    ? `Nothing runs in ${envName(from)}`
    : !other
      ? `Has no ${envName(to)}`
      : !may.deploys(`service:${app.id}`, to)
        ? "You may not deploy there"
        : other.frozen
          ? "Deploys there are stopped"
          : other.attention?.includes("paused")
            ? "It's paused there"
            : undefined;
  return { next, now, why, same };
}
export type Way = { from: string; to: string; /** Towards Production, as most goes. */ up: boolean };
/** Where what runs in an environment may go: to Production, or as near to it as this person may deploy. Those that only go the other way come last. */
export function promotes(services: readonly Service[], may: May): Way[] {
  const apps = appsOf(services);
  const names = environmentsOf(services).map((p) => p.name);
  return names
    .flatMap((from, i) => {
      const goes = (to: string) => to !== from && apps.some((a) => !promotionOf(a, from, to, may).why);
      const up = names.slice(0, i).find(goes);
      const to = up ?? names.find(goes);
      return to ? [{ from, to, up: !!up }] : [];
    })
    .sort((a, b) => +b.up - +a.up);
}
