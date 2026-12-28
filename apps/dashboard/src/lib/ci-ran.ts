/**
 * What ran on roll's machines this month (`GET /v1/code/ci/repos`, docs/code/http-api.md): Home's CI
 * part, a repository's card on a canvas and that card's page. Nothing is asked of GitHub for it.
 */
import type { RepoActions } from "./code-api";
import { agoMs } from "./time";
import type { Look } from "./look";
import type { ResourceView } from "./workspace-resources";

export interface CiRepo {
  /** Its name on GitHub. */
  repo: string;
  /** Whose it is on roll. */
  owner: string;
  /** Jobs, now. */
  running: number;
  /** This month (UTC), of 2 vCPU, as the plan counts its free ones. */
  minutes: number;
  /** Null for those who don't manage the owner. */
  price_nanos: number | null;
  /** To ten minutes; null: its first job is still running. */
  last_at: number | null;
  days: { day: string; minutes: number }[];
}
export interface CiRan {
  /** roll has machines for it here. */
  available: boolean;
  /** The GitHub accounts of the caller's owners, and whether their jobs run here. */
  accounts: { account: string; owner: string; on: boolean }[];
  repos: CiRepo[];
}
export const CI_RAN = "/v1/code/ci/repos";
/** A CI minute on 2 vCPUs and 8 GB, in dollars ($0.0006 a vCPU-minute, crates/roll-billing/src/ci.rs). */
export const CI_MINUTE = 0.0012;

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
/** A repository's own part of it, and who it belongs to on roll, also when nothing of it ran yet. */
export function ciOf(ran: CiRan | undefined, repo: string): { ran?: CiRepo; owner?: string } {
  const its = ran?.repos.find((r) => same(r.repo, repo));
  return { ran: its, owner: its?.owner ?? ran?.accounts.find((a) => same(a.account, repo.split("/")[0]))?.owner };
}

/** What a repository's address is on GitHub, as GitHub calls it: `acme/web`. */
export const onGithub = (url: string | null | undefined) => /\bgithub\.com[/:]([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$/i.exec(url ?? "")?.[1];

/** "1,240", and "0.4" while there's less than ten of them. */
export const minutesSaid = (n: number) => n.toLocaleString("en-US", { maximumFractionDigits: n < 10 ? 1 : 0 });
export const jobsSaid = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "job" : "jobs"}`;

/** How a repository's CI stands, from what ran, and from GitHub (`actions`) where nothing did. */
export function ciLook(ran: CiRepo | undefined, actions?: RepoActions): Look | undefined {
  if (ran?.running) return { says: `${jobsSaid(ran.running)} running`, short: `${ran.running.toLocaleString("en-US")} running`, tone: "busy" };
  if (actions?.pull) return { says: "Its pull request isn't merged yet", short: "Not merged yet", tone: "quiet", go: { says: `Merge #${actions.pull.number}`, href: actions.pull.url } };
  if (ran || (actions?.on && actions.here > 0)) return { says: "On roll", tone: "good" };
  return actions && { says: "Not on roll yet", tone: "quiet" };
}

/** Its card: there for as long as somebody has it on a canvas, whether anything ran or not. */
export function ciView(repo: string, ran?: CiRepo): ResourceView {
  return {
    kind: "ci",
    ref: repo,
    name: repo.split("/").pop()!,
    sub: repo,
    state: "online",
    stateLabel: "",
    look: ciLook(ran),
    meta: "",
    stats: ciStats(ran),
    facts: [],
  };
}
export const ciStats = (ran: CiRepo | undefined): ResourceView["stats"] => [
  ["minutes", minutesSaid(ran?.minutes ?? 0)],
  ["running", String(ran?.running ?? 0)],
  ...(ran?.last_at ? [["last ran", agoMs(ran.last_at)] as [string, string]] : []),
];
