/**
 * Client for roll previews (`crates/roll-previews`, docs/previews.md "HTTP contract"): a full copy
 * of a workspace project per change, with a branch of every data resource. Change both together.
 */

import type { Avatar } from "./bots-api";
import { withSession } from "./code-token";
import type { NoteRecording, ReplayData } from "./preview-recording";
import type { Lasting } from "@roll/secrets/types";

/** The image types a served picture may be (roll's `PICTURE_TYPES`): what a replay lets in as `data:`.
 * Here, not in preview-recording.ts: that module is the player, which the canvas doesn't load. */
const PICTURE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/svg+xml"];
/** The font types a served font may be (roll's `assets::font`): what a replay lets in as a `data:` font. */
const FONT_TYPES = ["font/woff2", "font/woff", "font/ttf", "font/otf", "font/collection"];
import { followScreen, type ScreenHandlers } from "./sse";
import { apiHeaders, call, onApiStatus, apiUrl, ROLL_API, type QueryOutput } from "./roll-api";
import { myMail, setMyMail } from "./previews-mail";

export const PREVIEW_STATES = ["queued", "awaiting_approval", "creating", "ready", "sleeping", "updating", "failed", "deleting"] as const;
export type PreviewState = (typeof PREVIEW_STATES)[number];

export type PreviewKind = "postgres" | "redis" | "bucket" | "nosql" | "stream" | "queue" | "tasks" | "search" | "neon";

/**
 * A preview's database from an outside provider's branch API instead of roll's Postgres (docs/previews.md, "A database
 * that isn't roll's"): a branch of Neon project `project` from branch `parent` (a `br-…` id; none: its default branch), made
 * with the API key `key` names in roll secrets (`roll://ENV/KEY`, read as whoever saved it). Refused beside a Postgres mask.
 */
export interface PreviewDatabase {
  provider: "neon";
  project: string;
  parent?: string;
  key: string;
}

export interface PreviewService {
  name: string;
  repo: string;
  /** Where it answers; empty for a worker. */
  url: string;
  /** A background process beside the web services (`roll.toml` `worker = true`): nothing to open. Left out when it isn't one. */
  worker?: boolean;
  /** `url` with the preview's access token (link access; plain otherwise): the link to open and hand out. None for a worker. */
  share_url: string | null;
  /** The changeset it should run. */
  revision: string | null;
  /** The changeset it was last deployed at. */
  deployed: string | null;
  state: "pending" | "deploying" | "running" | "sleeping" | "failed";
  error: string | null;
}

/** Another change one of the project's other repos runs at in a preview, in place of its usual
 * head (`@roll preview with acme/api#481`), followed until it lands or closes. */
export interface PreviewWith {
  /** The repo, as the preview's services name theirs. */
  repo: string;
  change: string;
  /** Its number in roll, and its host's merge request's where it's one (what people call it by). */
  number: number;
  merge_request?: number;
  /** Its head as last followed: what that repo's services run. */
  head: string;
  /** Where the change is shown. */
  url?: string;
  by: string;
  at: number;
}

/** The change of `with` that `service` runs, when its repo was paired with one. */
export function runsWith(p: { with?: PreviewWith[] }, service: { repo: string }): (PreviewWith & { label: string }) | null {
  const w = p.with?.find((x) => x.repo === service.repo);
  return w ? { ...w, label: `${w.repo}#${w.merge_request ?? w.number}` } : null;
}

export interface PreviewResource {
  kind: PreviewKind;
  /** The resource in the project it branches. */
  parent: string;
  /** The branch, once it exists. */
  ref: string | null;
  mode: "branch" | "schema" | "subset";
  state: "pending" | "ready" | "resetting" | "failed" | "deleting";
  error: string | null;
  /** Bytes the branch owns (not its parent's). */
  bytes: number;
  /** What of the parent's data the preview's code gets: `real` is production data as it is. */
  data: "none" | "masked" | "real";
}

/**
 * What to tell someone about a resource whose previews would get its data as it is (the
 * server's `data: "real"`), with the way out; `null` when they wouldn't. `masks` is what a
 * Postgres, NoSQL or search branch would have masked (its rules but `keep`, plus the columns that
 * look like people's data and have no rule, masked by default with no rules too), `null` while
 * its columns haven't been looked at: masked by default, so no note.
 */
export function unmaskedNote(kind: string, mode: ResourceRule, masks: number | null): string | null {
  // Queues and tasks never copy messages; a repo or a service holds no data to branch.
  if ((mode !== "branch" && mode !== "subset") || ["queue", "tasks", "repo", "service"].includes(kind)) return null;
  if (kind === "postgres" || kind === "nosql" || kind === "search")
    return masks === null || masks > 0 ? null : "Nothing in it looks like people's data or has a mask, so previews get its data as it is: mask what holds people's data, or use Schema only.";
  if (kind === "stream") return "Previews get its messages as they are (they can't be masked): use Schema only, or skip it.";
  return "Previews get its data as it is (it can't be masked): a seed can replace it with made-up data, or skip it.";
}

/** Why a preview has no services, and the `[preview]` roll suggests for its repo (`toml`). */
export interface NoServices {
  head: string;
  /** "no services: roll.toml has no [preview]" */
  why: string;
  suggestion: string | null;
  /** How the suggestion was detected, or why there's none. */
  suggestion_why: string | null;
}

/** The `[preview]` roll suggests for one of a project's repos (`GET …/suggest`), read on its default branch's head (`base`) by roll apps' detector. `toml` null: `why` says why there's none. */
export interface RepoSuggestion {
  repo: string;
  toml: string | null;
  why: string;
  base?: string;
}

export interface PreviewSuggestions {
  repos: RepoSuggestion[];
  /** Why there's none at all (the project's services are roll apps', or it has no repo). */
  why: string | null;
}

/** A column (or search field) of a project's Postgres, NoSQL or search resource that looks like
 * people's data and has no mask yet (`GET …/mask-suggestions`), with a rule its type and
 * constraints take. Every such resource is read, whatever its rule; the dialog shows them under
 * those on `branch`. */
export interface MaskSuggestion {
  /** `"postgres:<ref>"`, `"nosql:<ref>"` or `"search:<ref>"`, as `masking` keys it. */
  resource: string;
  path: string;
  rule: string;
  why: string;
  /** Postgres: the columns the rule is carried to (`schema.table.column`), those of the foreign
   * keys that reference this key, so they keep matching it. */
  carries?: string[];
}

export interface MaskSuggestions {
  suggestions: MaskSuggestion[];
  /** Resources whose columns weren't all read, and why: asleep (not woken for this), not read
   * within 10 s, couldn't be read, or only the first 2,000 read. */
  unread: { resource: string; why: string }[];
}

export interface PreviewCost {
  sleeping_usd_month: number;
  active_usd_hour: number;
  month_to_date_usd: number;
  /** Of `month_to_date_usd`: its browsers' and jobs' containers (screenshot runs, stories, agents' runs, seed/release/teardown). */
  runs_usd?: number;
  bytes: number;
}

/** Times are unix milliseconds. */
export interface Preview {
  id: string;
  project: string;
  slug: string;
  /** `owner/name`. */
  repo: string;
  /** `chg_…`, for a change's preview. */
  change: string | null;
  number: number | null;
  github_pr: number | null;
  branch: string | null;
  title: string;
  head: string;
  /** The earlier head the change's services still run (later pushes touched only ignored paths). */
  runs?: string | null;
  trusted: boolean;
  desired: "active" | "deleted";
  state: PreviewState;
  error: string | null;
  /** Converges that failed in a row (0 once one works); the next is attempt `attempts + 1`. */
  attempts?: number;
  /** A failed preview's next try on the backoff (ms); null while it's being tried, or otherwise. */
  next_at?: number | null;
  /** The first service's URL. */
  url: string | null;
  /** `url` with the access token, when the project's previews need a link. */
  share_url: string | null;
  /** The page the change is about (`@roll preview open /checkout`, a `Preview:` line in its description): a path of the first service's. Left out: its first page. */
  page?: string;
  /** Where Open lands when it has a `page`: `share_url` at that page. */
  open_url?: string;
  services: PreviewService[];
  resources: PreviewResource[];
  cost: PreviewCost;
  /** What the change did to the Postgres schema (`+ …`, `- …`), once read at `head`. */
  schema_changes?: string[] | null;
  /** What in `schema_changes` would hurt production when it lands (a dropped table or column, a type change, a column made NOT NULL). */
  schema_risks?: string[];
  /** Other open changes whose previews' schema changes touch the same tables: whichever lands second migrates a table the first changed. */
  schema_overlaps?: { preview: string; branch: string; tables: string[] }[];
  /** The project's release (migrations) at its last head: how long it took on this preview's data, and the run before's. */
  /** `locks`: the locks it held that made others wait, the strongest per table (`AccessExclusiveLock`…) and for how long. */
  release?: { head: string; ms: number; before_ms: number | null; locks?: { table: string; mode: string; ms: number }[] } | null;
  /** Its release rehearsed on the parents' data as it is now: asked at `head` (`ok` null while it waits), then how it went. */
  rehearsal?: { head: string; by: string; at: number; ok: boolean | null; ms: number | null; error: string | null } | null;
  /** Its recent GETs (and, with `replay_writes`, writes on copies of both previews' data) replayed against main's preview (0: no answer; `removed`/`added`: a JSON answer's top-level fields; `signed_in`: it carried the replay's sign-in's session; `exercised` false: both sides refused it, 401 or 403; `copies_error`: why it couldn't run on copies of both previews' data; `sign_in`: how `replay_login` went, never its session). */
  replay?: { head: string; by: string; at: number; ok: boolean | null; requests: { service: string; method: string; path: string; status: number; main_status: number; removed: string[]; added: string[]; signed_in?: boolean; exercised?: boolean }[]; error: string | null; copies_error?: string | null; sign_in?: { signed_in: boolean; why: string | null } | null } | null;
  /** Main's code on a copy of this head's migrated data: each page's status there and on main's (0: no answer). */
  main_on_change?: { head: string; at: number; ms: number; pages: { service: string; path: string; status: number; main_status: number }[]; error: string | null } | null;
  /** Columns the rules show more of than their database does: what it hides stayed hidden. */
  masks_kept?: { resource: string; column: string }[];
  /** Columns its branches were masked with by default: they look like people's data and no rule names them (`keep` leaves one as it is). */
  masked_by_default?: { resource: string; column: string; why: string }[];
  /** Kept past its TTL until then (epoch ms). */
  kept_until?: number | null;
  /** What its code may reach: a fork's preview is `roll` by default though the project's reach anything (`egress_forks`). */
  reaches?: "open" | "roll";
  /** The pull request a Git URL service's preview is of (roll apps' push hook). A fork's runs only at `approved_head`. */
  pull?: { number: number; url: string; fork: boolean; approved_head: string | null; approved_by: string | null };
  /** When it goes (its TTL, or a keep, running out), once that's close (a day ahead). */
  goes_at?: number | null;
  /** The project that reports a Git URL service's pull request, when another one does (the service is on both canvases; the one that has had it longest speaks). */
  reported_by?: string | null;
  /** How much the page changed since the screenshot at an earlier head (`since`). */
  visual_change?: { since: string; percent: number; phone_percent?: number | null } | null;
  /** How much its page differs from the project's preview of the default branch. */
  base_change?: { branch: string; percent: number; phone_percent: number | null; head?: string | null; load_ms?: number | null; lcp_ms?: number | null; a11y_added?: number | null; errors_added?: number | null; text?: TextDiff | null; links_added?: number | null; seo_added?: number | null; api?: TextDiff | null; api_breaking?: string[]; api_unread?: boolean; endpoints?: EndpointTime[] } | null;
  /** The project's other pages (`checks.pages`) at the latest screenshot. */
  pages?: PageCheck[];
  /** Who signs off on the change's preview as a whole, and who has at its head (the project's
   * `sign_off`; docs/previews.md, "A sign-off from the people you name"). */
  sign_off?: PreviewSignOff | null;
  /** Its visual review (`github.visual_review`): whether how its pages look against the baseline was accepted at this head. */
  visual_review?: {
    /** `refused`: someone refused a page at this head (`by`, `reason`): it fails until a new push or an accept. */
    state: "unchanged" | "changed" | "accepted" | "refused";
    branch: string;
    percent: number;
    by: string | null;
    at: number | null;
    required: boolean;
    head: string;
    /** Each page that differs (`path` `""`: the first page) and who accepted it at this head: the change is accepted once every one is. */
    /** `group`: the pages changed the same way share one (accepted together with `…/visual/accept {group}`). */
    /** `failed`: a flow's checkpoint under review because its flow failed there where main's same steps didn't, whatever its picture. */
    pages: { path: string; percent: number; by: string | null; at: number | null; unstable?: boolean; group?: string | null; refused?: { by: string; at: number; reason: string } | null; failed?: FlowFailure | null }[];
    /** Refused: why (one line). */
    reason?: string | null;
    /** Stories the change touched that the run didn't take (past its 40, or out of its time): one more entry in `pages`, at `UNTAKEN_STORIES`, accepted as not taken. */
    untaken?: number;
    /** Each of the project's flows replayed at this head. */
    flows?: FlowResult[];
    /** The other engines the flows didn't replay in at this head, and why (said, never held). */
    engines_missed?: EngineMissed[];
  } | null;
  /** It also has a phone-width screenshot. */
  phone_screenshot?: boolean;
  /** How fast its first page loaded at this head (timed with the screenshot), and at the one before. */
  page_speed?: { now: PageSpeed; before: PageSpeed | null } | null;
  /** What went wrong while that page loaded (the page's own words: shown as text only). */
  page_health?: { errors: number; first_error: string | null; failed: number; first_failed: string | null } | null;
  /** What a screen reader can't name on that page (`first`: its markup, shown as text only). */
  page_a11y?: { issues: A11yIssue[]; lang: boolean; title: boolean; seo?: PageSeo | null } | null;
  /** Its first page's own links that are broken (status 0: no answer), of those checked. */
  page_links?: { checked: number; broken: { path: string; status: number }[] } | null;
  /** Its routes (from its traces) clearly slower than main's preview's, as its holder last read them. */
  /** The project's rule for production's browser checks (`check`, `required`), when it's more than showing them. */
  browser_checks_rule?: "check" | "required" | null;
  browser_checks_read?: boolean;
  /** The project's rule for regressions against main (`check`, `required`). */
  regressions?: "check" | "required" | null;
  /** The project's rule for its release at each head (where there's a Postgres branch to rehearse on). */
  release_checks?: "check" | "required" | null;
  /** Who accepted its regressions at its head. */
  regressions_accepted?: { head: string; by: string; at: number } | null;
  /** Compared with main's preview at its head (errors; routes too with traces): until then nothing says it has no regressions. */
  regressions_compared?: boolean;
  /** The branch its change is into, when that isn't its repo's default branch: compared with that branch's preview when the project has one, else main's. */
  base_branch?: string;
  /** The changes its project's other repos run at here, in place of their usual heads, by repo. */
  with?: PreviewWith[];
  /** The keys it holds as placeholders (its egress proxy swaps each in for its hosts only), and
   * how many requests had one swapped in or were refused. Never a value. */
  /** How its head came up: when converging it started, and when each step first finished
   * (`data`, `setup`, `deploy`, `checks`, `ready`, in order). */
  timeline?: { head: string; started_at: number; steps: { step: string; at: number }[] } | null;
  /** Its open notes, counted: how many nobody has resolved, and how many of those nobody but
   * their author has said anything under. Only on a list's rows (`GET /v1/previews`), and only on
   * one with any. */
  notes?: { open: number; unanswered: number };
  /** What of it waits on the caller: only on `GET /v1/previews?for=me`'s rows. `review`: its
   * change asks them for a review of its head; `assigned` and `mentions`: how many of its open
   * notes are assigned to them, or mention them with no word of theirs after; `sign_off`: it
   * asked them to sign off at its head and they haven't. */
  waiting?: PreviewWaiting;
  intercepted?: {
    keys: { key: string; hosts: string[] }[];
    swapped: number;
    refused: number;
    /** roll apps' proxies for its services there (their own placeholders): requests filtered,
     * placeholders swapped, the latest refusals' reasons. */
    on_apps?: { requests: number; swapped: number; refused?: string[] };
  } | null;
  /** Its error groups main's preview doesn't have, as its holder last read them. */
  new_errors?: { branch: string; total: number; errors: { service: string; title: string }[] } | null;
  slower_routes?: { branch: string; routes: { name: string; count: number; p50_ms: number; main_p50_ms: number; grew?: GrewSpan | null; /** Its budget, when it's over it. */ budget_ms?: number | null }[] } | null;
  /** Earlier pushes of the change's services, still reachable (newest first), each on its own copy of the data where `own_data` names products. */
  earlier?: { service: string; revision: string; url: string; share_url: string | null; at: number; own_data?: string[] }[];
  /** Earlier pushes it no longer keeps (newest first): their links answer 410; a `startable` one starts again (`startPush`). */
  gone?: { service: string; revision: string; at: number; startable: boolean }[];
  /** Its secret values its pages serve at its head, by name and where (never the value). */
  served_secrets?: { key: string; path: string }[];
  /** It has no services at its head (the project has no roll apps services and its repos' roll.toml no [preview]): still `ready`, with its data only, and what roll suggests adding. */
  no_services?: NoServices | null;
  /** What its latest screenshot run left out: pages past a run's ten, stories it didn't take. */
  skipped?: { pages?: string[]; stories?: number; first_stories?: string[]; by_files?: boolean };
  /** Production's browser checks on this head (roll apps runs them as its deployment goes live). */
  browser_checks?: { service: string; name: string; state: "pending" | "passed" | "failed"; error: string | null; files?: { service_id: string; environment: string } | null }[];
  /** The earlier pushes' own copies of the data: how many, their bytes and a month of keeping them (in `cost`). */
  copies?: { count: number; bytes: number; usd_month: number };
  /** When its screenshot was taken (`screenshot` below), if it has one. */
  screenshot_at?: number | null;
  last_reset_at: number | null;
  last_active_at: number;
  expires_at: number | null;
  created_by: string;
  /** roll keeps it to compare the project's changes with (`checks.baseline`). */
  baseline?: boolean;
  created_at: number;
  updated_at: number;
}

export interface PreviewActivity {
  at: number;
  message: string;
}

/** Someone signed in to roll who opened a team-access preview: their handle, and when they were
 * last in it (as of their session's 5-minute recheck). */
export interface PreviewVisitor {
  who: string;
  last_at: number;
}

/** `subset`: Postgres only. */
export type ResourceRule = "branch" | "schema" | "subset" | "skip";

/** Which rows a Postgres resource's `subset` branches keep (docs/previews.md, "A subset holds every
 * foreign key"). */
export interface SubsetRule {
  /** A table without a rule: this share of its rows (10). */
  percent?: number;
  /** `"schema.table"` → `all`, `none`, `"5%"` or `"where <condition>"`. */
  tables?: Record<string, string>;
  /** `"schema.table"` → the tables whose kept rows bring its rows that reference them (without a rule
   * of its own it has no share). */
  children?: Record<string, string[]>;
}

/** What a subset would keep (`POST …/subset-estimate`, docs/previews.md "A subset's size before it
 * runs"): from the parent's statistics alone, never its rows, so an estimate that leans high. */
export interface SubsetEstimate {
  /** The most kept first. `own`: kept for its own rule (null: a `where` the planner couldn't
   * estimate, counted whole); `whole`: every row (copied without a list). */
  tables: { table: string; rows: number; own: number | null; kept: number; whole: boolean; rule: string }[];
  total: number;
  max_rows: number;
  /** `total` over `max_rows` (1 is the cap). */
  of_cap: number;
  seconds: number;
  deadline_s: number;
  over_cap: boolean;
  over_deadline: boolean;
  estimated: true;
  warnings: string[];
}

/** A subset's estimate in one line: its rows against the cap and its time against the deadline. */
export function subsetEstimateLine(e: SubsetEstimate): string {
  const n = (x: number) => x.toLocaleString("en-US");
  const share = e.of_cap * 100;
  const pct = share > 0 && share < 0.1 ? "under 0.1" : share.toFixed(share < 10 ? 1 : 0);
  const time = e.seconds < 120 ? `${e.seconds} s` : `${Math.round(e.seconds / 60)} min`;
  return `About ${n(e.total)} ${e.total === 1 ? "row" : "rows"}, ${pct}% of the ${n(e.max_rows)}-row cap; about ${time} of its ${Math.round(e.deadline_s / 60)} min.`;
}

/** A subset's rules as the settings' lines: `* = 10%` (the default share), `schema.table = rule`
 * and `schema.table = with schema.parent, schema.other` (its children). */
export function subsetLines(rule: SubsetRule | undefined): string {
  if (!rule) return "";
  return [
    ...(rule.percent !== undefined ? [`* = ${rule.percent}%`] : []),
    ...Object.entries(rule.tables ?? {}).map(([t, r]) => `${t} = ${r}`),
    ...Object.entries(rule.children ?? {}).map(([t, parents]) => `${t} = with ${parents.join(", ")}`),
  ].join("\n");
}

/** [`subsetLines`] back to the rules (`rule` null: none written), and the lines that aren't one
 *  (`bad`, said back rather than dropped); the server checks each rule. */
export function parseSubset(text: string): { rule: SubsetRule | null; bad: string[] } {
  const rule: SubsetRule = {};
  const bad: string[] = [];
  for (const line of text.split("\n").map((l) => l.trim()).filter(Boolean)) {
    const at = line.indexOf("=");
    const [table, value] = at < 0 ? ["", ""] : [line.slice(0, at).trim(), line.slice(at + 1).trim()];
    const percent = table === "*" ? Number(value.replace(/\s*%$/, "")) : 0;
    if (!table || !value || !Number.isFinite(percent)) bad.push(line);
    else if (table === "*") rule.percent = percent;
    else if (value.startsWith("with ")) {
      const parents = value.slice(5).split(",").map((p) => p.trim()).filter(Boolean);
      rule.children = { ...rule.children, [table]: [...(rule.children?.[table] ?? []), ...parents] };
    }
    else rule.tables = { ...rule.tables, [table]: value };
  }
  return { rule: Object.keys(rule).length ? rule : null, bad };
}

/** A key the database doesn't declare: `from`'s columns hold values of `to`'s, pair by pair, each side
 * `"schema.table(column[, column…])"`. */
export interface Relation {
  from: string;
  to: string;
}

/** Relations as the settings' lines, `schema.table(column) -> schema.table(column)`. */
export function relationLines(relations: Relation[] | undefined): string {
  return (relations ?? []).map((r) => `${r.from} -> ${r.to}`).join("\n");
}

/** [`relationLines`] back to relations, and the lines that aren't one (`bad`, said back rather than dropped); the
 * server checks each side's names and columns. */
export function parseRelations(text: string): { relations: Relation[]; bad: string[] } {
  const relations: Relation[] = [];
  const bad: string[] = [];
  const side = /^[^\s()]+\.[^\s()]+\s*\([^()]+\)$/;
  for (const line of text.split("\n").map((l) => l.trim()).filter(Boolean)) {
    const [from, to, ...more] = line.split(/\s*(?:->|→)\s*/);
    if (from && to && !more.length && side.test(from) && side.test(to)) relations.push({ from, to });
    else bad.push(line);
  }
  return { relations, bad };
}

/** One of `bypass_issuers`: an issuer whose CI tokens open the project's private previews. */
export type BypassIssuer = NonNullable<PreviewSettings["bypass_issuers"]>[number];

/** GitHub Actions' issuer: left without a subject, its rule opens a preview to its own repo's jobs. */
export const GITHUB_ACTIONS_ISSUER = "https://token.actions.githubusercontent.com";

/** The audience a rule has when it names none (`@roll/previews` asks for it by default). */
export const PREVIEW_OIDC_AUDIENCE = "roll-previews";

/** An "Other issuer" row as typed: `claims` is `name = pattern` pairs separated by commas. */
export interface IssuerRow {
  issuer: string;
  audience: string;
  subject: string;
  claims: string;
}

/** The switch's rule: GitHub's issuer, the default audience, no subject (each preview's own repo). */
const ownRepos = (r: BypassIssuer) => r.issuer === GITHUB_ACTIONS_ISSUER && !r.subject && (r.audience ?? PREVIEW_OIDC_AUDIENCE) === PREVIEW_OIDC_AUDIENCE && !Object.keys(r.claims ?? {}).length;

/** The rules as the form shows them: the switch ("GitHub Actions in this project's repos"), and every other rule as a row. */
export function issuerForm(rules: BypassIssuer[] | undefined): { ownRepos: boolean; rows: IssuerRow[] } {
  const all = rules ?? [];
  return {
    ownRepos: all.some(ownRepos),
    rows: all
      .filter((r) => !ownRepos(r))
      .map((r) => ({ issuer: r.issuer, audience: r.audience ?? PREVIEW_OIDC_AUDIENCE, subject: r.subject ?? "", claims: Object.entries(r.claims ?? {}).map(([k, v]) => `${k} = ${v}`).join(", ") })),
  };
}

/** A rule's meaning, whatever its order or defaults: two lists that agree are the same rules. */
const ruleKey = (r: BypassIssuer) => JSON.stringify([r.issuer, r.audience ?? PREVIEW_OIDC_AUDIENCE, r.subject ?? "", Object.entries(r.claims ?? {}).sort()]);

/** [`issuerForm`] back to `bypass_issuers` (`saved` itself when they mean the same, so nothing is
 *  saved for a form left as it was), and the claim pairs that aren't one (`bad`, said back rather
 *  than dropped). A row with no issuer is left out; the server checks the rest. */
export function issuerRules(saved: BypassIssuer[] | undefined, own: boolean, rows: IssuerRow[]): { rules: BypassIssuer[] | undefined; bad: string[] } {
  const bad: string[] = [];
  const rules: BypassIssuer[] = own ? [{ issuer: GITHUB_ACTIONS_ISSUER }] : [];
  for (const row of rows) {
    if (!row.issuer.trim()) continue;
    const claims: Record<string, string> = {};
    for (const pair of row.claims.split(",").map((p) => p.trim()).filter(Boolean)) {
      const at = pair.indexOf("=");
      const [k, v] = at < 0 ? ["", ""] : [pair.slice(0, at).trim(), pair.slice(at + 1).trim()];
      if (!k || !v) bad.push(pair);
      else claims[k] = v;
    }
    rules.push({
      issuer: row.issuer.trim(),
      ...(row.audience.trim() && row.audience.trim() !== PREVIEW_OIDC_AUDIENCE ? { audience: row.audience.trim() } : {}),
      ...(row.subject.trim() ? { subject: row.subject.trim() } : {}),
      ...(Object.keys(claims).length ? { claims } : {}),
    });
  }
  const same = (a: BypassIssuer[], b: BypassIssuer[]) => JSON.stringify(a.map(ruleKey).sort()) === JSON.stringify(b.map(ruleKey).sort());
  return { rules: same(saved ?? [], rules) ? saved : rules, bad };
}

/** A command on the change's tree: the seed, or the release. */
export interface PreviewJob {
  image: string;
  run: string;
  timeout_s?: number;
  memory_mb?: number;
  /** The seed's only: run once into a seeded base previews branch from. */
  base?: boolean;
  /** The seed's only: the files it reads (its seeded base's key). */
  inputs?: string[];
}

/** One thing that keeps `seed.base` from applying (a stop) or that its base's key leaves out (a
 * note), as roll decides it (`GET …/seed-base`): `why` is roll's reason, `code` and what it's
 * about for the dashboard's own words. */
export interface SeedBaseStop {
  /** Stops: `no_seed`, `off`, `no_data`, `kind` (its branches can't come from a base), `mode` (not
   * branched in full), `no_masked_base`, `data_at`, `no_head`. Notes: `input_missing`, `no_inputs`
   * (keyed by the command alone), `unread`. */
  code: string;
  /** `kind:ref`. */
  resource?: string;
  /** Only this repo's previews (none: every preview). */
  repo?: string;
  path?: string;
  why: string;
}

/** What would keep the project's previews from branching from a seeded base as its saved rules,
 * canvas and repos stand (docs/previews.md, "Seeded once, branched many"). No stops says nothing
 * is known to stop it, never that a preview will use it: each preview decides that. */
export interface SeedBaseCheck {
  on: boolean;
  stops: SeedBaseStop[];
  notes: SeedBaseStop[];
  repos: { repo: string; head: string | null }[];
}

/** What of a preview waits on one person (`Preview.waiting`). */
export interface PreviewWaiting {
  review: boolean;
  assigned: number;
  mentions: number;
  sign_off?: boolean;
}

/** A change's preview's sign-off: `pending` until its preview is up at `head` (nobody was asked
 * yet), `nobody` when nobody named can be asked, else `waiting` until everyone asked has signed
 * off there (`signed`). */
export interface PreviewSignOff {
  state: "pending" | "nobody" | "waiting" | "signed";
  /** The project's `sign_off` is `required`: the change can't land in roll until it's signed. */
  required: boolean;
  head: string;
  /** Everyone named, by roll handle: `at` when they signed off at this head; `not_asked` why
   * they aren't asked (its `author`, or `gone`: no member who opens the project's previews). */
  people: { name: string; at?: number; not_asked?: "author" | "gone" }[];
}

/** A note's priority, as its team said it (docs/previews.md, "Notes assigned, with a priority"). */
export type NotePriority = "urgent" | "high" | "medium" | "low";
export const NOTE_PRIORITIES: NotePriority[] = ["urgent", "high", "medium", "low"];

/** A bot the viewer may ask about a preview (`GET …/{id}/ask`): a row of roll code's mention
 * list for the preview's change. */
export interface AskableBot {
  /** What follows the `@`: `rev`, or `ada/rev` for a person's own bot. */
  name: string;
  /** Whose bot it is. */
  owner: string;
  display_name: string;
  role: string;
  avatar: Avatar | null;
  /** How many things it's working on now. */
  busy: number;
  /** Why a turn of it would hold now, if it would. */
  hold?: string;
}

/** Who may be asked about a preview, or why nobody (`why`). */
export interface Askable {
  bots: AskableBot[];
  why?: string;
}

/** What asking a bot did (`POST …/{id}/ask`): the comment on the change, the bot as it names it,
 * its session and turn there, and the change's page. */
export interface BotAsked {
  comment: string;
  bot: string;
  session: string;
  turn: string;
  url?: string;
}

/** A note's assignee (a roll handle of one of the project's members who can open its previews;
 * `null`: nobody) and priority (`null`: none), as `PUT …/notes/{note}/assignment` answers them. */
export interface NoteAssignment {
  assignee: string | null;
  priority: NotePriority | null;
}

/** An open note among a project's (`GET /v1/previews/projects/{project}/notes`): the note, and
 * the preview and change it's on. `outside`: its words are someone's outside the team (a share
 * link's guest, a reader who can't push, or any note on a fork's preview, whose page's code chose
 * its path and selector): shown as plain text, said to be so, never a link or markup. */
export interface ProjectNote {
  id: string;
  path: string;
  selector: string;
  note: string;
  by: string;
  /** When it was left, in milliseconds (a reply's too). */
  at: number;
  replies: { id: string; note: string; by: string; at: number; outside?: boolean }[];
  crop: boolean;
  outside?: boolean;
  work?: { number: number; url: string };
  /** Whom it's assigned to (their handle), while their role still opens the project's previews. */
  assignee?: string;
  priority?: NotePriority;
  /** Nobody but its author has said anything under it. */
  unanswered: boolean;
  preview: string;
  /** Its preview's title. */
  title: string;
  /** Its change, or `null` on a preview of no change (a branch's, main's, a Git URL service's),
   * which keeps its notes itself; then `branch` is what it previews. */
  change: string | null;
  branch: string | null;
  repo: string;
  number: number | null;
  github_pr: number | null;
}

/** A link that opens a preview until it ends, for someone outside the team. */
/** A webhook URL into a private preview: one path, its token in the URL's query (shown once), no cookie. */
export interface PreviewWebhook {
  id: string;
  path: string;
  label: string;
  created_by: string;
  created_at: number;
  revoked: boolean;
  hits: number;
  last_at: number | null;
}

export interface PreviewShare {
  id: string;
  expires_at: number;
  created_by: string;
  created_at: number;
  revoked: boolean;
  /** Who it's for (`""`: not said). */
  label: string;
  /** Its visitors may leave notes on the pages, as `guest:<name>`. */
  notes: boolean;
}

/** Another page of the first service: errors while it loaded, its change since the screenshot at
 * `since`, and how much it differs from the default branch's preview. */
export interface PageCheck {
  path: string;
  errors: number;
  since: string | null;
  percent: number | null;
  base_percent: number | null;
  /** The first page's checks, read on this page too (accessibility with SEO, broken links). */
  a11y?: { issues: A11yIssue[]; lang: boolean; title: boolean; seo?: PageSeo | null } | null;
  links?: { checked: number; broken: { path: string; status: number }[] } | null;
  /** Against main's page at the same path. */
  /** `flow_main`: a flow checkpoint's main replay of the same steps there (`null` inside: it passed). */
  against?: { a11y_added: number | null; links_added: number | null; seo_added: number | null; text: TextDiff | null; step_ms?: number | null; play_broke?: boolean; flow_main?: FlowFailure | null } | null;
  /** A page state's step that found nothing (the state taken as it was then), or a flow checkpoint's. */
  step?: string | null;
  /** A flow checkpoint whose replay failed: the step of its flow it failed at (1 on). */
  step_at?: number | null;
  /** A page state's slowest click or typing to the next paint (ms): INP in the lab. */
  step_ms?: number | null;
  /** A story's interaction test (its `play` function) as Storybook ran it: `failed` when it, or the story's render, threw. */
  play?: "passed" | "failed" | null;
  /** What a failed one threw, as Storybook's frame showed it (one line, masked). */
  play_error?: string | null;
  /** The interaction or assertion a failed one stopped at (`expect.toBeVisible`), from Storybook's interactions log. */
  play_step?: string | null;
  /** Why it wasn't compared with main's (a flow's checkpoint main hasn't replayed with the same steps): never under review for it. */
  base_none?: string | null;
  /** A flow's checkpoint not replayed at the screenshot's head (nothing its run starts from changed): the head it was taken at. */
  kept_from?: string | null;
}

/** The visual review's entry for the stories a change touched that its run didn't take. */
export const UNTAKEN_STORIES = "stories:untaken";

/** A page state (`checks.states`): a page of the first service's, reached by its steps. */
export interface PageState {
  name: string;
  page: string;
  steps: ({ click: string } | { type: [string, string] } | { choose: [string, number] } | { press: string } | { wait: number })[];
}

/** How slow and heavy the first page may get (0: no limit): over it, `roll/speed` fails. */
export interface SpeedBudget {
  load_ms: number;
  bytes: number;
  /** Largest contentful paint (Core Web Vitals' "good": up to 2500). */
  lcp_ms?: number;
  /** Cumulative layout shift ("good": up to 0.1). */
  cls?: number;
  /** Routes held to a time of their own: a trace's root span name (`GET /orders`) → its p50 in ms. */
  routes?: Record<string, number>;
}

/** `GET /orders 300` lines → `{ "GET /orders": 300 }` (in name order, as the server keeps them):
 * a route, then its p50 budget in ms. `bad`: the lines that aren't one, to say so. */
export function parseRouteBudgets(text: string): { routes: Record<string, number>; bad: string[] } {
  const found: [string, number][] = [];
  const bad: string[] = [];
  for (const line of text.split("\n").map((l) => l.trim()).filter(Boolean)) {
    const m = line.match(/^(.+?)\s+(\d+)\s*(?:ms)?$/);
    if (m) found.push([m[1].trim(), Number(m[2])]);
    else bad.push(line);
  }
  found.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return { routes: Object.fromEntries(found), bad };
}

export const routeBudgetLines = (routes: Record<string, number> | undefined) =>
  Object.entries(routes ?? {})
    .map(([name, ms]) => `${name} ${ms}`)
    .join("\n");

/** A page's load, as the browser that took its screenshot timed it. */
export interface PageSpeed {
  ttfb_ms: number;
  fcp_ms: number | null;
  load_ms: number;
  bytes: number;
  /** Core Web Vitals: largest contentful paint, and cumulative layout shift (its largest session window). */
  lcp_ms?: number | null;
  cls?: number | null;
}

/** A preview page's accessibility problems in words ("3 images without alt text", "no title"). */
/** One kind of accessibility problem: one of the session's own four, or an axe-core rule (`color-contrast`, with its impact and words). */
export interface A11yIssue {
  kind: string;
  count: number;
  first: string | null;
  impact?: "minor" | "moderate" | "serious" | "critical" | null;
  help?: string | null;
  /** Where the first one is on the page (roll's own CSS selector for it), for the toolbar's Review to outline. */
  selector?: string | null;
}

export function a11yWords(a: { issues: A11yIssue[]; lang: boolean; title: boolean }): string[] {
  const what: Record<string, string> = { images: "without alt text", fields: "without a label", buttons: "without a name", links: "without a name" };
  const noun: Record<string, [string, string]> = { images: ["image", "images"], fields: ["form field", "form fields"], buttons: ["button", "buttons"], links: ["link", "links"] };
  const words = a.issues
    .filter((i) => i.count > 0)
    .map((i) =>
      noun[i.kind]
        ? `${i.count} ${noun[i.kind][i.count === 1 ? 0 : 1]} ${what[i.kind]}`
        : `${i.count} ${i.count === 1 ? "element" : "elements"} failing ${i.help ? `“${i.help}”` : i.kind}${i.impact ? ` (${i.impact})` : ""}`,
    );
  if (!a.lang) words.push("no page language");
  if (!a.title) words.push("no title");
  return words;
}

/** The first page's SEO basics (Lighthouse's SEO audit), from its screenshot's session. */
export interface PageSeo {
  description: boolean;
  viewport: boolean;
  h1: number;
  noindex: boolean;
}

/** Its SEO problems in words, in the order roll compares them with main's. */
export function seoWords(s: PageSeo): string[] {
  const out: string[] = [];
  if (!s.description) out.push("no meta description");
  if (!s.viewport) out.push("no viewport");
  if (s.h1 === 0) out.push("no h1");
  else if (s.h1 > 1) out.push("more than one h1");
  if (s.noindex) out.push("noindex in its markup");
  return out;
}

/** A page's visible text against another's, by line: the page's own words, shown as text only. */
export interface TextDiff {
  added: string[];
  removed: string[];
  added_n: number;
  removed_n: number;
}

/** A message a preview's services sent, caught instead of delivered. */
export interface CaughtMail {
  id: string;
  at: number;
  from: string;
  to: string[];
  subject: string | null;
  size: number;
}

/**
 * What the first page's checks found, for the sheet's "Checks" heading: problems (errors and
 * failed requests, broken links, accessibility and SEO problems) and how many of them are new
 * against main, where it was compared (`null`: not compared).
 */
export function checkSummary(p: Pick<Preview, "page_health" | "page_links" | "page_a11y" | "base_change">): { problems: number; added: number | null } {
  const errors = (p.page_health?.errors ?? 0) + (p.page_health?.failed ?? 0);
  const links = p.page_links?.broken.length ?? 0;
  const a11y = p.page_a11y ? a11yWords(p.page_a11y).length : 0;
  const seo = p.page_a11y?.seo ? seoWords(p.page_a11y.seo).length : 0;
  const b = p.base_change;
  const parts = b ? [b.errors_added, b.links_added, b.a11y_added, b.seo_added].filter((n): n is number => n != null) : [];
  return { problems: errors + links + a11y + seo, added: parts.length ? parts.reduce((x, y) => x + y, 0) : null };
}

/** A page as people read it: the first page at another width (`@768`) is "768 px". */
/** An endpoint's time (`checks.endpoints`: the median of 10 GETs) against main's. */
export interface EndpointTime {
  path: string;
  ms: number;
  /** The last GET's status (0: no answer). */
  status: number;
  main_ms: number | null;
  /** Slower than main's by half again and by more than 20 ms (roll code's change view says so). */
  slower?: boolean;
  /** What its JSON answer lost against main's: a field gone (`now: null`) or a type widened. */
  shape_changes?: ShapeChange[];
}

export interface ShapeChange {
  /** `users[].email`: `[]` an array's elements, `*` an object keyed by ids. */
  path: string;
  main: string;
  now: string | null;
}

/** Slower than main's by half again and by more than 20 ms (`EndpointAgainst::slower`). */
export const endpointSlower = (e: EndpointTime) => e.slower ?? (e.main_ms != null && e.ms * 2 > e.main_ms * 3 && e.ms > e.main_ms + 20);

/** Which row of the screenshot's chooser a page check goes in: a page, a view of the first one (a
 * width or a browser), or a state (`state:<name>`). */
export const pageGroup = (path: string): "Pages" | "Views" | "States" | "Stories" =>
  /^@\d+$/.test(path) || path.startsWith("browser:") || path.startsWith("mode:") ? "Views" : path.startsWith("state:") || path.startsWith("flow:") ? "States" : path.startsWith("story:") ? "Stories" : "Pages";

const BROWSER_NAMES: Record<string, string> = { firefox: "Firefox", webkit: "WebKit", "webkit-phone": "WebKit, phone" };

/** `button--primary` → `button / primary`; `button--primary@firefox` (taken in another browser) → `button / primary · Firefox`. */
function storyLabel(id: string): string {
  const [story, browser] = id.split("@");
  return `${story.replace("--", " / ")}${browser ? ` · ${BROWSER_NAMES[browser] ?? browser}` : ""}`;
}

export const pageLabel = (path: string) =>
  flowPage(path) ? `${flowPage(path)?.name} flow · ${flowPage(path)?.n}${inEngine(flowPage(path)?.engine)}` : /^@\d+$/.test(path) ? `${path.slice(1)} px` : path.startsWith("mode:") ? `${path.slice(5)} mode` : path.startsWith("story:") ? storyLabel(path.slice(6)) : path.startsWith("snap:") ? `${path.slice(5)} (your tests)` : path === "browser:firefox" ? "Firefox" : path === "browser:webkit" ? "WebKit" : path === "browser:webkit-phone" ? "WebKit, phone" : path || "/";

/** "1.2 s" or "380 ms". */
export const duration = (ms: number) => (ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`);

export interface LeftEmpty {
  /** As the rules name it: `redis:<id>` or `search:<id>`. */
  resource: string;
  /** Its name, or its id to whoever may not read it. */
  name: string;
  may_copy: boolean;
}

export interface PreviewSettings {
  enabled: boolean;
  /** Globs on the change's branch. */
  branches: string[];
  drafts: boolean;
  /** Only changes whose title asks (`[preview]`) get one. */
  manual: boolean;
  /** Gitignore-style patterns: a change must touch a path one matches (`[]`: any path)… */
  paths: string[];
  /** …that none of these match. */
  ignore_paths: string[];
  /** Globs on a change's author (a pull request's GitHub login, `*[bot]`): skipped unless asked. */
  skip_authors?: string[];
  /** `"<kind>:<ref>"` → mode; resources not listed get `data`. A patch replaces the whole map. */
  resources: Record<string, ResourceRule>;
  data: "branch" | "schema";
  /** 0: never. */
  reset_every_hours: number;
  sleep_after_s: number;
  ttl_hours: number;
  max_previews: number;
  max_bytes: number;
  /** The month's budget for the project's previews, USD (0: no cap). */
  max_usd_month: number;
  /** What a spent budget does besides making new previews wait: `notify` (the default) tells the
   *  project; `sleep` also puts its running previews to sleep and stops its optional runs (flows,
   *  other browsers' runs, `warm`) until the budget is raised or the month ends. */
  budget_action?: "notify" | "sleep";
  secrets: { base: string; allow_production: boolean };
  /** A patch replaces the whole map. */
  env: Record<string, string>;
  /** What's posted to the change's pull request. */
  github: { comment: boolean; status: boolean; deployment: boolean };
  /** The screenshot runs and what they check, whichever host a change is on (`github.<key>` before 2026-12, still read as these). */
  checks: { screenshot?: boolean; baseline?: boolean; pages?: string[]; hide?: string[]; budget?: SpeedBudget; visual_threshold?: number; widths?: number[]; openapi?: string | null; endpoints?: string[]; states?: PageState[]; browsers?: ("firefox" | "webkit" | "webkit-phone")[]; /** More engines the flows replay in besides Chromium, each on copies of its own. */ flow_browsers?: FlowEngine[]; /** The app's sign-in for the first service's screenshots and flows (a typed value that isn't a `$NAME` is answered as "***"). */ login?: { page: string; steps: PageState["steps"] } | null; /** A sign-in for each service's flows, by the service (as `login`: a typed value that isn't a `$NAME` is answered as "***", which a write may send back to keep it). */ logins?: Record<string, { page: string; steps: PageState["steps"] }>; /** The repo's paths only each service's browser runs, by the service (gitignore-style): a push touching only these, none of them a flows' run's code on main, keeps that run's results. */ browser_paths?: Record<string, string[]>; storybook?: string | null; /** How many containers take the stories side by side, each up to 40 (1 to 4). */ story_runs?: number; modes?: { name: string; color_scheme?: "dark" | "light"; locale?: string; timezone?: string }[] };
  /** "link": a preview's URLs need its link (its access token once, then a cookie). "team": only people signed in to roll who may open the project (they sign in on the way; the link's token lets nobody in). */
  access: "link" | "team" | "public";
  /** Chromatic's UI Review: `check` posts `roll/visual`; `required` also keeps a change waiting for one from landing in roll. */
  visual_review?: "off" | "check" | "required";
  /** `check` posts `roll/regressions`, failing while a change has routes slower than main's preview or errors main's doesn't have. */
  regressions?: "off" | "check" | "required";
  browser_checks?: "report" | "check" | "required";
  /** Open notes on a change's preview: `check` posts `roll/notes`, pending while any is open; `required` also keeps the change from landing in roll. */
  notes?: "off" | "check" | "required";
  /** The people named sign off on a change's preview at its head: `check` posts `roll/sign-off`, pending until every one asked has; `required` also keeps the change from landing in roll. */
  sign_off?: "off" | "check" | "required";
  /** Who signs off: roll handles of the project's members whose role opens its previews (at most 10). */
  sign_off_people?: string[];
  /** `catch` (default): services send mail to roll's catcher, listed on the preview, never delivered; `deliver`: the project's own mail settings. */
  mail?: "catch" | "deliver";
  /** Its `roll.toml` services get the OpenTelemetry SDK's variables, their spans kept on the preview a few hours. */
  traces?: boolean;
  /** Team visitors' sessions kept without a note where something went wrong, for `days` (off, 3). */
  sessions?: { on: boolean; days: number };
  /** Session replays (a note's, a kept session) keep what canvases draw, as small pictures (off: a canvas plays as a box). */
  replay_canvas?: boolean;
  /** What its services' code may reach: `open` (default) anything; `roll` only roll's own products (a network with no route out). */
  egress?: "open" | "roll";
  /** With `egress: "roll"` (or `egress_forks: "roll"`, for forks): hosts outside roll its code may still reach (`api.stripe.com`, `*.sentry.io`), through a proxy that refuses anything else. */
  egress_hosts?: string[];
  /** What a fork's preview (an untrusted head a writer approved) may reach when `egress` is `open`: `roll` (default) or `open`. */
  egress_forks?: "open" | "roll";
  /** A fork's preview's data: `schema` (default) its branches' structure without rows, a kind that can't be left out; `same` what the project's own previews get. */
  data_forks?: "schema" | "same";
  /** Branch the data as of a point in time where the product keeps history: `-24h`, `-30m`, `-7d`, or an RFC 3339 time (30 days back at most). */
  data_at?: string | null;
  /** A feedback button on its pages for people who came in through roll (link access, or a team session). */
  feedback: boolean;
  /** Mail about notes: a new one to the change's author, a reply or a resolve to the note's. */
  note_mail: boolean;
  /** CI's OIDC tokens (`x-roll-preview-oidc`) that open the project's private previews as the bypass secret does, at most 5. `subject` (the token's `sub`, or a pattern of it) names one tenant of a shared issuer; left out only for GitHub's issuer, where it's the preview's own repo's mirror. Never a fork's preview. */
  bypass_issuers?: { issuer: string; audience?: string; subject?: string; claims?: Record<string, string> }[];
  /** Feature flags a reviewer sets for their own view from the page's toolbar. */
  flags?: { name: string; options: string[] }[];
  /** Where the app takes an OAuth provider's answer on the preview's own host, after roll's stable callback hands it on, for a provider `oauth_callback_paths` doesn't name (unset: Auth.js's `/api/auth/callback/<provider>` for a well-known provider, else `/api/auth/callback/google`). */
  oauth_callback_path?: string | null;
  /** A provider's authorize host (`github.com`) → the app's callback path for it, over `oauth_callback_path` and the well-known defaults; at most 20. Also the hosts besides the well-known ones that `/_roll/oauth/start` sends a page's sign-in to. Replaced whole by a patch. */
  oauth_callback_paths?: Record<string, string>;
  /** roll's, not a rule: the project's stable OAuth redirect URI to register with the provider (docs/previews.md, "OAuth callbacks"); a trusted preview's services get it as `ROLL_OAUTH_REDIRECT_URI`. Ignored when sent back. */
  oauth_redirect_uri?: string;
  /** roll's, not a rule: what previews get empty because it's protected and no rule says to copy it, and whether whoever asked may say so (docs/previews.md, "A protected Redis is empty in previews"). Ignored when sent back. */
  empty?: LeftEmpty[];
  /** roll's, not a rule: a named environment's own copies start these empty, whatever a rule copies into previews, and making it takes `copies` (`EnvironmentPut`). Without it they're copied. Ignored when sent back. */
  empty_environments?: LeftEmpty[];
  /** Variables for a family of branches: a branch glob → `{name: value}`, over `env`. */
  env_for: Record<string, Record<string, string>>;
  /** Wake the change's services as soon as a new head is deployed (a warm first visit). */
  warm: boolean;
  /** A roll apps cron service runs its schedule in previews too (off: deployed, schedule off). */
  crons?: boolean;
  /** Run once on fresh data (after branching or a reset) before the services deploy. */
  seed: PreviewJob | null;
  /** Run at each new head, after the seed and before services deploy (migrations). */
  release?: PreviewJob | null;
  /** roll replays a risky trusted change's preview by itself, once at each head (on unless false). */
  replay_auto?: boolean;
  /** Trusted changes' previews' writes kept with their bodies (sealed, bounded), so `…/replay` replays them on copies of both previews' data (never main's preview's). */
  replay_writes?: boolean;
  /** The request a replay signs in with first, once on each side's run on its copy (a string in `body` may be `$NAME`, a variable of the preview's, or `roll://ENV[/folder]/KEY`, a key in roll secrets read as whoever wrote it; every other value in it is answered as `"***"`, never as written, and sending `"***"` back is a 400: leave `replay_login` out of a patch to keep it); only `service`'s requests carry the session. */
  replay_login?: { service?: string; method?: "POST" | "PUT" | "PATCH"; path: string; body: Record<string, unknown>; bearer?: string } | null;
  /** When a change is queued to land, its release is rehearsed on today's data (`…/rehearse`, by roll). */
  rehearse_when_queued?: boolean;
  /** check: its release rehearsed on today's data at every head; required: also a landing blocker. */
  release_checks?: "off" | "check" | "required";
  /** Run once when the preview is deleted, before its services and branches go (cleanup outside roll). */
  teardown?: PreviewJob | null;
  /**
   * Masks by resource. Postgres: `"postgres:<ref>"` → `{"schema.table.column": rule}`, the rule `null`, `redact`, `hash`,
   * `email`, `fixed:<value>`, `name`, `first_name`, `last_name`, `phone`, `address`, `street`, `city`, `postcode` or `format`
   * (`keep` leaves a column that would be masked by default), and
   * `"schema.table.column.profile.email"` → a rule for that path inside a `json` or `jsonb` column (keys only; every element
   * of an array on the way is masked). NoSQL: `"nosql:<ref>"` → `{"keyspace.table.column": "mask_default()"}`. Search:
   * `"search:<ref>"` → `{"index.field": "redact" | "remove" | "email"}`.
   */
  masking: Record<string, Record<string, string>>;
  /** Where its database comes from when it isn't roll's Postgres (null: roll's own). A patch replaces it whole. */
  database?: PreviewDatabase | null;
  /** Which rows a `subset` resource keeps: `"postgres:<ref>"` → its rules. A patch replaces the whole map. */
  subset?: Record<string, SubsetRule>;
  /** Keys the database doesn't declare (an ORM's): `"postgres:<ref>"` → its relations, at most 100. Subsets follow them
   * and masks are carried along them as along foreign keys. A patch replaces the whole map. */
  relations?: Record<string, Relation[]>;
}

/** A partial update: objects merge (except `resources` and `env`, which are replaced whole). */
export type SettingsPatch = Partial<Omit<PreviewSettings, "secrets" | "github" | "checks">> & {
  secrets?: Partial<PreviewSettings["secrets"]>;
  github?: Partial<PreviewSettings["github"]>;
  checks?: Partial<PreviewSettings["checks"]>;
};

export interface PreviewUsage {
  previews: number;
  sleeping_usd_month: number;
  active_usd_hour: number;
  month_to_date_usd: number;
  bytes: number;
  /** This month, deleted previews included (what the budget counts). */
  spent_usd_month?: number;
  /** The project's monthly budget for previews, USD (0: no cap). */
  max_usd_month?: number;
  /** The project's rule for a spent budget. */
  budget_action?: "notify" | "sleep";
  /** Since when (ms) the spent budget holds the project's previews asleep (`sleep`), if it does. */
  budget_asleep_since?: number | null;
}

/** A project's secret for automation: CI sends it in `header` to open private previews. */
export interface PreviewBypass {
  enabled: boolean;
  created_at: number | null;
  /** Who made it, by their handle (`operator`: the operator, and one made before makers were kept). It opens previews only while they still may. */
  made_by?: string | null;
  header: string;
  /** Only in the answer that made it. */
  secret?: string;
}

/** A deploy hook (a headless CMS's publish webhook): calling its URL builds the project's previews of `branches` again at their heads. */
export interface PreviewHook {
  id: string;
  name: string;
  branches: string[];
  created_at: number;
  fired_at: number | null;
  /** Who made it, by their handle (`operator`: the operator, and one made before makers were kept). It works only while they may still open the project's previews. */
  made_by?: string;
}

export type PreviewSource = { branch: string; change?: never } | { change: string; branch?: never };

const one = (id: string) => `/v1/previews/${encodeURIComponent(id)}`;
const project = (id: string) => `/v1/previews/projects/${encodeURIComponent(id)}`;

function query(params: Record<string, string | number | string[] | undefined>) {
  const q = new URLSearchParams();
  // A list is the parameter once an item, in order (`then=a&then=b`).
  for (const [k, v] of Object.entries(params)) for (const one of Array.isArray(v) ? v : [v]) if (one !== undefined && one !== "") q.append(k, String(one));
  const s = q.toString();
  return s ? `?${s}` : "";
}

/** The preview's screenshot as an object URL (the operator's headers, which an <img> can't send);
 * revoke it when done. */
/** The preview's screenshot as an object URL; `previous`: the one at the head before; `phone`: at a phone's width; `base`: the default branch's preview's; `page`: another of the project's pages. */
/** What's at `path` (absolute) in a running `roll.toml` service, as a tar (`GET …/files`, admin): a
 * 404 says nothing is there, in the server's words. */
export async function downloadFiles(id: string, service: string, path: string): Promise<Blob> {
  const res = await fetch(apiUrl(`${one(id)}/files${query({ service, path })}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (!res.ok) {
    const data = await res.json().catch(() => null);
    throw new Error(data?.error ?? `${res.status} ${res.statusText}`.trim());
  }
  return res.blob();
}

/** A service's link with the preview's access as a QR code (an object URL; revoke it when done): a phone opens it by scanning. */
export async function qrUrl(id: string, service?: string): Promise<string> {
  const res = await fetch(apiUrl(`${one(id)}/qr.png${service ? `?service=${encodeURIComponent(service)}` : ""}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return URL.createObjectURL(await res.blob());
}

/** A note's picture as an object URL (revoke it when done), or `null` while it has none: its
 * element as a screenshot run cropped it (`as`: how, when as its reviewer saw it, `390x844, after
 * 2 steps`), or the one its reviewer took of their own tab (`own`). */
export async function noteCropUrl(id: string, note: string): Promise<{ url: string; as: string | null; own: boolean } | null> {
  const res = await fetch(apiUrl(`${one(id)}/notes/${encodeURIComponent(note)}/crop`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return { url: URL.createObjectURL(await res.blob()), as: res.headers.get("x-roll-crop-as"), own: res.headers.get("x-roll-crop-own") === "true" };
}

/** A note's session replay (`GET …/notes/{note}/recording`), or `null` when it has none (a
 * resolved note keeps none). What a page's recorder kept: untrusted, for the sandboxed player
 * only (`lib/preview-recording.ts`). */
export async function noteRecording(id: string, note: string): Promise<NoteRecording | null> {
  const res = await fetch(apiUrl(`${one(id)}/notes/${encodeURIComponent(note)}/recording`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return (await res.json()) as NoteRecording;
}

/** The `n`th picture a note's session replay shows (`GET …/notes/{note}/recording/pictures/{n}`)
 * as a `data:` URL for its player, or `null` when roll serves none (not an image, too big, gone):
 * a private preview's host answers the player's frame nothing, so roll reads its pictures. */
export async function notePicture(id: string, note: string, n: number): Promise<string | null> {
  return replayAsset(`${one(id)}/notes/${encodeURIComponent(note)}/recording/pictures/${n}`, PICTURE_TYPES);
}

/** The `n`th font a note's session replay loads from the preview's own hosts
 * (`GET …/notes/{note}/recording/fonts/{n}`), as a `data:` URL for its player, or `null` when roll
 * serves none: as `notePicture`. */
export async function noteFont(id: string, note: string, n: number): Promise<string | null> {
  return replayAsset(`${one(id)}/notes/${encodeURIComponent(note)}/recording/fonts/${n}`, FONT_TYPES);
}

/** A kept session's replay (`GET …/sessions/{session}`), or `null` when it's gone (past the
 * project's days, or the rule turned off). Untrusted, for the sandboxed player only. */
export async function sessionRecording(id: string, session: string): Promise<SessionRecording | null> {
  const res = await fetch(apiUrl(`${one(id)}/sessions/${encodeURIComponent(session)}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return (await res.json()) as SessionRecording;
}

/** A failed flow's last run's recording (`GET …/flows/{flow}/recording`), with its steps marked,
 * or `null` when it's gone (its next run replaced it, or the project's sessions' bytes let it go).
 * Untrusted, for the sandboxed player only. */
export async function flowRecording(projectId: string, flow: string): Promise<FlowRecording | null> {
  const res = await fetch(apiUrl(`${project(projectId)}/flows/${encodeURIComponent(flow)}/recording`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return (await res.json()) as FlowRecording;
}

/** The `n`th picture a kept session's replay shows (`GET …/sessions/{session}/pictures/{n}`), as
 * `notePicture`. */
export async function sessionPicture(id: string, session: string, n: number): Promise<string | null> {
  return replayAsset(`${one(id)}/sessions/${encodeURIComponent(session)}/pictures/${n}`, PICTURE_TYPES);
}

/** The `n`th font a kept session's replay loads (`GET …/sessions/{session}/fonts/{n}`), as `noteFont`. */
export async function sessionFont(id: string, session: string, n: number): Promise<string | null> {
  return replayAsset(`${one(id)}/sessions/${encodeURIComponent(session)}/fonts/${n}`, FONT_TYPES);
}

async function replayAsset(path: string, types: string[]): Promise<string | null> {
  const res = await fetch(apiUrl(path), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  const type = (res.headers.get("content-type") ?? "").split(";")[0].trim().toLowerCase();
  if (!res.ok || !types.includes(type)) return null;
  const bytes = new Uint8Array(await res.arrayBuffer());
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return `data:${type};base64,${btoa(bin)}`;
}

/** A team member's visit kept without a note (`GET …/sessions`, the project's `sessions` rule):
 * who, the page, what the page said went wrong (`error`, `request`, `rage`; none: a sample), how
 * long it runs (ms), its size, and when it was kept. `outside`: a fork's preview's (its path is
 * the fork's code's words). `link`: where roll's dashboard opens its player (`?session=…&of=…`,
 * and `&at=` a moment; a path alone where rolld doesn't know the dashboard's URL), which only
 * those who read the preview's notes can follow. */
export interface PreviewSession {
  id: string;
  by: string;
  service: string;
  path: string;
  why: ("error" | "request" | "rage")[];
  ms: number;
  size: number;
  at: number;
  link?: string;
  outside?: boolean;
}

/** A kept session as a project's list shows it (`GET …/projects/{project}/sessions`): the session,
 * the preview it's on, and what its timeline holds (its first error's words, how many errors,
 * requests and console lines; its `link` opens at its first error). */
export interface ProjectSession extends PreviewSession {
  preview: string;
  title: string;
  change: string | null;
  branch: string | null;
  number: number | null;
  github_pr: number | null;
  error?: string;
  errors: number;
  requests: number;
  console?: number;
}

/** What a person did in a session, as a project's list filters by it (`did`, `then`): clicked an
 * element (its selector), visited a page (its path, exactly), met an uncaught error, or had a
 * request answered `n` or more. */
export type SessionStep = { kind: "click"; sel: string } | { kind: "visit"; path: string } | { kind: "error" } | { kind: "status"; n: number };

/** A step as the API's `did`/`then` say it (`click:#pay`, `visit:/checkout`, `error`, `status:500`). */
export function stepParam(s: SessionStep): string {
  switch (s.kind) {
    case "click":
      return `click:${s.sel}`;
    case "visit":
      return `visit:${s.path}`;
    case "error":
      return "error";
    case "status":
      return `status:${s.n}`;
  }
}

/** A kept session's link (`link`, from the API) at another moment (`at`, on its recording's clock),
 * whole: the dashboard's own origin where the API gave a path. */
export function sessionLink(link: string, at: number | null, origin: string): string {
  const url = new URL(link, origin);
  if (at === null) url.searchParams.delete("at");
  else url.searchParams.set("at", String(Math.max(0, Math.round(at))));
  return url.toString();
}

/** What a project's list of kept sessions is filtered by: a person (their handle), a page (its
 * path, exactly), why it was kept, a preview or branch, kept after `since` and up to `until` (ms),
 * words in its page, errors, requests' paths or console lines (`q`), and what its person did (`did`,
 * and each of `then` after the one before, a funnel of `FUNNEL_STEPS` at most: `stepParam`). */
export type SessionFilter = {
  did?: string;
  then?: string[];
  by?: string;
  path?: string;
  why?: "error" | "request" | "rage" | "sample";
  preview?: string;
  branch?: string;
  since?: number;
  until?: number;
  q?: string;
};

/** The most steps a funnel of what people did has: `did` and four `then`s (the API's
 * `recording::FUNNEL_STEPS`). */
export const FUNNEL_STEPS = 5;

/** A funnel over the sessions a page of the list read: `read` passed every other filter, and
 * `reached[n]` of them did the first `n + 1` steps in order. Pages add up: each session is counted on
 * one. */
export type SessionFunnel = { read: number; reached: number[] };

/** A page of a project's kept sessions: `next` is the `after` of the page that follows (`null`: the
 * last); `people` who they're of; `funnel` with steps to filter by. */
export type ProjectSessionsPage = { sessions: ProjectSession[]; next: string | null; people: string[]; funnel: SessionFunnel | null; on: boolean; days: number };

/** The fields a saved filter of a project's sessions holds: the list's own, never its time. */
export type SavedFilterFields = Pick<SessionFilter, "by" | "path" | "why" | "preview" | "branch" | "q" | "did" | "then">;

/** A project's saved filter of its sessions (`GET …/session-filters`): made by `by`, at `at`. */
export type SavedSessionFilter = { id: string; name: string; filter: SavedFilterFields; by: string; at: number };

/** One step of a flow (docs/previews.md, "Flows: recorded sessions as regression tests"): a
 * click, typing (`null`: the value was never kept, so the flow stops before it until one is
 * given; `{set: true}` in the project's list, where a given value is only said to be), a key,
 * the window's scroll, a wait, `"shot"`, a checkpoint, or an assertion the team added: `text`
 * visible on the page, an element `present` (shown) or `absent`, the URL's `path`. */
export type FlowStep =
  | { click: string }
  | { type: [string, string | null | { set: true }] }
  | { press: [string, "Enter" | "Escape" | "Tab"] }
  | { scroll: number }
  | { wait: number }
  | "shot"
  | FlowAssertion;

/** A flow's assertion: fails the flow at its step when it doesn't hold. */
export type FlowAssertion = { text: string } | { present: string } | { absent: string } | { path: string };

/** Where a flow's replay failed: its `step`th step (1 on, checkpoints counted) and why. */
export interface FlowFailure {
  step: number;
  why: string;
}

/** A flow's result on a change's preview (`visual_review.flows`): `failed` where main's same
 * steps didn't fail the same way (its checkpoint then under review), `broken_on_main` where they
 * did (it holds nothing), `stopped` by roll before a value to give, `flaky` where it failed on
 * timing and passed when replayed once more (it holds nothing). `retried`: how its first try
 * failed, when it was replayed once more. `steady_on_main`: flaky here where main never was, how
 * many of main's runs of its steps there are (none flaky; said, never held). */
export interface FlowResult {
  name: string;
  /** The engine it replayed in, when not Chromium (`checks.flow_browsers`): a result of its own. */
  engine?: FlowEngine | null;
  /** `needs_sign_in`: it stops at a sign-in the way main's does, on a service whose flows run
   * signed out (`sign_in` names it: give it one in `checks.logins`); it holds nothing. */
  state: "passed" | "failed" | "broken_on_main" | "stopped" | "flaky" | "needs_sign_in";
  sign_in?: string | null;
  /** In quarantine in its engine: flaky in `flaky` of main's last `runs` runs there since its last
   * clean streak, so it runs and reports but holds nothing until main runs it cleanly 5 times. */
  quarantined?: { flaky: number; runs: number } | null;
  failed?: FlowFailure | null;
  page?: string | null;
  stop?: string | null;
  retried?: FlowFailure | null;
  steady_on_main?: number | null;
  /** Not replayed at this head (nothing its run starts from changed since it passed there): the head whose result it keeps. */
  kept_from?: string | null;
  /** Why it wasn't replayed: nothing its run starts from changed, or its service was rebuilt but none of the files the push touches is one its run's flows ran on main. */
  kept_why?: KeptWhy | null;
  /** Replayed at this head, where its code might have been left out of the change: main's replay of its steps kept no coverage, because of its workers. */
  replayed_why?: CoverageOff | null;
}

/** Why a change's push didn't replay a flow (docs/previews.md, "Flows picked by what a change's code reaches"). */
export type KeptWhy = "unchanged" | "not_its_code";

/** Why main's replay of a flow kept no coverage: its workers (docs/previews.md, "Flows picked by what a change's code reaches"). */
export type CoverageOff = "worker_ended" | "worker_not_attached" | "worker_unmapped" | "too_many_worker_scripts";

/** A project's flow (`GET …/projects/{project}/flows`): steps a team member took, from a
 * session's or a note's replay, replayed in every screenshot run. `recorded`: what its recording
 * gave (an edit stays within it); `to_give`: typed steps still without a value. */
export interface PreviewFlow {
  id: string;
  name: string;
  page: string;
  steps: FlowStep[];
  recorded: FlowStep[];
  /** The recording it came from, or the Playwright test (`spec`, the file's name: `preview` one of
   * its service's); `repo` and `service`: where it runs (none on one made before they were kept). */
  from: { preview: string; repo?: string; service?: string; session?: string; note?: string; spec?: string };
  by: string;
  at: number;
  changed_by: string | null;
  changed_at: number | null;
  version: number;
  to_give: number;
  /** `on_copy`: it ran on a copy of the preview's data, deleted after; `own_data`: why it ran on the
   * preview's own data instead, where what it wrote stays (neither on a run from before copies). */
  /** `failed`: the step it failed at and why (none: it passed, or stopped before a value to give).
   * `retried`: its first try failed so on timing and it was replayed once more (without `failed`,
   * it passed then: flaky). `recent`: its last 20 runs' outcomes on main's previews since its steps
   * last changed, oldest first; `recent_changes`: the same, on the other previews. */
  last_run: {
    preview: string;
    head: string;
    at: number;
    failed?: FlowFailure | null;
    checkpoints: { page: string; step?: string }[];
    on_copy?: boolean;
    own_data?: string;
    retried?: FlowFailure | null;
    recent?: ("passed" | "failed" | "stopped" | "flaky")[];
    recent_changes?: ("passed" | "failed" | "stopped" | "flaky")[];
    /** How it went in the project's other engines (`checks.flow_browsers`); the fields above are Chromium's. */
    engines?: { engine: FlowEngine; failed?: FlowFailure | null; retried?: FlowFailure | null }[];
    /** `recent` and `recent_changes` of each other engine: each engine's history is its own. */
    engine_recent?: { engine: FlowEngine; recent?: ("passed" | "failed" | "stopped" | "flaky")[]; recent_changes?: ("passed" | "failed" | "stopped" | "flaky")[] }[];
    /** The flow's version its histories are of. */
    version?: number;
    /** It failed at a page that asked to sign in, signed out: its service has no sign-in for its flows. */
    needs_sign_in?: boolean;
    /** Its run's recording is kept (`flowRecording`): it failed on a preview that keeps them. */
    recording?: boolean;
  } | null;
}

/** Another engine the flows didn't replay in at a head: `copies` (copies of the data couldn't be
 * made), `broke` (its run broke), `out_of_time` (the flows' 10 minutes ran out first),
 * `nothing_back` (none of its checkpoints came back), `own_data` (the flows ran on the preview's
 * own data). */
export interface EngineMissed {
  engine: FlowEngine;
  why: "copies" | "broke" | "out_of_time" | "nothing_back" | "own_data";
}

/** Why an engine didn't replay the flows, in words. */
export const MISSED_WHY: Record<EngineMissed["why"], string> = {
  copies: "copies of the data couldn't be made for its run",
  broke: "its run broke",
  out_of_time: "the flows' 10 minutes ran out first",
  nothing_back: "its run brought back none of its checkpoints",
  own_data: "the flows ran on the preview's own data, which another engine would write into again",
};

/** The engines flows may replay in besides Chromium (`checks.flow_browsers`). */
export type FlowEngine = "firefox" | "webkit" | "webkit-phone";

/** How an engine is named in a sentence: "" for Chromium. */
export function inEngine(engine?: FlowEngine | null): string {
  return engine === "firefox" ? " in Firefox" : engine === "webkit" ? " in WebKit" : engine === "webkit-phone" ? " in WebKit at a phone's size" : "";
}

/** A make, change or delete of a project's flow. */
export interface FlowLogEntry {
  flow: string;
  name: string;
  what: "made" | "changed" | "deleted";
  by: string;
  at: number;
  version: number;
}

/** A flow checkpoint's page (`flow:checkout.2`, `flow:checkout.2@firefox` in another engine): its
 * flow, which checkpoint and the engine, else `null`. */
export function flowPage(path: string): { name: string; n: number; engine: FlowEngine | null } | null {
  const m = /^flow:([a-z0-9-]{1,40})\.([1-5])(?:@(firefox|webkit-phone|webkit))?$/.exec(path);
  return m ? { name: m[1], n: Number(m[2]), engine: (m[3] as FlowEngine | undefined) ?? null } : null;
}

/** `GET …/sessions/{session}`. */
export interface SessionRecording extends ReplayData {
  session: string;
}

/** `GET …/flows/{flow}/recording`: the preview its run was on, and its recording. */
export interface FlowRecording extends ReplayData {
  flow: string;
  preview: string;
}

/** A note waiting on roll for its window (`GET …/drafts/{draft}`), as its reviewer's page sent
 * it. The page's own words (a fork's preview's marked `outside`): text to show, never to follow. */
export interface NoteDraft {
  draft: string;
  outside?: boolean;
  path: string;
  selector: string;
  box: string;
  viewport: string;
  note: string;
  errors: string[];
  steps: string[];
  requests: string[];
  ua: string;
}

/** The draft a preview page's button kept for roll's window (`fb_draft`, its token), or `null`
 * when none waits: its note was posted already, or its half hour ended. */
export async function noteDraft(id: string, draft: string): Promise<NoteDraft | null> {
  const res = await fetch(apiUrl(`${one(id)}/drafts/${encodeURIComponent(draft)}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return (await res.json()) as NoteDraft;
}

export async function screenshotUrl(id: string, previous = false, phone = false, base = false, page?: string, diff?: "base" | "previous"): Promise<string> {
  const q = [previous ? "previous=1" : "", phone ? "view=phone" : "", base ? "base=1" : "", page ? `page=${encodeURIComponent(page)}` : "", diff ? `diff=${diff}` : ""].filter(Boolean).join("&");
  const res = await fetch(apiUrl(`${one(id)}/screenshot${q ? `?${q}` : ""}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
  onApiStatus(res.status);
  if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
  return URL.createObjectURL(await res.blob());
}

/** A person's own setting for the mail about notes: `all` that the project's `note_mail` sends,
 * `threads` only threads they're in and mentions (no new notes on their previews), or `off`. */
export type NoteMail = "all" | "threads" | "off";

export const previewsApi = {
  browse: (id: string, resource: string, table?: string) =>
    call<Browse>("GET", `${one(id)}/data/${encodeURIComponent(resource)}${table ? `?table=${encodeURIComponent(table)}` : ""}`),
  /** SQL on a data branch as its own role (`POST …/data/{resource}/query`): writes too, 500 rows and 1 MiB at most (`cut`). */
  query: (id: string, resource: string, sql: string) => call<QueryOutput>("POST", `${one(id)}/data/${encodeURIComponent(resource)}/query`, { sql }),
  /** Newest first. */
  list: (
    filter: {
      project?: string;
      state?: PreviewState;
      /** Only those with open notes, or with notes nobody answered. */ notes?: "open" | "unanswered";
      /** Only the previews of the caller's own changes, in the projects they're on (a person's). */ by?: "me";
      /** Only the previews with something waiting on the caller, each saying what (`waiting`). */ for?: "me";
    } = {},
  ) =>
    call<Preview[]>("GET", `/v1/previews${query(filter)}`),
  /** A project's open notes across its previews (those the caller reads), newest first, a page
   * at a time: `next` is the `after` of the page that follows (`null`: the last). */
  projectNotes: (id: string, page: { state?: "open" | "unanswered"; after?: string; limit?: number; /** A handle, `me` or `none`. */ assignee?: string; priority?: NotePriority } = {}) =>
    call<{ notes: ProjectNote[]; next: string | null }>("GET", `${project(id)}/notes${query(page)}`),
  /** A project's kept sessions across its previews (those the caller reads), newest first, a page
   * at a time, as `filter` asks; `people`: who they're of, for the filter. */
  projectSessions: (id: string, filter: SessionFilter & { after?: string; limit?: number } = {}) => call<ProjectSessionsPage>("GET", `${project(id)}/sessions${query(filter)}`),
  /** A project's saved filters of its sessions, for whoever reads its previews. */
  sessionFilters: (id: string) => call<{ filters: SavedSessionFilter[] }>("GET", `${project(id)}/session-filters`),
  /** A filter of the project's sessions saved by name (its admins: as its previews' rules). */
  saveSessionFilter: (id: string, name: string, filter: SavedFilterFields) => call<{ filter: SavedSessionFilter }>("POST", `${project(id)}/session-filters`, { name, filter }),
  deleteSessionFilter: (id: string, filter: string) => call<void>("DELETE", `${project(id)}/session-filters/${encodeURIComponent(filter)}`),
  get: (id: string) => call<Preview>("GET", one(id)),
  /** A preview of a branch (no change) or of a change; the existing one if there is one. Made in the
   * project `X-Roll-Project` names, which roll-access decides a member's create by. */
  create: (projectId: string, repo: string, source: PreviewSource) =>
    call<Preview>("POST", "/v1/previews", { project: projectId, repo, ...source }, { "x-roll-project": projectId }),
  /** Marks it for deletion (`desired: "deleted"`); the reconciler removes it. */
  remove: (id: string) => call<Preview>("DELETE", one(id)),
  refresh: (id: string) => call<Preview>("POST", `${one(id)}/refresh`),
  /** Keep it past its TTL for `hours` (at most 720); 0 lets its rules decide again. */
  keep: (id: string, hours: number) => call<Preview>("POST", `${one(id)}/keep`, { hours }),
  /** Accept how a change's pages look at its latest screenshot (the `roll/visual` status). */
  /** `head`: the screenshot's that was looked at (`visual_review.head`): refused (409) once a newer one came in. `path`: that page only (`""` the first), else every page. */
  /** Let one head of a fork's pull request on a Git URL service run (409 once it moved on). */
  approve: (id: string, head: string) => call<Preview>("POST", `${one(id)}/approve`, { head }),
  /** As the person signed in (a session, never a token): a one-use URL into a team-access preview's page `to` (one of its service URLs), good for a minute. */
  visit: (id: string, to: string) => call<{ url: string }>("POST", `${one(id)}/visit`, { to }),
  acceptRegressions: (id: string, head?: string) => call<Preview>("POST", `${one(id)}/regressions/accept`, head ? { head } : {}),
  /** Sign off on a change's preview as a whole at `head` (409 once a newer push came in): the signed-in person's, when they're asked. */
  signOff: (id: string, head: string) => call<Preview>("POST", `${one(id)}/sign-off`, { head }),
  acceptVisual: (id: string, head?: string, path?: string, group?: string) =>
    call<Preview>("POST", `${one(id)}/visual/accept`, { ...(head ? { head } : {}), ...(path !== undefined ? { path } : {}), ...(group ? { group } : {}) }),
  /** Refuse how its pages look at `head` (every page, or `path` only), with why. */
  refuseVisual: (id: string, head: string | undefined, reason: string, path?: string) =>
    call<Preview>("POST", `${one(id)}/visual/refuse`, { ...(head ? { head } : {}), ...(path !== undefined ? { path } : {}), reason }),
  /** Its share links (never their tokens). */
  shares: (id: string) => call<PreviewShare[]>("GET", `${one(id)}/shares`),
  /** A link for someone outside the team, open for `hours`; `url` is in this answer only. */
  share: (id: string, hours: number, opts: { label?: string; notes?: boolean } = {}) =>
    call<PreviewShare & { url: string }>("POST", `${one(id)}/shares`, { hours, label: opts.label ?? "", notes: opts.notes ?? false }),
  unshare: (id: string, share: string) => call<void>("DELETE", `${one(id)}/shares/${encodeURIComponent(share)}`),
  /** Its webhook URLs (never their tokens). */
  webhooks: (id: string) => call<PreviewWebhook[]>("GET", `${one(id)}/webhooks`),
  /** A URL that lets requests to exactly `path` in (Stripe's, GitHub's webhooks): shown only in this answer. */
  webhook: (id: string, path: string, label = "") => call<PreviewWebhook & { url: string }>("POST", `${one(id)}/webhooks`, { path, label }),
  unwebhook: (id: string, webhook: string) => call<void>("DELETE", `${one(id)}/webhooks/${encodeURIComponent(webhook)}`),
  /** Its own variables, over the project's `env`. */
  vars: (id: string) => call<{ vars: Record<string, string> }>("GET", `${one(id)}/env`),
  /** Resolve a note left on its page (the note's review id): the page's button stops listing it. */
  resolveNote: (id: string, note: string) => call<{ resolved: string }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/resolve`, {}),
  /** A note's assignee and priority (`PUT …/notes/{note}/assignment`): what's given is set (`null`
   * clears it), the rest stays; a new assignee is mailed once. Both as they read now. */
  assignNote: (id: string, note: string, change: Partial<NoteAssignment>) => call<NoteAssignment>("PUT", `${one(id)}/notes/${encodeURIComponent(note)}/assignment`, change),
  /** Its recent GETs (and kept writes, on copies) replayed against main's preview, in the background (`replay` has it at its head). */
  replay: (id: string) => call<NonNullable<Preview["replay"]>>("POST", `${one(id)}/replay`, {}),
  /** The open notes on its pages (the page's own list), each with the work item made of it and
   * its reviewer's own requests through roll before it (`requests`: at most 50, newest first,
   * the last two minutes before its form opened; a guest's and a fork's preview's marked `outside`),
   * and whether it keeps a session replay (`recording`: `noteRecording` reads it). */
  notes: (id: string) =>
    call<{ notes: { id: string; path: string; note: string; by: string; replies: { id: string; note: string; by: string; at: number; outside?: boolean }[]; work?: { number: number; url: string }; assignee?: string; priority?: NotePriority; requests?: RequestLine[]; recording?: boolean }[] }>("GET", `${one(id)}/notes`),
  /** A note (`feedbackBody`) or a reply to one (`replyBody`) on a preview of no change, which
   * keeps it itself, posted as the caller (a change's preview's are reviews on the change: 409). */
  postNote: (id: string, body: string) => call<{ id: string }>("POST", `${one(id)}/notes`, { body }),
  /** The draft this note was posted from (`fb_draft`, the token the page's button got for it):
   * its author's only, once. The page that kept the reviewer's text then lets go of it. */
  claimDraft: (id: string, note: string, draft: string) => call<{ note: string; draft: true }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/draft`, { draft }),
  /** Its reviewer's session replay (`fb_recording`, a token the page's button got when the note
   * was sent), kept as the note's: its author's only, once. */
  attachRecording: (id: string, note: string, recording: string) => call<{ note: string; recording: true }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/recording`, { recording }),
  /** A kept session's replay up to `at` (its clock, ms) kept as the note's ("Note this moment"):
   * its author's only, once. */
  attachSession: (id: string, note: string, session: string, at: number) => call<{ note: string; recording: true }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/recording`, { session, at: Math.max(0, Math.round(at)) }),
  /** The team's sessions kept without a note, newest first, and the project's rule (`on`, `days`). */
  sessions: (id: string) => call<{ sessions: PreviewSession[]; on: boolean; days: number }>("GET", `${one(id)}/sessions`),
  /** Its reviewer's own requests through roll (`fb_through`, a token the page's button got),
   * kept as the note's: its author's only, once. How many lines. */
  attachRequests: (id: string, note: string, through: string) => call<{ note: string; requests: number }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/requests`, { through }),
  /** The picture its reviewer took of their own tab on the page (`fb_screen`, a token the page's
   * button got), kept as the note's: its author's only, once. */
  attachScreen: (id: string, note: string, screen: string) => call<{ note: string; crop_own: true }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/screen`, { screen }),
  /** The bots the caller may ask about the preview (`GET …/{id}/ask`): roll code's own mention
   * list for its change, or none with `why` (a fork's preview, no change, no write on the repo). */
  askable: (id: string) => call<Askable>("GET", `${one(id)}/ask`),
  /** The caller asks a bot about a note, or (no `note`) about the preview's failure
   * (`POST …/{id}/ask`): their own comment on the change through roll code, which wakes the bot
   * as a mention typed there does. The same `key` again answers the comment it made then. */
  askBot: (id: string, ask: { bot: string; note?: string; text?: string; key?: string }) => call<BotAsked>("POST", `${one(id)}/ask`, ask),
  /** The note made a work item on its change's repo by roll (once a note; a guest's marked as outside the team's words). */
  noteWork: (id: string, note: string) => call<{ number: number; url: string }>("POST", `${one(id)}/notes/${encodeURIComponent(note)}/work`, {}),
  /** The mail its services sent, caught instead of delivered (newest first; the last 50). */
  mail: (id: string) => call<{ mail: CaughtMail[] }>("GET", `${one(id)}/mail`),
  /** One caught message as it was sent, as text. */
  mailText: async (id: string, mail: string) => {
    const res = await fetch(apiUrl(`${one(id)}/mail/${encodeURIComponent(mail)}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
    onApiStatus(res.status);
    if (!res.ok) throw new Error(`${res.status} ${res.statusText}`.trim());
    return res.text();
  },
  /** Each data branch's connection, as its services get it (its own credentials, never the parent's). */
  connections: (id: string) => call<{ branches: { kind: PreviewKind; parent: string; vars: Record<string, string> }[] }>("GET", `${one(id)}/connect`),
  /** Set or (`null`) remove some of its own variables; its services redeploy with them. */
  setVars: (id: string, vars: Record<string, string | null>) => call<{ vars: Record<string, string> }>("PUT", `${one(id)}/env`, { vars }),
  sleep: (id: string) => call<Preview>("POST", `${one(id)}/sleep`),
  wake: (id: string) => call<Preview>("POST", `${one(id)}/wake`),
  /** Re-branches every resource, or the ones named (`"<kind>:<parent>"`). */
  reset: (id: string, resources?: string[]) => call<Preview>("POST", `${one(id)}/reset`, resources?.length ? { resources } : {}),
  /** An earlier push it no longer keeps, kept again in place of its service's oldest kept one (its link starts it on the next request). */
  startPush: (id: string, revision: string, service?: string) => call<Preview>("POST", `${one(id)}/pushes/${encodeURIComponent(revision)}/start`, service ? { service } : {}),
  /** Rehearse its release on today's data (its next converge does). */
  rehearse: (id: string) => call<Preview>("POST", `${one(id)}/rehearse`, {}),
  /** Its restore points (its Postgres data saved, to put back later), oldest first, and how many it may keep. */
  restorePoints: (id: string) => call<{ points: RestorePoint[]; max: number }>("GET", `${one(id)}/restore-points`),
  savePoint: (id: string, label: string) => call<RestorePoint>("POST", `${one(id)}/restore-points`, { label }),
  /** Puts the data back as the point left it (its next converge; the services sleep meanwhile, no seed). */
  restorePoint: (id: string, point: string) => call<Preview>("POST", `${one(id)}/restore-points/${encodeURIComponent(point)}/restore`),
  deletePoint: (id: string, point: string) => call<null>("DELETE", `${one(id)}/restore-points/${encodeURIComponent(point)}`),
  /** Its latest requests through roll, newest first (roll's runtime; a roll apps instance's are roll apps'). */
  requests: (id: string) => call<{ requests: RequestLine[] }>("GET", `${one(id)}/requests`),
  /** What its running services use right now (cores of CPU, resident memory, the memory each runs with). */
  metrics: (id: string) => call<{ services: ServiceMetrics[] }>("GET", `${one(id)}/metrics`),
  /** What happened to previews after `after`; with `wait` (1–25 s), the answer waits that long for one when there's none yet. */
  events: (after = 0, limit = 100, wait?: number) => call<{ events: PreviewEvent[]; next: number }>("GET", `/v1/previews/events${query({ after, limit, wait })}`),
  /** Where to follow the events from: the newest seq, so only what happens next is read. */
  latestEvent: () => call<{ events: PreviewEvent[]; next: number }>("GET", "/v1/previews/events?latest=1"),
  /** Its services' errors in the last `minutes` (5–1440, 60 by default, rounded up to 15-minute steps), grouped, newest first; masked as its logs are. */
  errors: (id: string, minutes?: number) => call<{ minutes: number; groups: ErrorGroup[] }>("GET", `${one(id)}/errors${query({ minutes })}`),
  /** How many errors its services wrote in that span (a list's rows: nothing to mask, so no values are read). */
  errorCount: (id: string, minutes?: number) => call<{ minutes: number; count: number }>("GET", `${one(id)}/errors/count${query({ minutes })}`),
  /** A login shell in a running `roll.toml` service (started if it sleeps, kept awake while open; admin). */
  openShell: (id: string, body: { service?: string; cols: number; rows: number }) => call<{ id: string }>("POST", `${one(id)}/shell/sessions`, body),
  shellKeys: (id: string, sh: string, data: string) => call<null>("POST", `${one(id)}/shell/sessions/${encodeURIComponent(sh)}/keys`, { data }),
  resizeShell: (id: string, sh: string, size: { cols: number; rows: number }) => call<null>("POST", `${one(id)}/shell/sessions/${encodeURIComponent(sh)}/resize`, size),
  closeShell: (id: string, sh: string) => call<null>("DELETE", `${one(id)}/shell/sessions/${encodeURIComponent(sh)}`),
  /** Its recent traces (the project's `traces`), newest first, masked. */
  traces: (id: string, minutes?: number) => call<{ minutes: number; traces: TraceSummary[] }>("GET", `${one(id)}/traces${query({ minutes })}`),
  /** Each route's time from its traces against main's preview's same route, the slower ones first. */
  routes: (id: string, minutes?: number) => call<{ minutes: number; main: string | null; routes: RouteTime[] }>("GET", `${one(id)}/routes${query({ minutes })}`),
  /** One trace's spans, oldest first, masked. */
  trace: (id: string, trace: string) => call<{ trace: string; spans: TraceSpan[]; repeated?: Repeated | null }>("GET", `${one(id)}/traces/${encodeURIComponent(trace)}`),
  logs: (id: string, opts: { service?: string; lines?: number } = {}) =>
    call<{ service: string; lines: string[]; kept?: KeptOutput[] }>("GET", `${one(id)}/logs${query(opts)}`),
  /** One kept start's or job's output (`kept` in `logs` lists them): at the head's newest attempt when `attempt` isn't given. */
  keptLogs: (id: string, k: { head: string; attempt?: number; what: string }) =>
    call<{ kept: KeptOutput; lines: string[] }>("GET", `${one(id)}/logs${query({ head: k.head, attempt: k.attempt, ...logTarget(k.what) })}`),
  /** Newest first. */
  activity: (id: string) => call<PreviewActivity[]>("GET", `${one(id)}/activity`),
  visitors: (id: string) => call<PreviewVisitor[]>("GET", `${one(id)}/visitors`),
  /** Your own setting for previews' mail about notes, in every project (a signed-in person's; the operator has none). */
  myMail,
  setMyMail,
  settings: (projectId: string) => call<PreviewSettings>("GET", `${project(projectId)}/settings`),
  /** The rules as saved; `warnings` when the patch named a check rule both under `checks` and by its old name under `github` (`checks`'s kept), or masks columns its database hides more of (that stays hidden). */
  /** 403 `lasting_approval_required` (with `lasting` and `project`, to ask roll secrets with) when the rules let trusted previews read an environment whose reveals wait on approval and no approval for that is waiting; `lasting_needed`: rules saved before that still wait on one (docs/previews.md, "Secrets"). */
  putSettings: (projectId: string, patch: SettingsPatch) => call<PreviewSettings & { warnings?: string[]; lasting_needed?: Lasting[] }>("PUT", `${project(projectId)}/settings`, patch),
  usage: (projectId: string) => call<PreviewUsage>("GET", `${project(projectId)}/usage`),
  /** Columns of the project's branched data that look like people's data and aren't masked. */
  maskSuggestions: (projectId: string) => call<MaskSuggestions>("GET", `${project(projectId)}/mask-suggestions`),
  /** The `[preview]` roll suggests for each of the project's repos without one. Nothing is applied: `addPreview` opens the change. */
  suggest: (projectId: string) => call<PreviewSuggestions>("GET", `${project(projectId)}/suggest`),
  /** What a subset of `resource` (`postgres:<ref>`) would keep under `rules` (a draft; without
   * it, the saved ones). Reads the parent's statistics: only when asked. */
  subsetEstimate: (projectId: string, resource: string, rules?: SubsetRule) =>
    call<SubsetEstimate>("POST", `${project(projectId)}/subset-estimate`, rules ? { resource, rules } : { resource }),
  /** What would stop the saved `seed.base` from applying, and what its base isn't keyed by. Read only. */
  seedBase: (projectId: string) => call<SeedBaseCheck>("GET", `${project(projectId)}/seed-base`),
  bypass: (projectId: string) => call<PreviewBypass>("GET", `${project(projectId)}/bypass`),
  /** A new secret (the old one stops working), shown only in this answer. */
  rotateBypass: (projectId: string) => call<PreviewBypass>("POST", `${project(projectId)}/bypass`),
  deleteBypass: (projectId: string) => call<void>("DELETE", `${project(projectId)}/bypass`),
  hooks: (projectId: string) => call<{ hooks: PreviewHook[] }>("GET", `${project(projectId)}/hooks`),
  /** A new hook; `path` (its secret URL) is only in this answer. */
  createHook: (projectId: string, name: string, branches: string[]) => call<{ hook: PreviewHook; path: string }>("POST", `${project(projectId)}/hooks`, { name, branches }),
  deleteHook: (projectId: string, id: string) => call<void>("DELETE", `${project(projectId)}/hooks/${encodeURIComponent(id)}`),
  /** The project's flows (typed values only said to be set), and who made, changed or deleted them lately. */
  flows: (projectId: string) => call<{ flows: PreviewFlow[]; log: FlowLogEntry[] }>("GET", `${project(projectId)}/flows`),
  /** One flow with its typed values, for its editor (the project's admins). */
  flow: (projectId: string, id: string) => call<{ flow: PreviewFlow }>("GET", `${project(projectId)}/flows/${encodeURIComponent(id)}`),
  /** A flow made on the server from a kept session's or a note's replay on `preview`; `said`: what it left out. */
  makeFlow: (projectId: string, name: string, from: { preview: string; session: string } | { preview: string; note: string }) =>
    call<{ flow: PreviewFlow; said: string[] }>("POST", `${project(projectId)}/flows`, { name, ...from }),
  /** A flow made from steps (a Playwright test read in the browser, `lib/flow-playwright-import.ts`):
   * its typed steps' values in `given`, by the step's number (a value of its own, sealed, or `$NAME`,
   * the preview's variable); it runs on `service` of `repo`'s previews. */
  importFlow: (projectId: string, body: { name: string; repo?: string; service: string; page: string; steps: FlowStep[]; given: Record<string, string>; spec?: string }) =>
    call<{ flow: PreviewFlow; said: string[] }>("POST", `${project(projectId)}/flows`, body),
  /** Renamed, or its steps replaced within what its recording gave; `version`: the one read (a 409 when it moved). */
  updateFlow: (projectId: string, id: string, edit: { name?: string; steps?: FlowStep[]; version?: number }) =>
    call<{ flow: PreviewFlow }>("PUT", `${project(projectId)}/flows/${encodeURIComponent(id)}`, edit),
  deleteFlow: (projectId: string, id: string) => call<void>("DELETE", `${project(projectId)}/flows/${encodeURIComponent(id)}`),
};

/** Server-sent events in `text` (after `rest`, what was left of the last chunk): the complete
 * events, and what's left over. */
export function parseSse(rest: string, text: string): { events: { event: string; data: string }[]; rest: string } {
  let raw = rest + text;
  // A \r at the very end may be the first half of a \r\n split across chunks: wait for the next.
  const held = raw.endsWith("\r") ? "\r" : "";
  if (held) raw = raw.slice(0, -1);
  const all = raw.replace(/\r\n?/g, "\n");
  const blocks = all.split("\n\n");
  const left = (blocks.pop() ?? "") + held;
  const events = blocks.flatMap((b) => {
    let event = "message";
    const data: string[] = [];
    for (const line of b.split("\n")) {
      if (line.startsWith("event:")) event = line.slice(6).trim();
      else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
    }
    return data.length ? [{ event, data: data.join("\n") }] : [];
  });
  return { events, rest: left };
}

/** One error in a preview's service's output, grouped (a stack trace joined from its lines, or an error line): how many, first and last seen (ms), and the newest one whole. `fingerprint` names the group (keyed per process: not stable across restarts). */
export type ErrorGroup = { service: string; fingerprint: string; kind: string; title: string; count: number; first_seen: number; last_seen: number; sample: string; /** The trace its newest sample names, when the preview keeps it. */ trace?: string };

/** A running service's use right now: cores of CPU, resident bytes (an instance's, on roll apps), and the MB it runs with. */
/** Something that happened to a preview (`GET /v1/previews/events`). */
export type PreviewEvent = { seq: number; at: number; kind: "created" | "ready" | "failed" | "visual_change" | "browser_checks_passed" | "browser_checks_failed" | "note" | "deleted"; project: string; preview: string; change: string | null; data: { head?: string } & Partial<PreviewNoteEventData> };
/** A `note` event's data: a note or a reply said on a preview (`note`: its first 280 characters; `mentions`: the handles it mentions of people who can open the project's previews). */
export type PreviewNoteEventData = { id: string; reply_to: string | null; path: string | null; branch: string | null; by: string; outside: boolean; note: string; mentions: string[] };
export type ServiceMetrics = { service: string; cpu: number; memory_bytes: number; memory_mb: number };

/** One of a preview's recent traces: its root span's name and service, when (ms), how long, how many spans, whether any failed. */
/** The span inside a slower route whose time grew most against main's preview's: where the time went. */
export type GrewSpan = { span: string; ms: number; main_ms: number };
/** A database statement a trace runs many times (an N+1), its literals taken out. */
export type Repeated = { statement: string; count: number };
export type TraceSummary = { trace: string; name: string; service: string; start_ms: number; ms: number; spans: number; error: boolean; repeated?: Repeated | null };
/** A route's time from a preview's traces (a root span's name): how many, p50 and p95 (ms), main's preview's p50 for it, and whether it's clearly slower. */
export type RouteTime = { name: string; count: number; p50_ms: number; p95_ms: number; main_p50_ms: number | null; main_count: number; slower: boolean; repeated?: Repeated | null; grew?: GrewSpan | null; /** Its budget (`checks.budget.routes`), and whether its p50 is over it. */ budget_ms?: number | null; over_budget?: boolean };
/** A span of a trace (times in Unix nanoseconds), its attributes as name/value pairs. */
export type TraceSpan = { trace: string; span: string; parent?: string; name: string; service?: string; start: number; end: number; error?: boolean; attrs?: [string, string][] };

/** A request to a preview's service through roll: when (ms), the method, the path (never the query), the status, ms until the answer's headers,
 * and its trace where the project keeps traces (on a note: only one the preview still keeps). `outside`: its path is a fork's code's or a guest's words. */
export type RequestLine = { at: number; service: string; method: string; path: string; status: number; ms: number; trace?: string; outside?: boolean };

/** A start's or a job's output a preview keeps, past its container: `what` is `service:<name>`,
 * `build:<service>`, `release`, `seed`, `rehearsal` or `teardown`; `attempt` the converge's at `head` (1 on). */
export type KeptOutput = { head: string; attempt: number; what: string; at: number; ok: boolean; cut: boolean; chars: number };

/** The jobs whose output a preview keeps and follows live (`…/logs?job=`). */
export const LOG_JOBS = ["release", "seed", "rehearsal", "teardown"] as const;

/** `service:<name>` or a job, as the logs route's query names it. */
export const logTarget = (what: string): { service: string } | { job: string } => (what.startsWith("service:") ? { service: what.slice("service:".length) } : { job: what });

/** A failed preview's retry in words: "attempt 3, next try in 2 min" (the attempt that's next),
 * "attempt 3, trying now" once it's due or under way; null while nothing has failed. */
export function retryWords(p: Pick<Preview, "state" | "attempts" | "next_at">, now: number): string | null {
  if (p.state !== "failed" || !p.attempts) return null;
  const next = `attempt ${p.attempts + 1}`;
  if (p.next_at == null || p.next_at <= now) return `${next}, trying now`;
  const s = Math.ceil((p.next_at - now) / 1000);
  return `${next}, next try in ${s < 60 ? `${s} s` : `${Math.ceil(s / 60)} min`}`;
}

/** A service's (`{service}`) or a running job's (`{job}`) last `lines`, then its output as it
 * comes (`…/logs?follow=1`, read with the operator's headers, which EventSource can't send).
 * Resolves when the stream ends or `signal` aborts it. */
export async function followLogs(id: string, target: { service: string } | { job: string }, lines: number, onLine: (l: string, stderr: boolean) => void, signal: AbortSignal): Promise<void> {
  const res = await fetch(apiUrl(`${one(id)}/logs${query({ ...target, lines, follow: 1 })}`), withSession({ headers: apiHeaders(), cache: "no-store", signal }));
  onApiStatus(res.status);
  if (!res.ok || !res.body) {
    const data = await res.json().catch(() => null);
    throw new Error(data?.error ?? `${res.status} ${res.statusText}`.trim());
  }
  const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
  let rest = "";
  for (;;) {
    const { value, done } = await reader.read();
    if (done) return;
    const parsed = parseSse(rest, value);
    rest = parsed.rest;
    // A stderr line is `event: stderr`; a stdout one the default event.
    for (const e of parsed.events) if (e.event === "message" || e.event === "stderr") onLine(e.data, e.event === "stderr");
  }
}

/** A preview's shell's screen: base64 chunks, the scrollback first, then `onClosed`. */
export function followShell(id: string, sh: string, opts: ScreenHandlers): () => void {
  return followScreen(`${ROLL_API}${one(id)}/shell/sessions/${encodeURIComponent(sh)}/screen`, () => apiHeaders() ?? {}, opts);
}

/** A restore point: the preview's data saved at `at` (ms), `data` naming what it holds (`<kind>:<parent>`). */
export interface RestorePoint {
  id: string;
  label: string;
  by: string;
  at: number;
  data: string[];
}

/** A resource as the reset body and the settings name it. */
export const resourceId = (r: Pick<PreviewResource, "kind" | "parent">) => `${r.kind}:${r.parent}`;

/** A look at a data branch (`GET …/data/{resource}`): its tables, or a table's first rows, read as
 * the branch's own role. */
export type Browse = { tables: { name: string; rows: number }[] } | { table: string; columns: string[]; rows: (string | null)[][]; more: boolean };

/** Work in progress: the list polls quickly while any preview is in one of these. */
export const BUSY: ReadonlySet<PreviewState> = new Set(["creating", "updating", "deleting"]);

/** Production's environment names (crates/roll-previews `is_production`). */
export const isProduction = (env: string) => ["production", "prod", "live"].includes(env.toLowerCase());

/** The URL to open: with the access token when the preview is private, and (a preview's own) at the page its change is about. */
export const openUrl = (x: { url: string | null; share_url?: string | null; open_url?: string }) => x.open_url ?? x.share_url ?? x.url ?? undefined;

/** How a load compares with the default branch's, past the noise (100 ms and a tenth): "300 ms slower than main"; the comment says the same. */
export function thanMain(now: number, main: number | null | undefined, branch: string): string | null {
  if (main == null) return null;
  const d = now - main;
  if (Math.abs(d) < 100 || Math.abs(d) * 10 < main) return null;
  const t = Math.abs(d) < 1000 ? `${Math.abs(d)} ms` : `${(Math.abs(d) / 1000).toFixed(1)} s`;
  return `${t} ${d > 0 ? "slower" : "faster"} than ${branch}`;
}
