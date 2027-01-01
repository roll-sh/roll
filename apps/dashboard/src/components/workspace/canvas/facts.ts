import type { Logo } from "@/lib/logos";
import { toneOf } from "@/lib/look";
import { agoMs } from "@/lib/time";
import { KIND_BLURB, KIND_LABEL, type ResourceView } from "@/lib/workspace-resources";
import type { CardKind } from "../../resource/page";
import { secretsSay, type SecretsSummary } from "../secrets-say";
import { trouble } from "../trouble";
import { sentence } from "../../resource/service/words";
import type { Card } from "./cards";
import { GRID, type Size } from "./geometry";

export type Tone = "ok" | "idle" | "busy" | "bad" | "waiting";
/** What a card says: only what the products' own lists say today, and nothing that has to be guessed. */
export type Says = {
  key: string;
  kind: CardKind;
  logo?: Logo;
  name: string;
  /** Beside the name; the secrets' card is only called that. */
  what?: string;
  sub: string;
  /** All of an address `sub` says in short. */
  at?: string;
  /** The one number that matters, and what it is. */
  figure?: [value: string, unit: string];
  /** A line of what else is known, where nothing is drawn. */
  line?: string;
  branches?: { name: string; from: number | null }[];
  /** Part of what it may hold. */
  filled?: { share: number; line: string };
  envs?: { slug: string; name: string; secrets: number; protected: boolean }[];
  tone: Tone;
  state: string;
  /** Why nobody can say more of how it is, for whoever points at it. */
  why?: string;
  note?: string;
  /** What's wrong beside a state that's fine: an app that runs, and whose last deploy failed. */
  wrong?: string;
  toDeploy: boolean;
  /** Its product hasn't got it any more: all that's left is its card. */
  gone?: boolean;
  /** That's certain, so its card is only in the way. */
  over?: boolean;
  /** Only here until it's made: asked for, being made, or refused. */
  staged?: "staged" | "creating" | "failed";
  /** It's made, and couldn't be put in the project. */
  made?: boolean;
};

export const cardWidth = GRID * 11;
/** One step taller with branches to show. */
export const sizeOf = (s: Says): Size => ({ w: cardWidth, h: GRID * (s.branches ? 6 : 5) });

const tones = { online: "ok", idle: "idle", starting: "busy", failed: "bad", missing: "bad", off: "idle", closed: "idle" } as const;
/** The dot a card has for how its page's top row says it. */
const dots = { good: "ok", quiet: "idle", busy: "busy", bad: "bad" } as const;
const many = (n: string, one: string, more = one + "s") => `${n} ${n === "1" ? one : more}`;
const count = (n: string, one: string, more = one + "s"): [string, string] => [n, n === "1" ? one : more];
const join = (...parts: (string | false | undefined)[]) => parts.filter(Boolean).join(" · ");

function about(v: ResourceView): Pick<Says, "figure" | "line" | "branches" | "filled" | "note"> {
  const stat = (name: string) => v.stats.find(([k]) => k === name)?.[1] ?? "";
  const known = (name: string) => (stat(name) === "—" ? "" : stat(name));
  const on = v.state === "online";
  switch (v.kind) {
    case "postgres": {
      const branches = v.holds && "branches" in v.holds && v.holds.branches.length > 1 ? v.holds.branches : undefined;
      const connected = on ? many(stat("connections"), "connection") : "";
      return {
        figure: known("storage") ? [stat("storage"), "stored"] : undefined,
        ...(branches ? { branches, note: connected || undefined } : { line: connected }),
      };
    }
    case "redis": {
      const holds = v.holds && "of" in v.holds ? v.holds : undefined;
      if (!holds || holds.used === null) return { figure: [stat("limit"), "at most"] };
      return { figure: [stat("memory"), "of " + stat("limit")], filled: { share: Math.min(1, holds.used / holds.of), line: known("keys") && many(stat("keys"), "key") } };
    }
    case "sqlite":
    case "mysql":
      return { figure: [stat("size"), "stored"], line: v.used ? "Used " + agoMs(v.used) : "Not used yet" };
    case "bucket":
      return { figure: [stat("size"), "stored"], line: many(stat("objects"), "object") };
    case "stream":
      return { figure: count(stat("topics"), "topic"), line: many(stat("partitions"), "partition") };
    case "queue":
      return { figure: count(stat("messages"), "message"), line: join(many(stat("queues"), "queue"), on && many(stat("connections"), "connection")) };
    case "search":
      return { figure: count(stat("documents"), "document"), line: join(many(stat("indexes"), "index", "indexes"), stat("stored")) };
    case "nosql":
      return { figure: [stat("storage"), "stored"], line: on ? many(stat("connections"), "connection") : "" };
    case "repo":
      return { figure: count(stat("pull requests"), "pull request"), line: many(stat("issues"), "open issue"), note: v.meta };
    case "mcp_upstream":
      return { figure: count(stat("tools"), "tool"), line: stat("calls carry") === "each sign-in" ? "With each person's sign-in" : "With the project's key" };
    case "ci":
      return { figure: [stat("minutes"), "min this month"], line: stat("last ran") ? "Last ran " + stat("last ran") : stat("running") === "0" ? "No jobs yet" : "Its first jobs are running" };
    case "service":
      return { figure: [stat("memory"), stat("CPU")], line: v.live ? join("Deployed " + agoMs(v.live.at), v.live.revision?.slice(0, 7)) : v.state === "starting" ? "" : "Not deployed yet" };
    case "tasks":
      return { figure: known("functions") ? count(stat("functions"), "function") : undefined, line: KIND_BLURB.tasks };
  }
}

/** When it last ran: its address is only a long id. Until that's heard the line keeps its place, so the name doesn't move. */
function ran(v: ResourceView, unasked: boolean) {
  const last = v.stats.find(([k]) => k === "last run")?.[1];
  return last ? "Ran " + last : unasked ? "\u00a0" : "";
}

/** An address without the name and the password in it: a card's line, and what its menu copies for whoever may not see them. */
export const address = (sub: string) => sub.replace(/^\w+:\/\/([^@/]*@)?/, "");

/** How many letters of an address there's room for beside a card's number. */
const ROOM = 21;
/** An address as short as it's still told by: an engine's name without it, the others' without the port, and a long one without its middle. */
export function short({ kind, sub }: Pick<ResourceView, "kind" | "sub">) {
  if (kind === "search" || kind === "nosql") return sub.split(" · ")[0];
  if (kind !== "redis" && kind !== "sqlite" && kind !== "mysql" && kind !== "stream" && kind !== "queue" && kind !== "bucket") return address(sub);
  const host = address(sub).replace(/[:/?].*$/, "");
  if (host.length <= ROOM || !/^[\w-]+(\.[\w-]+){2,}$/.test(host)) return host;
  const end = host.split(".").slice(-2).join(".");
  const start = host.slice(0, Math.max(8, ROOM - end.length));
  return `${start.includes(".") ? start.slice(0, start.lastIndexOf(".")) : start}…${end}`;
}

export function saysOf(card: Card, secrets: SecretsSummary | null): Says | null {
  if (card.type === "secrets") {
    if (!secrets) return null;
    const { sub, state, stateLabel } = secretsSay(secrets);
    return {
      key: card.key,
      kind: "secrets",
      name: "Secrets",
      sub,
      envs: secrets.envs.map(({ slug, name, secrets, protected: locked }) => ({ slug, name, secrets, protected: locked })),
      tone: tones[state],
      state: stateLabel,
      note: secrets.envs.length > 3 ? `${secrets.envs.length - 3} more ${secrets.envs.length === 4 ? "environment" : "environments"}` : undefined,
      toDeploy: false,
    };
  }
  if (card.type === "staged") {
    const { staged: s } = card;
    const why = s.phase === "failed" ? trouble(s.error ?? "", "Something went wrong at roll.").says : undefined;
    return {
      key: card.key,
      kind: s.kind,
      name: s.name,
      what: KIND_LABEL[s.kind],
      sub: KIND_BLURB[s.kind],
      tone: s.phase === "failed" ? "bad" : s.phase === "creating" ? "busy" : "waiting",
      state: s.phase === "failed" ? (s.ref ? "Not here yet" : "Couldn't be made") : s.phase === "creating" ? (s.ref ? "Putting it here" : s.lost ? "Checking if it was made" : "Creating") : "Not made yet",
      line: why && s.ref ? `It's made, but couldn't be put here. ${why}` : why,
      made: !!s.ref,
      toDeploy: false,
      staged: s.phase,
    };
  }
  const v = card.view;
  const live = v.deployFailed === "live";
  const said = v.moved ? { line: "Another owner has it now" } : v.state === "missing" ? { line: v.over ? "It was deleted" : "It was deleted, or you can't see it" } : v.stats.length || v.kind === "tasks" ? about(v) : {};
  // Nobody was told whether its functions fail, so it doesn't say that all is well.
  const unasked = v.kind === "tasks" && v.state === "online" && !v.stats.length;
  const tone = dots[toneOf(v)];
  return {
    key: card.key,
    kind: v.kind,
    logo: v.logo,
    name: v.name,
    // A card whose resource is gone, and whose name nobody remembers, is called by its kind.
    what: v.name === KIND_LABEL[v.kind] ? undefined : KIND_LABEL[v.kind],
    sub: card.from && v.state !== "missing" ? card.from : v.moved ? v.sub : v.state === "missing" ? (v.over ? "Not found any more" : "") : v.kind === "tasks" && v.state !== "off" && v.state !== "closed" && v.state !== "idle" ? ran(v, unasked) : short(v),
    at: address(v.sub),
    ...said,
    // What's in flight, or what went wrong, says more than its numbers do.
    ...(v.attached && (tone === "busy" || tone === "bad") ? { line: sentence(v.attached), branches: undefined, filled: undefined } : {}),
    tone,
    state: v.look?.short ?? (unasked && !v.look?.why ? "" : live ? v.stateLabel.replace(" · last deploy failed", "") : v.stateLabel),
    why: v.look?.why ?? (v.look?.short ? v.look.says : v.state === "missing" ? said.line : undefined),
    note: v.note ?? ("note" in said ? said.note : undefined),
    wrong: live ? "Last deploy failed" : undefined,
    toDeploy: !!v.toDeploy?.length,
    gone: v.state === "missing",
    over: v.over,
  };
}
