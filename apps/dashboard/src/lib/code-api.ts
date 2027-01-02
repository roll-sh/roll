/**
 * roll code: the control-plane API (`/v1/code/...`, crates/code-control/src/api.rs). Owners,
 * repos, the read/write API agents use instead of a checkout, changes, work items, checks,
 * previews, the landing event feed and the GitHub App. The contract is docs/code/http-api.md.
 *
 * Repos are addressed by full name, `owner/name`, everywhere.
 */

import { getToken, requestSignIn } from "./code-token";
import { ApiError, codeCall, patiently } from "./code-call";
import { withReauth } from "./reauth";
import { ROLL_API } from "./roll-api";
import type { WorkPerson } from "./bots-api";
import { streamSse } from "./sse";
import type { ChangeQuery, WorkQuery } from "./change-query";

// ── owners and names ──

export type OwnerKind = "user" | "org";

export interface Owner {
  name: string;
  kind: OwnerKind;
  display_name: string;
  bio: string | null;
  url: string | null;
  created_at: number;
  repos_count: number;
  /** On `GET /owners/{owner}`: landings a day for the last 365 days, oldest first, across the repos the caller reads. */
  merges_yearly?: number[];
  /** A person's choice: whether their agent and token usage is on their profile for everyone. */
  show_usage?: boolean;
}

/** A count in one repo; `repo` is null for the repos this caller can't read, summed. */
export interface RepoCount {
  repo: string | null;
  count: number;
}

/** An organisation as a profile names it: only one whose membership the person made public. */
export interface ProfileOrg {
  name: string;
  display_name: string;
  bio: string | null;
  repos_count: number;
  members_count: number;
}

/** One kind of contribution a day, oldest first, from `start` (a unix day, UTC). */
export interface ProfileContributions {
  start: number;
  landings: number[];
  agent_landings: number[];
  changes: number[];
  reviews: number[];
}

export interface ProfileTotals {
  landings: number;
  agent_landings: number;
  changes: number;
  reviews: number;
}

/** A month (`2026-12`) of contributions by repo. Landings include the ones an agent wrote. */
export interface ProfileMonth {
  month: string;
  landings: RepoCount[];
  changes: RepoCount[];
  reviews: RepoCount[];
}

/** One day by repo (`?day=`); here landings leave out the ones an agent wrote. */
export interface ProfileDay {
  day: number;
  landings: RepoCount[];
  agent_landings: RepoCount[];
  changes: RepoCount[];
  reviews: RepoCount[];
}

export interface ProfileUsageDay {
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
}

/** Agent and token usage, the last 30 days oldest first. `public` false: only its owner is reading it. */
export interface ProfileUsage {
  public: boolean;
  days: ProfileUsageDay[];
  models: { model: string; tokens: number }[];
}

/** A person's public profile (`GET /owners/{owner}/profile`): the last 365 days, or one calendar year. */
export interface OwnerProfile {
  followers: number;
  following: number;
  viewer_follows: boolean;
  orgs: ProfileOrg[];
  pins: Repo[];
  /** A person's: the repos of others they contributed to that the caller reads, the most first (what they can pin besides their own). */
  contributed?: Repo[];
  contributions: ProfileContributions;
  /** The years with a contribution, newest first. */
  years: number[];
  totals: ProfileTotals;
  activity: ProfileMonth[];
  usage: ProfileUsage | null;
  /** How many repos they starred (that this caller can read). */
  stars?: number;
  /** An organisation's people: how many, and the ones this caller may see (who show their membership). */
  people?: { count: number; items: Owner[] };
  /** An organisation's: the one it's affiliated with, and those affiliated with it, that this caller may know of. */
  affiliated?: { parent: AffiliatedOrg | null; orgs: AffiliatedOrg[] };
  day?: ProfileDay | null;
}

/** An organisation affiliated with another (docs/orgs.md). */
export interface AffiliatedOrg {
  name: string;
  display_name: string;
  bio?: string | null;
  repos_count: number;
  members_count: number;
  /** Everyone sees that they're affiliated; else only their people do. */
  public: boolean;
}

export type NameReason = "taken" | "reserved" | "invalid" | "kept_for";

export interface NameCheck {
  name: string;
  available: boolean;
  reason: NameReason | null;
  message: string | null;
  /** `kept_for`: a well-known name is for whoever proves that this domain is theirs (an owner's name only). */
  domain?: string | null;
}

// ── repos ──

/** `queue`: nothing lands on the default branch untested. The server still accepts the old name `required_checks`. */
export type LandPolicy = "post_merge" | "queue";
export type Visibility = "public" | "private";

export interface CodeStats {
  /** Changesets landed on any ref since 00:00 UTC. */
  merges_today: number;
  /** Landing rate over the last minute. */
  merges_per_s: number;
  /** Changes waiting for the lander and in the merge queue. */
  queue_depth: number;
}

export interface CodeInfo {
  storage: string;
  /** Base of clone URLs, e.g. `https://roll.sh` or `http://127.0.0.1:7070/git`. */
  git_url: string;
  repos: number;
  stats: CodeStats;
  github: { configured: boolean };
  /** Whether the server wants tokens, and who this request's token is. */
  auth: {
    required: boolean;
    /** The token is rolld's operator token (`ROLL_ADMIN_TOKEN`): every product's API takes it. */
    operator?: boolean;
    caller: {
      kind: "admin" | "owner" | "anonymous" | "invalid";
      owner: string | null;
      /** A signed-in person's reach into their orgs' owners, by owner name (docs/orgs.md). */
      orgs?: Record<string, { repos: "read" | "write" | "admin" | null; manages: boolean }>;
    };
  };
  /** The admin's only: the reseal after a deployment-key rotation (docs/secrets.md, "Key rotation"). */
  reseal?: {
    key?: string;
    resealed: "all" | number | null;
    unopened?: number;
    finished_at?: number | null;
  };
}

export interface RepoStats extends CodeStats {
  changesets: number;
  open_changes: number;
  open_work: number;
  contributors: number;
  /** Merges per day, oldest first, for the last 30 days (sparklines). Optional in the contract. */
  merges_daily?: number[];
  /** Changes in the merge-queue batch being tested right now; 0 when none. */
  queue_batch?: number;
}

export type MirrorState = "ok" | "pending" | "error" | "paused";

export interface GithubLink {
  installation_id: number;
  owner: string;
  repo: string;
  /** https://github.com/owner/repo */
  url: string;
  /** Whether branch protection on the default branch lets only the roll App push. `null` = unknown. */
  default_branch_protected: boolean | null;
  /** Whether the GitHub repository is private, as last seen. Absent on older links. */
  private?: boolean;
  /** GitHub's ids for the repository and its owner (previews' CI tokens are pinned to them). Absent on older links until GitHub's next delivery. */
  repository_id?: number;
  repository_owner_id?: number;
  mirror: {
    state: MirrorState;
    last_push_at: number | null;
    /** Landed commits not yet pushed to GitHub. */
    behind: number;
    error: string | null;
  };
}

/** The hosts roll code connects to (docs/code/hosts.md). */
export type HostKind = "github" | "gitlab" | "bitbucket" | "bitbucket-dc" | "gitea" | "azure" | "git";

export interface HostFeatures {
  issues: boolean;
  changes: boolean;
  hooks: boolean;
  statuses: boolean;
  listing: boolean;
}

export interface HostInfo {
  kind: HostKind;
  name: string;
  /** This server can connect to it. */
  available: boolean;
  /** GitHub goes through roll's App; a plain remote's login goes with the repo. */
  connect: "app" | "token" | "remote";
  default_base_url: string | null;
  needs_base_url: boolean;
  /** Bitbucket: the workspace a connection reaches. */
  needs_workspace: boolean;
  features: HostFeatures;
}

/** A repo's link to its host, the same shape for every host (GitHub's App included). */
export interface Remote {
  kind: HostKind;
  /** The owner's host connection (`hc_…`); null for a plain git remote and for GitHub's App. */
  connection: string | null;
  base_url: string;
  /** The repository's path on the host. */
  path: string;
  /** The host's own id for the repository. */
  id: string | null;
  web_url: string;
  clone_url: string;
  mirror: GithubLink["mirror"];
  remote_head: string | null;
  connected: boolean;
  private: boolean | null;
  default_branch_protected: boolean | null;
  /** roll's webhook on the host; null: roll polls. */
  hook_id: string | null;
  /** Set while roll is still reading the host's merge requests and issues, a budget a look. */
  catching_up: string | null;
  /** What roll couldn't do on the host that a person should know, by merge request ("#12: …"). */
  notes?: string[];
  /** Which product a gitea-kind host is, as its connection learned; absent when unknown. */
  product?: "gitea" | "forgejo";
  installation_id?: number;
}

/** An owner's connection to a host: never its token. */
export interface HostConnection {
  id: string;
  kind: HostKind;
  base_url: string;
  scheme: string | null;
  username: string | null;
  workspace: string | null;
  label: string | null;
  created_by: string | null;
  created_at: number;
  /** Who the token acts as on the host, as its records name them; null until the host says. */
  account: string | null;
  /** Why the host can't say who the token is, when it can't: its comments and approvals aren't read. */
  account_note: string | null;
  /** Which product a gitea-kind host is (Gitea or Forgejo); null when unknown. */
  product: "gitea" | "forgejo" | null;
  /** When the host last refused the token (revoked, expired); null once a call with it works or it's replaced. */
  refused_at?: number | null;
  /** When the token was last replaced in place. */
  replaced_at?: number | null;
  /** `owner/name` of the repos connected through it. */
  repos: string[];
}

export interface HostConnectionInput {
  kind: HostKind;
  base_url?: string;
  token: string;
  scheme?: string;
  username?: string;
  workspace?: string;
  label?: string;
}

export interface HostRepo {
  path: string;
  id: string;
  description: string | null;
  private: boolean;
  archived: boolean;
  default_branch: string | null;
  web_url: string;
  can_push: boolean | null;
  connected_repo: string | null;
}

/** Where a change or work item came from on the repo's host. */
export interface Origin {
  host: HostKind;
  number: number;
  url: string | null;
  /**
   * A change's: who opened its merge request, as the host shows the account. An account on that
   * host, never a roll user's; absent until the host names them, and when roll opened it.
   */
  author?: string;
}

export interface RepoImport {
  state: "importing" | "done" | "error";
  commits: number;
  total: number | null;
  error: string | null;
}

export interface Repo {
  id: string;
  owner: string;
  /** Whether its owner is a person or an organisation (an organisation's portrait is a rounded square); absent from an older API. */
  owner_kind?: OwnerKind;
  name: string;
  /** `owner/name` */
  full_name: string;
  description: string | null;
  visibility: Visibility;
  source: "native" | HostKind;
  default_branch: string;
  /** Changeset id at the tip of the default branch (null for an empty repo). */
  head: string | null;
  head_git: string | null;
  generation: number;
  created_at: number;
  updated_at: number;
  land_policy: LandPolicy;
  /** How its pull requests may land (GitHub's merge methods), and the one they land by unless
   *  they chose another. Absent from an API before they were kept: both, rebasing. */
  land_methods?: LandMethod[];
  default_land_method?: LandMethod;
  /** Checks every change must have passed before it's queued (any source). */
  required_checks: string[];
  /** https://roll.sh/owner/name.git */
  clone_url: string;
  /** https://roll.sh/owner/name */
  web_url: string;
  /** Where else it's kept, for every connected repo: read this rather than `github`. */
  remote: Remote | null;
  github: GithubLink | null;
  import: RepoImport | null;
  /** Bytes per language. */
  languages: Record<string, number>;
  /** Path of the README at head, if any. */
  readme: string | null;
  stats: RepoStats;
  /** How many people starred it, and whether this caller is one of them. */
  stars_count?: number;
  viewer_starred?: boolean;
  /** What it's about, as its owner tagged it: lowercase words, sorted. */
  topics?: string[];
}

export type RepoSource =
  | "native"
  | { github: { installation_id: number; owner: string; repo: string } }
  | { host: { connection: string; path: string } }
  | { git: { url: string; username?: string; token?: string } };

export interface RepoInput {
  owner: string;
  name: string;
  description?: string;
  visibility?: Visibility;
  default_branch?: string;
  source: RepoSource;
}

export interface RepoSettings {
  name?: string;
  description?: string;
  visibility?: Visibility;
  land_policy?: LandPolicy;
  required_checks?: string[];
  default_branch?: string;
  /** Replaces the repo's topics: at most 20, each `a-z0-9-`. */
  topics?: string[];
  land_methods?: LandMethod[];
  default_land_method?: LandMethod;
}

export interface Ref {
  name: string;
  changeset: string;
  git: string | null;
}

/** A release (docs/code/http-api.md, "Releases"): a tag with a title and notes; its downloads are its tag's archives. */
export interface Release {
  id: string;
  tag: string;
  /** Its title: the tag when it has none. */
  name: string;
  /** Markdown. */
  body: string;
  draft: boolean;
  prerelease: boolean;
  /** The newest published release that isn't a prerelease. */
  latest: boolean;
  author: { name: string; display_name: string } | null;
  /** Its tag's changeset now; null once the tag is gone, or for a draft whose tag isn't made yet. */
  changeset: string | null;
  /** A draft's: the changeset its tag is made at when it's published (the tag doesn't exist yet). */
  target: string | null;
  /** Its uploaded files, oldest first. */
  assets: ReleaseAsset[];
  git: string | null;
  created_at: number;
  /** Null for a draft. */
  published_at: number | null;
  /** On reads: the release before it as its notes take it (the nearest published one in its tag's
   *  history), for "Changes since"; null without one. */
  previous?: string | null;
}

/** A file uploaded to a release (GitHub's release assets). */
export interface ReleaseAsset {
  id: string;
  name: string;
  size: number;
  content_type: string;
  /** How many times it was downloaded. */
  downloads: number;
  created_at: number;
  /** `sha256:<hex>` of its bytes; null for a file kept before roll took one. */
  digest: string | null;
}

export interface NewRelease {
  tag: string;
  /** Where a new tag is made (a branch, tag or changeset); the default branch. */
  target?: string;
  name?: string;
  body?: string;
  draft?: boolean;
  prerelease?: boolean;
}

// ── reading code ──

export type EntryKind = "file" | "dir" | "symlink" | "submodule";

export interface TreeEntry {
  name: string;
  path: string;
  kind: EntryKind;
  /** Git mode, e.g. `100644`. */
  mode: string;
  size: number | null;
  last_change: { changeset: string; message: string; time: number } | null;
  /** A folder holding only a folder (and so on): the path past it (`main/java`), shown folded. */
  fold?: string;
  /** A submodule's commit, and where it lives (from `.gitmodules`; null when it isn't a web address). */
  /** `at`: its page at the commit, in its host's form (null: link `url`). */
  submodule?: { commit: string; url: string | null; at?: string | null };
}

export interface Tree {
  rev: string;
  changeset: string;
  path: string;
  entries: TreeEntry[];
  /** Why some entries have no last change: a folder of more than 200, or older than the scan. */
  last_change_limit?: "entries" | "history" | "busy" | null;
}

export interface Readme {
  path: string;
  /** Rendered, sanitized GitHub-flavoured markdown. */
  html: string;
}

/** Every file path at a revision, for the file finder. Not in the contract yet; see `paths()`. */
export interface Paths {
  changeset: string;
  paths: string[];
  truncated: boolean;
}

export interface Signature {
  name: string;
  email: string;
  /** Unix seconds. */
  time: number;
  /** The roll person whose address it is, where they have a hand in the repo. Who the commit says it's by, never proof. */
  handle?: string;
}

export interface ChangesetSummary {
  id: string;
  git_commit: string | null;
  generation: number;
  parents: string[];
  author: Signature;
  message: string;
  /** In a list: the message is longer than what's here (64 KiB); the changeset has all of it. */
  message_cut?: boolean;
  files_changed: number;
}

export interface FileDiff {
  path: string;
  /** A renamed file's old name. */
  old_path: string | null;
  /** `renamed`: under a new name, the same bytes (an exact rename; its patch is empty) or half its
   *  lines kept (a rename with edits; its patch is the old file's against the new one's). */
  change: "added" | "modified" | "deleted" | "renamed";
  mode: string | null;
  old_mode: string | null;
  binary: boolean;
  additions: number;
  deletions: number;
  /** Unified diff (null for binary or very large files). */
  patch: string | null;
}

export interface Changeset extends ChangesetSummary {
  committer: Signature;
  files: FileDiff[];
  /** `GET /changesets/{id}`: the change it landed as, where one did. */
  change?: { number: number; title: string; outside?: boolean } | null;
}

/** Who CODEOWNERS (at the default branch's head) says owns a path. */
export interface PathOwners {
  path: string;
  owners: string[];
  rule: { pattern: string; line: number } | null;
  /** Where CODEOWNERS was read; null without one. */
  file: string | null;
  at: string | null;
}

/** Where a name is defined and the files that use it, from the default branch's index. */
export interface SymbolLookup {
  name: string;
  /** The indexed head (the default branch) the paths and lines are at; null before anything landed. */
  head: string | null;
  definitions: { name: string; path: string; line: number; kind: string }[];
  /** Most uses first; `lines` are the first few. */
  references: { path: string; count: number; lines: number[] }[];
  definitions_truncated: boolean;
  references_truncated: boolean;
}

export interface Compare {
  base: string;
  head: string;
  /** Where head left base: `files` are against it (null: base's tree, for `merge_base_missing`). */
  merge_base: string | null;
  /** Why there's no merge base: no shared history, or too far apart for the walk to find it. */
  merge_base_missing: "unrelated" | "too_far" | null;
  /** Base's changesets head lacks: 0 when base is on head's line; null past the walk. */
  behind: number | null;
  /** More changesets than the answer lists (250). */
  changesets_truncated: boolean;
  /** Every file that differs; `files` holds the first 1,000. */
  files_total: number;
  files_truncated: boolean;
  changesets: ChangesetSummary[];
  files: FileDiff[];
}

export interface Page<T> {
  items: T[];
  cursor: string | null;
}

/** A page of history. Following a file's renames (`follow`): `path` on an item it had another name
 *  in, and `cursor_path`, the name the next page goes on with (sent as `path` with the cursor). */
export interface HistoryPage extends Page<ChangesetSummary & { path?: string }> {
  cursor_path?: string;
}

/** A file to write: content as text, as base64, or a delete. */
export type FileWrite = { content: string; mode?: string } | { content_b64: string; mode?: string } | { delete: true };

export interface WriteChangeset {
  /** null: an empty repo's first commit. */
  base: string | null;
  message: string;
  author?: { name: string; email: string };
  files: Record<string, FileWrite>;
}

export type LandResult =
  | { status: "landed"; changeset: string; git_commit: string | null; ref: string; generation: number }
  | { status: "conflict"; error: string | null; paths: string[]; head: string }
  /** `queue` policy: the change waits in the merge queue (202). */
  | { status: "queued"; position: number | null; queue_id: string; change: Change }
  /** It can't be queued or land yet (422). */
  | { status: "blocked"; error: string; blockers: Blocker[] };

/** How a pull request lands: its commits as they are (rebased), or one commit (squash). */
/** A person watching a repo: what they take part in (the default), all its activity, or only mentions. */
export type WatchLevel = "participating" | "all" | "ignore";

/** A milestone as an issue or a pull request names it. */
export interface MilestoneRef {
  number: number;
  title: string;
}

/** A repo's milestone (GitHub's; docs/code/http-api.md, "Milestones"): a numbered goal with an
 *  optional due day, and how many of its issues and pull requests are open and finished. */
export interface Milestone extends MilestoneRef {
  description: string;
  /** A day, `YYYY-MM-DD`. */
  due_on: string | null;
  state: "open" | "closed";
  open_issues: number;
  closed_issues: number;
  open_changes: number;
  closed_changes: number;
  created_at: number;
  updated_at: number;
  closed_at: number | null;
}

/** A person's own canned comment (GitHub's saved replies). */
export interface SavedReply {
  id: string;
  title: string;
  body: string;
  created_at: number;
  updated_at: number;
}

/** A person given read or write on one repo (docs/code/collaborators.md), or invited to be; or an org whose people all have it. */
export interface Collaborator {
  name: string;
  /** Absent from an older server, which only knows people. */
  kind?: "user" | "org";
  display_name: string | null;
  permission: "read" | "write";
  /** `paused`: only a project let them in, and their role there gives them nothing now. */
  state: "invited" | "accepted" | "paused";
  invited_by: string | null;
  created_at: number;
  accepted_at: number | null;
  /** The projects that let them in. `name`: null for one the viewer can't see. */
  through?: { project: string; name: string | null; permission: "read" | "write"; paused?: true }[];
}

/** An invitation waiting for the signed-in person's answer. */
export interface RepoInvitation {
  /** `owner/name`. */
  repo: string;
  permission: "read" | "write";
  invited_by: string | null;
  created_at: number;
  expires_at: number;
}

/** A repo's comment picture as its writers list them (`GET …/attachments`). */
export interface RepoPicture {
  id: string;
  name: string;
  content_type: string;
  size: number;
  /** Who uploaded it: a person's name, or `bot:<id>`. */
  by: string | null;
  /** Something in the repo links it: it counts against the repo's 2 GiB. */
  linked: boolean;
  /** Uploaded by someone who didn't write the repo. */
  outside: boolean;
  created_at: number;
  url: string;
}

export interface MilestoneInput {
  title?: string;
  description?: string;
  due_on?: string | null;
  state?: "open" | "closed";
}
export type LandMethod = "rebase" | "squash";
export type Lane = "urgent" | "normal";

// ── changes, checks, previews ──

export type ChangeState = "open" | "queued" | "landed" | "conflict" | "closed";

/** Why a change can't be queued or land right now. New kinds may come: show unknown ones by message. */
export interface Blocker {
  kind:
    | "state"
    | "draft"
    | "untrusted"
    | "settings"
    | "ci"
    | "checks"
    | "needs_approval"
    | "needs_codeowner"
    | "rules_unread"
    | "paths_unknown"
    | "changes_requested"
    | "unresolved_threads"
    | "review_pending"
    | "review_required"
    | "base_branch"
    | "visual"
    | "sign_off"
    | "secret_leak"
    | "secret_missing"
    | "secret_unstored"
    | "secret_unread"
    | "strict"
    | "host_verdict"
    | (string & {});
  message: string;
  /** `secret_leak`, `secret_missing`: the roll secrets key, and the environments it's about. */
  key?: string;
  environments?: string[];
  /** `secret_unstored`: where the credential is (1-based line), and the fingerprint `.roll/secrets-allow` names to keep it. */
  path?: string;
  line?: number;
  fingerprint?: string;
  /** `secret_unstored`: whether it works, as its provider answered (roll secrets' validity checks, when the project has them on). */
  validity?: CredentialValidity;
  /** `secret_leak`: where a person may rotate the key (a managed credential, in a project that doesn't rotate leaked keys on its own). */
  rotate?: { environment: string; folder: string }[];
}

/** A credential's validity check (docs/secrets.md, "Is it live?"): never its value. */
export interface CredentialValidity {
  fingerprint: string;
  /** `invalid`: revoked, deleted or never real. */
  result: "live" | "invalid" | "unknown";
  /** The provider's account (an AWS account, a GitHub login, a Slack team). */
  account?: string;
  checked_at?: number;
  /** A live one's kind has a roll rotator: roll secrets' AWS IAM users, or a project's GitHub App tokens. */
  rotator?: "aws-iam" | "github-app";
}

/** Where a `secret_unstored` notice's credential would be stored ("Store in roll"); never its value. */
export interface UnstoredTarget {
  kind: string;
  /** Where the change adds it (1-based line). */
  file: string;
  line: number;
  fingerprint: string;
  /** The suggested key. */
  key: string;
  /** The project roll secrets trusts the repo for. */
  project: { id: string; name: string };
  /** Its environments the caller may read, in order. */
  environments: string[];
  /** The one to suggest (roll.toml's checks' environment, else `development`); null when it has neither. */
  environment: string | null;
  /** The folder (roll.toml's, else `/`). */
  path: string;
}

/** What storing it did: where it went and the read to write instead. Never the value. */
export interface UnstoredStored {
  key: string;
  project: string;
  environment: string;
  path: string;
  file: string;
  line: number;
  /** The file's language's read of the key (`process.env.KEY`). */
  replacement: string;
  /** The environment's change number, or the change request opened where the folder needs approval. */
  change: number | null;
  request: string | null;
}

export type EntryState = "waiting" | "testing" | "bisecting" | "landing" | "ejected" | "landed";

/** A change's latest time in the merge queue. */
export interface QueueInfo {
  id: string;
  /** 1-based while queued; null once it left. */
  position: number | null;
  lane: Lane;
  state: EntryState;
  /** Why it was ejected: one line. */
  error: string | null;
  /** The failing checks' log tail behind `error`, `<check>:\n<tail>` per check. */
  output?: string | null;
  /** `qb_…` while being tested. */
  batch: string | null;
  enqueued_at: number;
  enqueued_by: string | null;
  finished_at: number | null;
}
export type CheckStatus = "queued" | "running" | "success" | "failure" | "cancelled" | "skipped";

export interface Check {
  name: string;
  status: CheckStatus;
  source: "runner" | "external" | "github";
  url: string | null;
  summary: string | null;
  started_at: number | null;
  finished_at: number | null;
  /** What roll CI decided for a runner check, and why (docs/code/ci-decisions.md). */
  decision?: CheckDecision;
  /** A model's read of a failed check (the owner's model features on): advice, never a verdict. */
  diagnosis?: CheckDiagnosis;
}

export interface CheckDiagnosis {
  what: string;
  cause: string;
  look_at: { path: string; why: string }[];
  model: string;
}

/** `POST …/ci/suggest`: a model's `paths` rules, as the roll.toml they'd make. Nothing is applied. */
export interface CiSuggestion {
  suggestions: { check: string; paths: string[]; why: string }[];
  /** A change's `files` input (`roll.toml`); null when nothing usable came back. */
  files: Record<string, { content: string }> | null;
  model: string | null;
  note: string;
}

export type DecisionKind = "run" | "skipped" | "blocked" | "reused" | "tested_tree" | "deferred" | "removed";

export interface CheckDecision {
  kind: DecisionKind;
  reason: string;
  /** `reused` / `tested_tree`: the changeset whose pass stands for this run (`cs_…`). */
  from?: string;
  /** `deferred`: the stage that runs it instead; `reused`: where the pass came from. */
  stage?: "change" | "queue" | "main";
  /** It failed, its history says it's flaky, and it ran once more. */
  retried?: boolean;
  /** roll couldn't run it (its runner, not the check): never a pass. */
  errored?: boolean;
  /** Its tree's roll.toml asks for what can't run (no such image…): the tree's failure. */
  unrunnable?: boolean;
  /** Its run record (`GET …/ci/runs/{run}`): the whole log, timings and cost. */
  run?: number;
  /** `reused` / `tested_tree`: the run whose pass stands for this one, when known. */
  from_run?: number;
  /** `reused` / `tested_tree` / a skip since main's last pass: the owner's own runner (`run_…`) that
   *  pass ran on; absent: roll's own. */
  from_runner?: string;
  /** `reused`: how many files the pass used, all the same here; absent: it stands by its `paths`. */
  used?: number;
  /** `run`: a pass would have stood, and roll ran it anyway, at its own cost, to test that answer. */
  audit?: boolean;
}

// ── CI runs (docs/code/ci-runs.md; docs/code/http-api.md "CI runs") ──

export type RunStatus = "queued" | "running" | "success" | "failure" | "skipped" | "cancelled";
/** `change`: a change's head; `queue`: a batch's tip, a bisecting step or a change's deferred check;
 * `main`: the default branch after a landing; `probe`: roll asking whether a check runs on the base;
 * `look`: a second look at a change. */
export type RunStage = "change" | "queue" | "main" | "probe" | "look";
export type RunOutcomeKind = "passed" | "failed" | "timed_out" | "out_of_memory" | "couldnt_run" | "cancelled" | "lost" | "not_run";

/** A price: nano-dollars (exact), and dollars to the micro-dollar. */
export interface Money {
  price_nanos: number;
  price_usd: number;
}

export interface RunCost extends Money {
  billed_ms: number;
  /** `roll`: roll's own failure or a probe (roll's cost); `none`: nothing ran, or it was stopped. */
  charged_to: "owner" | "roll" | "none";
  /** Why the owner pays nothing, when they don't. */
  free: string | null;
  free_kind: FreeKind | null;
}

/** Why a run cost its owner nothing. */
export type FreeKind = "no_rates" | "roll" | "probe" | "audit" | "unrunnable" | "stopped" | "not_run" | "lost" | "own_runner";

/** One CI decision or run of a check on a head. A fork's (`outside`) summary and log are its author's
 * text: render them as text, never markup. */
export interface Run {
  repo: string;
  number: number;
  check: string;
  stage: RunStage;
  change: { id: string; number: number | null } | null;
  /** The change numbers the tree was for: the change's own, or a batch's in landing order. */
  changes: number[];
  changeset: string;
  tree: string | null;
  trusted: boolean;
  outside: boolean;
  decision: {
    kind: DecisionKind;
    reason: string;
    from: { changeset: string; stage: string | null; run: number | null } | null;
    /** A flaky retry: the run it retried. */
    retry_of: number | null;
    /** Who asked for it to run again. */
    rerun_by: string | null;
  };
  status: RunStatus;
  /** What it waits for before it starts, in words. */
  waits_for: string | null;
  /** Null until it ended. */
  outcome: {
    kind: RunOutcomeKind;
    exit_code: number | null;
    /** `couldnt_run`: roll's failure, or what its roll.toml asks for. */
    whose: "roll" | "spec" | null;
    about: "image" | "secrets" | "size" | "table" | null;
    /** `cancelled`: who; `roll` when roll stopped waiting for it. */
    stopped_by: string | null;
  } | null;
  /** The end of its output, masked. */
  summary: string | null;
  warm: { warm: boolean; why: string } | null;
  node: string | null;
  /** Where it ran: roll's own runner, or one of the owner's own machines (free). */
  runner: { class: "roll" } | { class: "self"; id: string; name: string };
  size: { cpus: number; memory_mb: number } | null;
  timings: { queued_ms: number | null; preparing_ms: number | null; running_ms: number | null; first_output_ms: number | null } | null;
  /** `incomplete`: the log stops short of the job's output (the runner couldn't read all of it, or
   * object storage refused its end); `short_why` says why, as the log's last line does. */
  log: { bytes: number; cut: boolean; incomplete: boolean; short_why: string | null; live: boolean };
  /** Null until it ended. */
  cost: RunCost | null;
  created_at: number;
  started_at: number | null;
  finished_at: number | null;
}

export interface RunList {
  repo: string;
  runs: Run[];
  /** Pass as `before` for the next page. */
  next_before: number | null;
}

export interface ChangeRuns {
  repo: string;
  change: number;
  id: string;
  head: string;
  runs: Run[];
  failed: { run: number; check: string; outside: boolean; summary: string | null; log_bytes: number }[];
}

interface NamedCommit {
  changeset: string;
  git: string | null;
  summary: string | null;
}

/** `GET …/green`: the default branch's newest commit where everything passed, and where new work starts. */
export interface Green {
  repo: string;
  branch: string;
  green: NamedCommit | null;
  head: NamedCommit | null;
  /** Landings after green; null when it was never green. */
  behind: number | null;
  /** Open `broken-main` issues. */
  broken: { number: number; title: string; since: number }[];
  /** The head, or green while the branch is broken. */
  start: NamedCommit | null;
}

/** `GET …/changes/{id}/receipt`: what was checked on a change's head, and what wasn't (docs/code/proofs.md). */
export interface Receipt {
  repo: string;
  change: number;
  id: string;
  head: string;
  /** All of it in a line or two. */
  said: string;
  /** No check is still to end, and none failed. */
  settled: boolean;
  checks: {
    name: string;
    source: string;
    status: CheckStatus;
    /** `still_valid`: an earlier pass that holds here; `later`: a later stage runs it. */
    how: "ran" | "still_valid" | "not_affected" | "failed" | "running" | "later" | "not_run";
    why: string | null;
    run: number | null;
    /** `still_valid`: the run whose pass holds. */
    passed: { run: number; changeset: string; stage: string; at: number | null; ms: number | null } | null;
    ms: number | null;
    /** How many of the tree's files it used; null: roll didn't follow it. */
    files: number | null;
    /** Why its pass can never stand for a later change. */
    always_runs: string | null;
    audit: boolean;
  }[];
  /** Passes whose files roll doesn't know: while there's one, no file is called unchecked. */
  unknown: { check: string; why: string }[];
  unchecked: number;
  /** The files it changes, unchecked first, 1,000 at most; null: they can't be listed in full. */
  files: { path: string; state: "checked" | "unchecked" | "no_code" | "removed" | "unknown"; checked_by: string[] }[] | null;
  files_total: number | null;
  /** How often one of roll's still-valid answers, run anyway, was wrong. */
  audits: { checked: number; wrong: number; one_in: number; since: number | null };
  /** How likely it is to break something its checks won't see, and why, most telling first. */
  risk: { level: "low" | "medium" | "high"; reasons: string[] };
  /** Existing tests it edits or removes: the exam its author also changed. */
  tests: { edited: string[]; removed: string[] };
  second_look: {
    /** `[ci] second_look`: only when asked, or by itself on risky changes. */
    mode: "ask" | "auto";
    /** At this head. */
    looks: SecondLook[];
    /** Findings people judged lately in the repo, and how many were right. */
    judged: number;
    right: number;
    /** Too few were right: roll writes no tests here by itself. */
    paused: boolean;
  };
  /** Its preview at this head against `against`'s preview; null while it wasn't compared. */
  preview: {
    url: string | null;
    against: string;
    /** How many errors that preview doesn't have, and the most frequent. */
    new_errors: number;
    errors: { service: string; /** Missing on a public repo for somebody who can't write to it. */ title?: string }[];
    slower_routes: { name: string; p50_ms: number; main_p50_ms: number }[];
    /** The same requests asked of both; null when none were. */
    replay: PreviewReplay | null;
  } | null;
}

/** Requests a change's preview and main's served lately, asked of both again: how many both ran, and the ones answered differently (10 at most of `differs`, none on a public repo for somebody who can't write to it; `status` 0: no answer; `removed`: fields main's JSON answer has and this one hasn't). */
export interface PreviewReplay {
  asked: number;
  differs: number;
  differ: { service: string; method: string; path: string; status: number; main_status: number; removed?: string[] }[];
}

export type LookKind = "old_tests" | "new_tests";

/** A second look at a change (docs/code/proofs.md): it blocks nothing. */
export interface SecondLook {
  id: string;
  what: LookKind;
  state: "running" | "done" | "failed";
  changeset: string;
  asked_by: string;
  created_at: number;
  finished_at: number | null;
  error: string | null;
  /** Null until it's done. */
  result: {
    /** In one line. */
    said: string;
    /** It found something for a person to look at. */
    found: boolean;
    /** `old_tests`: the tests put back as they were, and the checks run with them. */
    files?: string[];
    checks?: { check: string; state: "passed" | "failed" | "couldnt_run"; run: number | null; output: string | null }[];
    /** `new_tests`: what a model wrote. */
    tests?: LookTest[];
    model?: string;
  } | null;
}

export interface LookTest {
  path: string;
  check: string;
  command: string;
  /** What it checks, in a sentence. */
  checks: string;
  content: string;
  /** `found`: passed three times before the change, failed three times after, and read as a mistake;
   * `set_aside`: the same, but meant or the test's own fault; `passed`: passes after too; `unusable`:
   * it didn't pass before. */
  state: "found" | "set_aside" | "passed" | "unusable";
  why: string | null;
  output: string | null;
  /** The runs before and after the change. */
  before: number | null;
  after: number | null;
  /** What a person said of it. */
  right: boolean | null;
}

/** `GET …/ci/starter`: checks for a repo that declares none, as the roll.toml they'd make. Nothing is applied. */
export interface CiStarter {
  repo: string;
  /** The head it was read at: a change's `base`. */
  base: string;
  /** Its roll.toml has checks already: nothing to suggest. */
  declares: boolean;
  checks: { name: string; image: string; setup: string | null; run: string; from: string }[];
  /** What roll found and can't run as it is, and why. */
  left_out: { what: string; why: string }[];
  /** A change's `files` input; null when there's nothing to add. */
  files: Record<string, { content: string }> | null;
}

/** `GET …/ci/estimate`: of the default branch's last landings, how many needed each check. */
export interface CiEstimate {
  repo: string;
  /** Null when nothing has landed. */
  head: string | null;
  /** The landings looked at, 200 at most. */
  landings: number;
  /** Looking took too long: there are more to look at. */
  cut_short: boolean;
  /** When the oldest of them was made (unix seconds). */
  since: number | null;
  /** The default branch declares checks; otherwise these are the ones changes have run. */
  declares: boolean;
  /** `known` is false for a check roll hasn't watched pass: it's left out of the totals. */
  checks: { name: string; known: boolean; needed: number | null; mean_ms: number | null; always_runs: string | null; from_run: number | null }[];
  /** Every known check on every landing, and the runs that were needed. */
  every: { runs: number; ms: number };
  needed: { runs: number; ms: number };
  /** The difference at what this repo has paid for run time; null where it paid nothing. */
  saved_nanos: number | null;
}

/** `GET …/ci/runs/{n}/files`: what a run used of its tree. The lists are null when `known` is false. */
export interface RunFiles {
  repo: string;
  run: number;
  /** The run that used them: this one, or the one whose pass stands for it. */
  of: number;
  known: boolean;
  read: string[] | null;
  looked: string[] | null;
  listed: string[] | null;
  /** Names it looked for that the tree doesn't have. */
  absent: string[] | null;
  network: string[] | null;
  always_runs: string | null;
}

/** Bytes `[offset, next)` of a run's masked log, never splitting a character. */
export interface LogPiece {
  repo: string;
  run: number;
  offset: number;
  next: number;
  /** Bytes in object storage so far. */
  size: number;
  /** The run ended. */
  done: boolean;
  /** It passed the log's cap (16 MiB): the log says where it was cut. */
  cut: boolean;
  outside: boolean;
  text: string;
}

/** The events of `…/log/stream`: `log` pieces, then one `end` (or an `error`). */
export type LogStreamEvent =
  | { event: "log"; data: { offset: number; next: number; text: string } }
  | { event: "end"; data: { size: number; cut: boolean; incomplete: boolean; status: RunStatus | null; outcome: RunOutcomeKind | null } }
  | { event: "error"; data: { error: string } }
  /** The run hasn't started within 5 minutes: the stream ends; follow it again. */
  | { event: "waiting"; data: { status: "queued"; said: string } };

export interface RunFilter {
  /** A change's number or `chg_…`. */
  change?: string | number;
  check?: string;
  status?: RunStatus;
  stage?: RunStage;
  changeset?: string;
  before?: number;
  /** 1-200, default 50. */
  limit?: number;
}

export interface UsageAmounts extends Money {
  /** Charged to the owner. */
  runs: number;
  /** Decided without running, or blocked by a need: free. */
  not_run: number;
  /** Ran or tried at no charge to the owner: roll's failures, probes. */
  free_runs: number;
  /** `free_runs` by why; `unrecorded`: counted before roll kept why. */
  free: { no_rates: number; roll: number; probe: number; audit: number; unrunnable: number; stopped: number; own_runner: number; unrecorded: number };
  preparing_ms: number;
  running_ms: number;
  billed_ms: number;
}

export interface CiUsage {
  owner: string;
  repo: string | null;
  month: string;
  repos: (UsageAmounts & { repo: string; checks: (UsageAmounts & { check: string })[] })[];
  totals: UsageAmounts;
  /** What the owner's plan gives its checks and what this month has used of it; null on a server
   * that bills nobody. Minutes are a 2 vCPU / 8 GB check's. */
  plan: { free_minutes: number; vcpus: number | null; used_minutes: number; stops: boolean } | null;
}

/** What a runner's last hello said about its machine. */
export interface RunnerMachine {
  protocol: number;
  version: string;
  os: string;
  arch: string;
  slots: number;
  cpus: number;
  memory_mb: number;
  docker?: string;
  docker_error?: string;
}

/** One of an owner's CI runners (docs/code/ci-runners.md): a machine of theirs that runs their
 *  repos' checks. */
export interface CiRunner {
  /** `run_…`. */
  id: string;
  name: string;
  owner: string;
  registered_by: string;
  created_at: number;
  /** Its link was heard within the last minute. */
  online: boolean;
  machine: RunnerMachine | null;
  /** Full names of the repos that enabled it. */
  repos: string[];
}

/** An owner's GitHub Actions jobs on roll's machines (`GET /v1/code/owners/{owner}/ci/actions`). */
export interface ActionsOnRoll {
  available: boolean;
  unavailable_because: string | null;
  /** The GitHub accounts connected to the owner; only an organisation can be on. */
  organisations: { installation_id: number; account: string; organisation: boolean; on: boolean; problem: string | null }[];
  /** `label` is what `runs-on` says; `nanos_per_minute` is USD / 1e9. */
  sizes: { label: string; vcpus: number; memory_gb: number; nanos_per_minute: number; running: number; starting: number }[];
  /** At once, by the plan; null: no limit. */
  vcpu_limit: number | null;
  /** Why its jobs wait at GitHub for now. */
  refused_because: string | null;
  /** Some wait because roll's machines are full: accounts take turns. */
  waits_for_room: boolean;
  cache_bytes: number;
  cache_limit_bytes: number;
}

/** Which GitHub Actions jobs of a repository on GitHub can run on roll, and the pull request that moves them. */
export interface RepoActions {
  /** Its name on GitHub: it doesn't have to be on roll. */
  repo: string;
  account: string;
  private: boolean;
  /** The organisation's `runs-on: roll` jobs run on roll. */
  on: boolean;
  /** What it still takes; null: the button works. */
  needs: "machines" | "organisation" | "public" | "permission" | "manager" | "minutes" | null;
  needs_because: string | null;
  /** Where an owner of the organisation gives roll's App what it needs. */
  approve_url: string | null;
  /** `tried`: it runs on that pull request, not only once it's merged. */
  moves: { workflow: string; job: string; line: number; from: string; to: string; vcpus: number; memory_gb: number; nanos_per_minute: number; tried: boolean }[];
  /** `job` null: the whole file. */
  stays: { workflow: string; job: string | null; why: string }[];
  /** Jobs that say one of roll's sizes already. */
  here: number;
  /** The pull request, while it's open. */
  pull: { number: number; url: string } | null;
}

/** `GET /v1/code/owners/{owner}/ci/actions/repos`: the repositories of an owner's GitHub organisations that have GitHub Actions. */
export interface OwnerRepoActions {
  unavailable_because: string | null;
  accounts: { installation_id: number; account: string; organisation: boolean; on: boolean }[];
  /** Read, with no GitHub Actions. */
  without: number;
  /** Older ones not read: a search finds them. */
  more: number;
  repos: RepoActions[];
}

/** The runners a repo's checks go to (`GET …/ci/runners`). */
export interface RepoRunners {
  repo: string;
  /** Checks run on roll's own runner when none of these takes them (off: they wait). */
  fallback: boolean;
  runners: {
    id: string;
    name: string;
    online: boolean;
    /** The secrets environments it may receive for the repo's checks. */
    environments: string[];
    enabled_by: string;
    enabled_at: number;
  }[];
}

/** `GET …/ci`: what roll CI's decisions saved in a repo, each check's history, the rules in force. */
export interface CiView {
  repo: string;
  counters: {
    ran: number;
    skipped: number;
    reused: number;
    tested_tree: number;
    deferred: number;
    retried: number;
    /** The runs avoided, at each check's average run time. */
    saved_ms: number;
    /** The same at what this repo's runs cost; null when it has paid for none. */
    saved_nanos: number | null;
    /** "Still valid" answers roll ran anyway, at its own cost, and how many were wrong. */
    audited: number;
    audit_wrong: number;
    since: number | null;
  };
  checks: {
    name: string;
    runs: number;
    failures: number;
    flakes: number;
    mean_ms: number;
    flaky: boolean;
    last_main_pass: string | null;
    /** The path prefixes changes touched, most failures first (20 at most). */
    prefixes: { prefix: string; runs: number; failures: number }[];
  }[];
  rules: {
    select: "all" | "auto";
    reuse_hours: number;
    /** Protected paths: a change touching one lands only once every check passed on it. */
    strict: string[];
    second_look: "ask" | "auto";
    checks: Record<string, { paths: string[]; needs: string[]; reuse: boolean }>;
  };
  /** roll.toml on the default branch couldn't be read; defaults apply. */
  error: string | null;
  trouble: CiTrouble[];
  /** `paths` patterns that name nothing on the default branch (their checks always run) or match no file there. */
  problems: string[];
}

export type PreviewState = "creating" | "running" | "sleeping" | "failed";

export interface Preview {
  state: PreviewState;
  url: string | null;
  /** Branched roll Postgres (project + branch) and roll Redis database, when configured. */
  postgres: { project_id: string; branch_id: string } | null;
  redis: { db_id: string; parent_id?: string } | null;
  /** Why it failed, with what the app printed last. Somebody who can't write to the repo gets a sentence saying so instead. */
  error: string | null;
  created_at: number;
  /** A preview environment of the change's workspace project (roll previews, docs/previews.md). */
  environment?: PreviewEnvironment;
}

/** roll previews' `Preview` as a change shows it (`PreviewEnvironment` in code-control's model.rs). */
export interface PreviewEnvironment {
  /** `pv_…`. */
  id: string;
  slug: string;
  /** Anybody with its address opens it. On a public repo, while it isn't, who can't write there gets what its pages say only as that it's so, and how many. */
  open?: boolean;
  state: "queued" | "awaiting_approval" | "creating" | "ready" | "sleeping" | "updating" | "failed" | "deleting";
  services: { name: string; url: string; state: string }[];
  /** `data`: what of the parent's data the preview gets (`real`: as it is, unmasked). */
  resources: { kind: string; parent: string; ref: string | null; data?: "none" | "masked" | "real" }[];
  sleeping_usd_month: number;
  active_usd_hour: number;
  /** The preview on the dashboard (its project's Previews tab). */
  dashboard_url: string | null;
  github: { comment: boolean; status: boolean; deployment: boolean };
  /** The changeset the preview runs. */
  head?: string;
  /** What the change did to the Postgres schema (`+ …`, `- …`). */
  schema_changes?: string[];
  /** What in `schema_changes` would hurt production when it lands (roll previews' `schema::risks`). */
  schema_risks?: string[];
  /** Other open changes whose previews' schema changes touch the same tables: `[branch, tables]`. */
  schema_overlaps?: [string, string[]][];
  /** The project's rule for its release at each head, when it has one. */
  release_checks?: "check" | "required";
  /** The project's `notes` rule (`roll/notes`; required: also a blocker) and the preview's open notes, `outside` of them from outside the team. */
  open_notes?: { required: boolean; open: number; outside: number };
  /** The project's `sign_off` rule (`roll/sign-off`; required: also a blocker): who signed off on its preview at `head` and who is still asked, by roll handle. */
  sign_off?: { state: "pending" | "nobody" | "waiting" | "signed"; required: boolean; head: string; signed?: string[]; waiting?: string[] };
  /** Its release rehearsed on today's data at its head (`ok` null while it waits). */
  rehearsal?: { ok: boolean | null; error?: string };
  /** How long the release (migrations) took on the preview's data, and at the run before. */
  release_ms?: number;
  release_before_ms?: number;
  /** A public preview's screenshot behind a signed, expiring link. */
  screenshot_url?: string;
  /** When it goes (ms: its TTL, or a keep, running out), once that's a day away. */
  expires_at?: number;
  /** The changes the project's other repos run at in it (`@roll preview with acme/api#481`): the services, the change as it's called, its head. */
  with?: { services: string[]; change: string; head: string; url?: string }[];
  /** Earlier pushes still reachable (newest first). */
  earlier?: { service: string; head: string; url: string; own_data?: boolean }[];
  /** Production's browser checks on the preview's head. */
  browser_checks?: { service: string; name: string; state: "pending" | "passed" | "failed" }[];
  /** Whether they were read at its head: until then none isn't production having none. */
  browser_checks_read?: boolean;
  /** How much the first service's page changed since the screenshot at an earlier head. */
  visual_change?: { since: string; percent: number };
  /** How fast that page loaded (timed with its screenshot), and its load at the head before. */
  page_speed?: { ttfb_ms: number; fcp_ms: number | null; load_ms: number; bytes: number; before_load_ms: number | null; lcp_ms?: number | null; cls?: number | null };
  /** What went wrong while that page loaded (the page's own words). */
  page_health?: { errors: number; first_error: string | null; failed: number; first_failed: string | null };
  /** Its secret values its pages serve, by name and where (never the value). Both are empty for whoever can't write to a public repo. */
  served_secrets?: { key: string; path: string }[];
  /** How much its page differs from the project's preview of the default branch. */
  /** The branch its change is into, when that isn't the default branch: `base_change.branch` says which branch's preview it was compared with. */
  base_branch?: string;
  base_change?: { branch: string; percent: number; phone_percent: number | null; head?: string | null; load_ms?: number | null; lcp_ms?: number | null; a11y_added?: number | null; errors_added?: number | null; text?: { added: string[]; removed: string[]; added_n: number; removed_n: number } | null; links_added?: number | null; seo_added?: number | null; api?: { added: string[]; removed: string[]; added_n: number; removed_n: number } | null; api_breaking?: string[]; api_unread?: boolean; endpoints?: { path: string; ms: number; status: number; main_ms: number | null; slower: boolean; shape_changes?: { path: string; main: string; now: string | null }[] }[] };
  /** The project's other pages (`checks.pages`): errors while each loaded, change since the push before, against the default branch. */
  /** The project's other pages: each one's checks too, and what of them is new against main's same page. */
  pages?: {
    path: string;
    /** A page state's step that found nothing. */
    step?: string | null;
    errors: number;
    percent: number | null;
    base_percent: number | null;
    a11y_problems?: number | null;
    seo?: string[];
    broken_links?: { path: string; status: number }[];
    a11y_added?: number | null;
    links_added?: number | null;
  }[];
  /** The `roll/visual` review (the project's `visual_review`); `required`: it keeps the change from landing too. */
  visual_review?: {
    state: "unchanged" | "changed" | "accepted";
    branch: string;
    percent: number;
    by: string | null;
    required: boolean;
    head?: string;
    /** Each page that differs (`path` `""`: the first page) and who accepted it at this head; `failed`: a flow's checkpoint waiting because its flow failed there where main's didn't ("step 4: click #pay: nothing matched"). */
    pages?: { path: string; percent: number; by: string | null; unstable?: boolean; failed?: string }[];
    /** Each of the project's flows replayed at its head; `step` and `why` where it failed (or `why` where roll stopped it); `retried`: how its first try failed on timing, when it was replayed once more ("step 3: its 20 s were up"); `steady_on_main`: flaky here where main never was, how many of main's runs of its steps there are (none flaky; said, never held); `kept_from`: not replayed at this head (nothing its run starts from changed), the head whose result it keeps. */
    flows?: { name: string; engine?: "firefox" | "webkit" | "webkit-phone"; state: "passed" | "failed" | "broken_on_main" | "stopped" | "flaky" | "needs_sign_in"; step?: number; why?: string; retried?: string; steady_on_main?: number; kept_from?: string; /** Why it wasn't replayed: nothing its run starts from changed, or none of the files the push touches is one its run's flows ran on main. */ kept_why?: "unchanged" | "not_its_code"; /** needs_sign_in: the service its flows run on signed out. */ sign_in?: string; /** In quarantine in its engine: [flaky, runs] of main's last runs; holds nothing. */ quarantined?: [number, number] }[];
    /** The other engines the flows didn't replay in at its head, and why (`copies`, `broke`, `out_of_time`, `nothing_back`, `own_data`): said, never held. */
    engines_missed?: { engine: "firefox" | "webkit" | "webkit-phone"; why: string }[];
  };
  /** The notes left with the preview page's Feedback button that nobody resolved (newest first, a few): untrusted text; `crop_url` a public preview's signed picture of the note's element. */
  notes?: { path: string; note: string; by: string; crop_url?: string }[];
  /** The Linear issues the change names (`ENG-123` in its title, or at the start of its branch's last part): what "Preview on the Linear issue" links. */
  issues?: string[];
  /** What a screen reader can't name on that page. */
  page_links?: { checked: number; broken: { path: string; status: number }[] };
  /** Its routes (from its traces) clearly slower than the same routes on main's preview; a name is the preview's code's words. */
  /** Its error groups main's preview doesn't have; a title is the preview's code's words. */
  new_errors?: { branch: string; total: number; errors: { service: string; /** Missing on a public repo for somebody who can't write to it. */ title?: string }[] };
  replay?: PreviewReplay;
  slower_routes?: { branch: string; routes: { name: string; p50_ms: number; main_p50_ms: number; /** The span whose time grew most: [name, ms, main's ms]. */ grew?: [string, number, number]; budget_ms?: number }[] };
  page_a11y?: { issues: { kind: string; count: number; first: string | null; impact?: "minor" | "moderate" | "serious" | "critical" | null; help?: string | null }[]; lang: boolean; title: boolean; seo?: string[] };
}

/** Something that happened to a change besides its pushes and comments (`…/events`). */
export interface ChangeHistoryEvent {
  seq: number;
  /** `retargeted`: its host's merge request is into another branch now (`data.from`, `data.to`: branch names). */
  kind: "labeled" | "unlabeled" | "renamed" | "draft" | "ready" | "queued" | "dequeued" | "closed" | "reopened" | "retargeted" | "auto_land" | "assigned" | "unassigned" | "milestoned" | "demilestoned";
  at: number;
  /** Who did it by hand, by name (absent for an agent, the queue, a host). */
  by?: string;
  /** `reason`: why the queue took it out (a failed check, a conflict). */
  /** `on`: auto-land turned on or off (`reason: "conflict"` when it went off by itself). */
  /** `milestone`: the milestone's title (`milestoned`, `demilestoned`). */
  data: { label?: string; from?: string; to?: string; lane?: string; reason?: string; on?: boolean; milestone?: string };
  outside?: boolean;
}

/** A change's revision: what a push (or `revise`) made its head, on which base. */
export interface ChangeRevision {
  /** From 1. */
  revision: number;
  base: string;
  head: string;
  created_at: number;
  /** The first line of its head's message ("" when unread). */
  summary?: string;
  /** A fork's pull request (MCP's lockdown withholds `summary`). */
  outside?: boolean;
  /** Who pushed it (a person, or their agent); absent on the first revision and on older ones. */
  by?: { name: string; agent: boolean };
}

export interface Change {
  id: string;
  repo_id: string;
  /** Full name of the repo. */
  repo: string;
  /** Per repo, from 1; shared with work items. */
  number: number;
  title: string;
  body: string;
  /** Agent or human that opened it. */
  author: string;
  /** A bot opened it (docs/code/bots.md §4.3, §4.7): its handle and owner, or for a person's own bot outside their own space only `via`, its person ("@ana's bot", nothing to open). */
  bot?: { handle?: string; owner?: string; via?: string };
  state: ChangeState;
  base: string;
  head: string;
  /** The git branch it was pushed as (GitHub's "from feature/x"); none for a change made through the API. */
  branch?: string | null;
  /**
   * The branch its host's merge request is into, when that isn't the repo's default branch (a stack's lower branch, a
   * release branch): roll never lands it (a `base_branch` blocker; its host merges it). Absent: into the default branch.
   */
  base_branch?: string;
  revision: number;
  work_item: string | null;
  github_pr: number | null;
  github_url: string | null;
  /** The host's merge request it came from. */
  origin?: Origin | null;
  /** `false` for a pull request from a fork: roll runs nothing for it on its own. */
  trusted?: boolean;
  /** A writer approved running this untrusted change's current head. */
  run_approved?: boolean;
  /** `!trusted`: written by someone outside the repo (MCP's lockdown withholds its text). */
  outside?: boolean;
  draft?: boolean;
  /** A GitHub pull request's labels, or set with `PATCH`; roll previews reads `preview` and `no-preview`. */
  labels?: string[];
  /** Its latest time in the merge queue. */
  queue?: QueueInfo | null;
  /** Why it can't be queued or land right now; empty when it can. */
  blockers?: Blocker[];
  /** What it should know but needn't block on (`secret_missing`, `secret_unstored`); absent when there's nothing. */
  notices?: Blocker[];
  /** Where its review stands under the repo's rules. */
  review?: ReviewSummary;
  checks: Check[];
  preview: Preview | null;
  /** What the project's teardown said when it failed as the preview went. Somebody who can't write to the repo gets a sentence saying so instead. */
  preview_teardown?: string;
  /** The changeset it landed as, once landed. */
  landed_as: string | null;
  /** When it landed or was closed (absent while open, and on changes that ended before it was kept). */
  ended_at?: number;
  /** Who closed or landed it by hand, by name (absent for an agent, the queue or the server). */
  ended_by?: string;
  /** Auto-land on (GitHub's auto-merge): who turned it on; it lands as theirs once its checks pass. */
  auto_land?: { by: string };
  /** How it lands: `squash`, one commit, its title and number the message (GitHub's "Squash and
   *  merge"); `rebase` (or absent, from an older API), its commits as they are. Its own choice
   *  while the repo allows it, else the repo's default. */
  land_method?: LandMethod;
  /** The person who answers for it (GitHub's assignee). */
  assignee?: { kind: "person"; id: string; name: string; display_name: string };
  /** The repo's milestone it's in. */
  milestone?: MilestoneRef;
  conflict: { paths: string[]; head: string } | null;
  created_at: number;
  updated_at: number;
}

export type ChangeInput = { title: string; body?: string; work_item?: string; author?: string } & (
  | { changeset: string }
  | WriteChangeset
);

// ── merge queue ──

export type QueueState = "idle" | "paused" | "held" | "retrying" | "stalled" | "testing" | "bisecting" | "landing";

/** roll couldn't run a check itself (its runner): retried, shown, never blamed on a change. */
export interface CiTrouble {
  scope: "queue" | "main";
  state: "retrying" | "stalled";
  check: string;
  attempt: number;
  of: number;
  why: string;
  since: number;
  /** The queue's: the batch's change numbers, in landing order (empty for the default branch). */
  changes: number[];
  said: string;
}

export interface QueueBatch {
  id: string;
  /** Change ids, in landing order. */
  changes: string[];
  tip: string | null;
  started_at: number;
  state: "testing" | "bisecting" | "landing";
  /**
   * How many of `changes` (from the first) the test running now covers: all of them while
   * testing, fewer while bisecting; null when no test is running (landing).
   */
  testing_prefix?: number | null;
  /** The latest test's checks. */
  checks: Check[];
}

export interface QueueEntry {
  id: string;
  change: string;
  number: number;
  title: string;
  author: string;
  position: number | null;
  lane: Lane;
  state: EntryState;
  /** Why it was ejected: one line. */
  error: string | null;
  /** The failing checks' log tail behind `error`. */
  output?: string | null;
  batch: string | null;
  enqueued_at: number;
  enqueued_by: string | null;
  finished_at: number | null;
}

export interface QueueSettings {
  /** `[queue] checks`; null: every `[checks.*]`. */
  checks: string[] | null;
  change_checks: string[];
  batch_size: number;
  timeout_s: number;
  require_change_checks: boolean;
  auto_revert: boolean;
  /** roll.toml on the default branch couldn't be read; defaults apply. */
  error: string | null;
}

export interface Queue {
  repo: string;
  policy: LandPolicy;
  state: QueueState;
  paused: boolean;
  batch: QueueBatch | null;
  /** In the queue, in order (the batch first). */
  entries: QueueEntry[];
  /** The 20 that left most recently, newest first. */
  recent: QueueEntry[];
  stats: { depth: number; landed_1h: number; avg_wait_s: number; batch_size: number; max_batch_size: number };
  settings: QueueSettings;
  /** Newest default-branch head whose checks all passed. */
  last_green: string | null;
  trouble?: CiTrouble | null;
}

export interface AuditEntry {
  id: string;
  at: number;
  actor: string;
  action:
    | "queue_bypass"
    | "queue_pause"
    | "queue_resume"
    | "queue_lane"
    | "approve_run"
    | "review_bypass"
    | "review_dismiss"
    | "review_settings"
    | "review_app_create"
    | "review_app_update"
    | "review_app_rotate"
    | "review_app_delete"
    | "preview_bypass"
    | "ci_reset"
    | "ci_cancel"
    | "ci_rerun"
    | (string & {});
  detail: Record<string, unknown>;
}

/** The `queue` event: a summary; refetch the queue for its entries. */
export interface QueueEvent {
  state: QueueState;
  paused: boolean;
  depth: number;
  batch: QueueBatch | null;
  /** roll couldn't run a check itself: what it says (`Queue.trouble.said`). */
  trouble: string | null;
}

// ── reviews ──

export type ReviewerKind = "user" | "agent" | "app" | "roll";

/** Who left a review or comment: a person, an agent, a review app (or a GitHub bot), or roll's reviewer. */
export interface Reviewer {
  kind: ReviewerKind;
  name: string;
  /** The review app's id, for apps registered on roll. */
  app: string | null;
  /** In a review status: an agent reviewer that's one of the repo owner's bots (roll bots). */
  bot?: { id: string; handle: string };
}

export type Verdict = "approve" | "request_changes" | "comment";
/** Where a review or comment was made: roll, or the host whose record it came from. */
export type ReviewSource = "roll" | Exclude<HostKind, "git">;

export interface Review {
  id: string;
  change: string;
  /** The change revision it reviewed. */
  revision: number;
  head: string;
  reviewer: Reviewer;
  verdict: Verdict;
  body: string;
  source: ReviewSource;
  /** On GitHub, for ingested reviews. */
  url: string | null;
  /** Its author can't push to the repo (MCP's lockdown withholds it). */
  outside?: boolean;
  /** Its verdict counts toward the rules; false for reviews shown for information (Bitbucket Data
   * Center's). Absent on older servers: counts. */
  decides?: boolean;
  /** It reviewed an older revision. */
  stale: boolean;
  dismissed: boolean;
  dismissed_by: string | null;
  dismiss_reason: string | null;
  created_at: number;
  updated_at: number;
  /** How roll's reviewer made it and what it cost; null for everyone else. */
  ai?: ReviewAi | null;
  /** Only in the answer to submitting a review: the threads it opened. */
  threads?: Thread[];
}

export interface ReviewComment {
  id: string;
  thread: string;
  author: Reviewer;
  body: string;
  /** The lines of a ```suggestion block in the body, if any. */
  suggestion: string | null;
  /** On comments roll wrote for a finding; null otherwise (and on older servers, absent). */
  finding?: CommentFinding | null;
  /** On the pull request's host too (posted there, or from there): changed there. */
  mirrored?: boolean;
  source: ReviewSource;
  /** Its author can't push to the repo (MCP's lockdown withholds it). */
  outside?: boolean;
  created_at: number;
  updated_at: number;
}

export interface CommentFinding {
  severity: "bug" | "security" | "perf" | "style" | "nit";
  title: string;
  /** 0–1, for deep and max reviews. */
  confidence: number | null;
}

export type ThreadSide = "new" | "old";

export interface Thread {
  id: string;
  change: string;
  /** The review that opened it, if any. */
  review: string | null;
  path: string;
  side: ThreadSide;
  /** The lines it's on now, `start_line..=line`, 1-based, in `revision`. */
  line: number;
  start_line: number;
  revision: number;
  original_line: number;
  original_start_line: number;
  original_revision: number;
  /** Its lines changed in a later revision. */
  outdated: boolean;
  resolved: boolean;
  resolved_by: string | null;
  resolved_at: number | null;
  source: ReviewSource;
  created_at: number;
  updated_at: number;
  comments: ReviewComment[];
}

export type ReviewState = "approved" | "changes_requested" | "pending" | "auto_approved";

/** On every change: where its review stands. */
export interface ReviewSummary {
  state: ReviewState;
  /** Approvals that count. */
  approvals: number;
  required: number;
}

export interface ReviewRules {
  /** 0–20. */
  required_approvals: number;
  require_codeowners: boolean;
  count_ai_approval: boolean;
  block_on_request_changes: boolean;
  dismiss_stale: boolean;
  require_resolved_threads: boolean;
  allow_self_approval: boolean;
  auto_approve: { paths: string[]; comment_only: boolean }[];
}

export interface ReviewStatus {
  state: ReviewState;
  required: number;
  approvals: { reviewer: Reviewer; review: string; stale: boolean; counted: boolean; reason: string | null }[];
  codeowners: { path_pattern: string; owners: string[]; paths: string[]; satisfied: boolean }[];
  changes_requested: Reviewer[];
  unresolved_threads: number;
  /** Required reviews still owed. */
  pending: Reviewer[];
  blockers: Blocker[];
  auto_approved: { rule: string } | null;
  rules: ReviewRules;
}

/** GitHub's reactions, by their API names. */
export type ReactionEmoji = "+1" | "-1" | "laugh" | "hooray" | "confused" | "heart" | "rocket" | "eyes";

/** One kind of reaction on a thing: how many, whether the viewer is one, the first 10 names. */
export interface Reaction {
  emoji: ReactionEmoji;
  count: number;
  mine: boolean;
  people: string[];
}

/** What of a person's inbox reaches their email (`GET /v1/code/me/email`): `participating` until
 *  they choose (mentions, review requests, assignments, replies, their pull requests' outcomes),
 *  `all` adds what they subscribed to and releases they watch. */
export type EmailLevel = "off" | "participating" | "all";
export interface EmailSetting {
  level: EmailLevel;
  /** Whether mail goes out on this roll at all. */
  available: boolean;
}

/** One row of a person's inbox (`GET /v1/code/inbox`): a pull request or issue where something of
 *  theirs happened, with its newest cause. */
export interface InboxItem {
  id: string;
  /** A change's outcome (`landed`, `closed`, `failed`) is told to whoever opened it; roll is its actor. */
  reason: "mention" | "reply" | "assigned" | "review_requested" | "reviewed" | "released" | "subscribed" | "landed" | "closed" | "failed" | "auto_land";
  read: boolean;
  done: boolean;
  updated_at: number;
  /** The next page's `before`, from the last row. */
  cursor: number;
  repo: string;
  /** A release's `number` is 0; its `tag` names it. `outside`: an issue anyone opened or a fork's pull request. */
  subject: { kind: "change" | "work" | "release"; id: string; number: number; title: string; state: string; tag?: string | null; outside?: boolean };
  actor: { kind: "person"; user: string; name: string } | { kind: "bot"; bot: string; handle: string; owner: string };
  comment: string | null;
  /** The start of that comment (280 characters at most), `outside` when its author can't push: roll's MCP `my_work` reads it. */
  excerpt?: { text: string; outside: boolean } | null;
  /** The person muted this pull request or issue: only a mention writes its row now. */
  muted: boolean;
}

export interface ReviewRequest {
  reviewer: Reviewer | string;
  head: string;
  /** It's for the change's current head. */
  current: boolean;
  required: boolean;
  requested_at: number;
  done_at: number | null;
}

/** A comment on lines of a file, sent with a review. */
export interface NewReviewComment {
  path: string;
  /** 0 with `subject: "file"`: on the whole file. */
  line: number;
  start_line?: number;
  side?: ThreadSide;
  body: string;
  /** `file`: a comment on the whole file (GitHub's), no line. */
  subject?: "file";
}

export interface ReviewSettings {
  /** What's stored on the repo. */
  settings: ReviewRules;
  /** `.roll/review.yaml` at the default branch's head: it can only tighten the settings. */
  file: null | { path: string; rules: Partial<ReviewRules> | null; reviewer: unknown; errors: string[] };
  codeowners: { path: string | null; rules: { pattern: string; owners: string[]; line: number }[]; errors: string[] };
  /** What applies: the settings tightened by the file. */
  effective: ReviewRules;
  /** The default-branch head the file and CODEOWNERS were read at. */
  at: string;
}

export interface ReviewApp {
  id: string;
  owner: string;
  name: string;
  /** Scheme and host only (`https://hooks.example.com`): the URL is kept sealed and never returned. */
  webhook_url: string;
  events: string[];
  /** Full names. */
  repos: string[];
  all_repos: boolean;
  /** Every new head owes it a review. */
  required: boolean;
  active: boolean;
  created_at: number;
  updated_at: number;
}

export interface ReviewAppInput {
  name: string;
  webhook_url: string;
  events?: string[];
  repos?: string[];
  required?: boolean;
}

/** Shown once, when an app is registered or its credentials are rotated. */
export interface ReviewAppSecrets {
  token: string;
  secret: string;
}

export interface Delivery {
  id: string;
  event: string;
  state: "pending" | "delivered" | "failed";
  attempts: number;
  last_status: number | null;
  last_error: string | null;
  created_at: number;
  delivered_at: number | null;
  next_at: number | null;
  payload: unknown;
}


// ── roll's reviewer ──

export type AiMode = "standard" | "deep" | "max";
export type AiModeSetting = AiMode | "auto";
export type AiSpeed = "fast" | "balanced" | "thorough";
export type AiProvider = "anthropic" | "openai_compatible";
export type AiEffort = "low" | "medium" | "high" | "xhigh" | "max";
export type ChosenBy = "auto-heuristic" | "auto-model" | "settings" | "command";
export type KeySource = "hosted" | "byok";

export interface AiTokens {
  input: number;
  output: number;
  cache_write: number;
  cache_read: number;
}

/** A file roll's reviewer didn't review, and why (ignored, binary, too large, refused…). */
export interface SkippedFile {
  path: string;
  reason: string;
}

/** On a roll review: how it was made and what it cost. */
export interface ReviewAi {
  mode: AiMode;
  chosen_by: ChosenBy;
  reasons: string[];
  speed: AiSpeed;
  /** Only what changed since roll's last review. */
  incremental: boolean;
  provider: AiProvider;
  model: string;
  key: KeySource;
  tokens: AiTokens;
  /** Charged. */
  price_usd: number;
  list_price_usd: number;
  skipped_files: SkippedFile[];
  details: {
    model: string;
    effort: AiEffort | null;
    requests: number;
    files_reviewed: number;
    findings: number;
    dropped: { invalid: number; duplicates: number; unverified: number; low_confidence: number };
    skipped_files: SkippedFile[] | number;
  };
  /** Which of the change's preview's changed pages the diff explains, when it read preview results (advice; a person still reviews them). */
  preview?: PreviewRead | null;
  /** Set when `preview` was read after the review, by a small job of its own from the diff's file list and hunk headers. */
  preview_read?: LatePreviewRead | null;
}

/** How a preview's results were read once they came after the review, and what of the diff that read wasn't shown. */
export interface LatePreviewRead {
  provider: AiProvider;
  model: string;
  key: KeySource;
  tokens: AiTokens;
  /** Charged: what its tokens cost, a chat reply at most. */
  price_usd: number;
  list_price_usd: number;
  /** Why the model gave no answer (every page is unjudged then). */
  unanswered: string | null;
  left_out: SkippedFile[];
}

/** roll's reviewer's read of a preview at `head` (a changeset's hex, as the preview's `head`). The first page is `/`. */
export interface PreviewRead {
  head: string;
  explained: { page: string; why: string }[];
  unexplained: { page: string; why: string }[];
  /** Changed pages it didn't judge (past the 40 it's shown, or nothing said). */
  unjudged: string[];
}

export interface ReviewerSettings {
  enabled: boolean;
  mode: AiModeSetting;
  auto: { deep_paths: string[]; max_paths: string[]; standard_below_lines: number; classifier: "heuristic" | "model" };
  speed: AiSpeed;
  auto_review: boolean;
  drafts: boolean;
  required: boolean;
  profile: "chill" | "assertive";
  ignore: string[];
  instructions: { path: string; text: string }[];
  rules: string[];
  prompt: string | null;
  prompt_file: string | null;
  model: string | null;
  secondary_model: string | null;
  effort: AiEffort | null;
  diagram: boolean;
  max_files: number;
}

export type AiJobState = "queued" | "running" | "done" | "failed" | "skipped";

export interface AiJob {
  id: string;
  repo_id: string;
  change_id: string;
  /** `preview_read`: a preview's results that came after the review, read onto it. */
  kind: "review" | "command" | "preview_read";
  mode: string | null;
  full: boolean;
  state: AiJobState;
  attempts: number;
  error: string | null;
  review_id: string | null;
  requested_by: string | null;
  created_at: number;
  updated_at: number;
  /** Where the job is: set as it moves through the engine. */
  stage?: AiJobStage;
  /** Set once the diff is split into file groups. */
  progress?: { groups_done: number; groups_total: number } | null;
}

export type AiJobStage = "queued" | "indexing" | "chunking" | "reviewing" | "verifying" | "posting" | "done" | "failed";

export interface ReviewerView {
  /** What applies: the stored settings overlaid with `.roll/review.yaml`'s `reviewer:` section. */
  effective: ReviewerSettings;
  /** What's stored on the repo (only the keys that were set). */
  settings: Partial<ReviewerSettings>;
  /** The repo file's `reviewer:` section, as written. */
  file: Record<string, unknown> | null;
  errors: string[];
  provider: null | { source: KeySource; provider: AiProvider; model: string };
  jobs: { queued: number; running: number; last: AiJob | null };
  index: null | { head: string | null; stats: { files: number; symbols: number; refs: number; trigrams: number } };
}

export interface Learning {
  id: string;
  repo_id: string;
  /** A glob, or null for the whole repo. */
  path: string | null;
  text: string;
  source: "command" | "resolved" | "dismissed" | "api";
  created_by: string;
  thread: string | null;
  created_at: number;
}

export interface SearchMatch {
  path: string;
  line: number;
  text: string;
  /** With `context`: the lines just before and after it. */
  before?: string[];
  after?: string[];
}

export interface SearchResult {
  matches: SearchMatch[];
  files_scanned: number;
  /** Lines in those files that are too long for the expression, and weren't matched with it. Absent on older servers. */
  long_lines?: number;
  /** It stopped before it had looked at everything (at its limit, or its time): there may be more. */
  truncated: boolean;
  /** Then: `after` for the same search to go on. Absent on older servers. */
  next?: string | null;
  /** The indexed head (the default branch). */
  head: string | null;
  /** The changeset searched (`cs_…`): link results here. Absent on older servers. */
  rev?: string | null;
  /** With `rev`: the files of that revision that differ from the indexed head, searched directly. */
  overlay?: { base: string; files: number } | null;
}

export interface SearchQuery {
  q: string;
  regex?: boolean;
  case?: boolean;
  path?: string;
  limit?: number;
  /** A branch, change head, changeset or commit; the default branch when left out. */
  rev?: string;
  /** Lines kept around each match (0-3). */
  context?: number;
  /** Goes on after an earlier answer: its `next`. */
  after?: string;
}

// ── blame ──

export interface BlameRange {
  /** 1-based, inclusive. */
  start: number;
  end: number;
  changeset: string;
  git_commit: string | null;
  author: Signature;
  time: number;
  /** First line of the message. */
  message: string;
  /** The changeset's first parent, when the file was there: blame it to see the lines before this change. */
  before: string | null;
  /** The file's name at `before` when the changeset moved it there (an exact rename); null: the same name. */
  before_path: string | null;
}

export interface Blame {
  rev: string;
  changeset: string;
  path: string;
  lines: number;
  /** False when the walk stopped early; the remaining lines go to the oldest changeset reached. */
  complete: boolean;
  /** Binary files and files over 1 MiB: no ranges. */
  binary: boolean;
  ranges: BlameRange[];
}

// ── leaked secrets ──

/** Where roll secrets' values sit in the default branch's head (`GET …/leaks`): never the values. */
export interface LeakScan {
  head: string | null;
  files: number;
  /** `folder` is the secret's folder in its environment; `path` the file's. */
  found: { key: string; environment: string; folder: string; path: string; line: number }[];
  /** Files not read, and why. */
  skipped: string[];
  /** The scan stopped at its limit. */
  truncated: boolean;
  /** Commits read with `history`, and the ones that added a value (newest first). */
  commits: number;
  history: { key: string; environment: string; folder: string; changeset: string; path: string }[];
}

// ── webhooks and commit statuses ──

export const WEBHOOK_EVENTS = ["landed", "change", "review", "thread", "check", "queue", "work", "preview", "push", "budget", "masking", "comment", "bot", "bot_request", "release", "green"] as const;
export type WebhookEvent = (typeof WEBHOOK_EVENTS)[number];
/** `*` is every event there is on the day it's set: the server keeps their names and answers those. */
export const hearsAll = (events: readonly string[]) => events.includes("*") || WEBHOOK_EVENTS.every((e) => events.includes(e));

export interface Webhook {
  id: string;
  /** Scheme and host only (`https://hooks.example.com`): the URL is kept sealed and never returned. */
  url: string;
  /** Event names. `["*"]` sent is kept and answered as all their names. */
  events: string[];
  active: boolean;
  created_by: string;
  created_at: number;
  updated_at: number;
}

export interface WebhookInput {
  url?: string;
  events?: string[];
  secret?: string;
  active?: boolean;
}

export type StatusState = "pending" | "success" | "failure" | "error";

export interface Status {
  context: string;
  state: StatusState;
  target_url: string | null;
  description: string | null;
  creator: string;
  created_at: number;
  updated_at: number;
}

export interface CombinedStatus {
  changeset: string;
  git_commit: string | null;
  /** failure if any failed or errored, else pending if any is pending (or there are none), else success. */
  state: "pending" | "success" | "failure";
  total_count: number;
  statuses: Status[];
}

export interface PushEvent {
  ref: string;
  /** Null when the ref was created. */
  before: string | null;
  /** Null when the ref was deleted. */
  after: string | null;
  pusher: string | null;
  accepted: boolean;
  /** Why it was rejected (or queued). */
  reason: string | null;
}

export interface OwnerToken {
  token: string;
  id: string;
  /** The token's first 8 characters. */
  prefix: string;
  name: string;
  owner: string;
  created_at: number;
}

/** A token as listed: never the token itself. */
export interface OwnerTokenInfo {
  id: string;
  name: string;
  created_at: number;
  last_used_at: number | null;
  /** Null for tokens made before ids existed. */
  prefix: string | null;
}

export interface Competitor {
  name: string;
  per_seat_month?: number;
  per_seat_month_annual?: number;
  per_seat_month_monthly?: number;
  included_credits_per_seat?: number;
  credit_usd?: number;
  credits_per_review?: Record<string, number>;
  overage_per_reviewed_file?: number;
}

export type OnCap = "pause" | "byok_fallback" | "standard_only";

export interface Pricing {
  currency: string;
  hosted: {
    standard: { per_file: number; min_per_review: number };
    deep: { multiplier: number };
    max: { multiplier: number };
    chat: number;
  };
  byok: { standard: number; deep: number; max: number; chat: number };
  public_repos: { free_standard_reviews_per_month: number };
  human_monthly_cap: { standard: number; note: string };
  spending_caps: { on_cap: OnCap[] };
  competitors: Competitor[];
}

/** An owner's own model provider. The key itself is never returned. */
export interface ReviewProvider {
  owner: string;
  provider: AiProvider;
  base_url: string | null;
  model: string | null;
  secondary_model: string | null;
  /** A key pasted here (sealed): its last four characters. */
  key_last4: string | null;
  /** A key in roll secrets: `roll://ENV[/folder]/KEY`, read as whoever set it on every review. */
  key_ref: string | null;
  updated_at: number;
}

export interface ReviewProviderInput {
  provider?: AiProvider;
  /** The key, or a `roll://ENV[/folder]/KEY` reference you may reveal. */
  api_key: string;
  base_url?: string;
  model?: string;
  secondary_model?: string;
}

export interface Billing {
  owner: string;
  monthly_cap_usd: number | null;
  on_cap: OnCap;
  month: string;
  spent_usd: number;
  remaining_usd: number | null;
  updated_at: number | null;
}

export interface UsageRow {
  id: string;
  owner_id: string;
  repo_id: string;
  change_id: string;
  review_id: string | null;
  /** `explain`: another product's question; `preview_read`: a late read of a preview's results. Both count as chats. */
  kind: "review" | "chat" | "explain" | "preview_read";
  mode: AiMode | null;
  chosen_by: ChosenBy | null;
  reasons: string[];
  speed: AiSpeed | null;
  provider: AiProvider;
  model: string;
  key_source: KeySource;
  files_reviewed: number;
  input_tokens: number;
  output_tokens: number;
  cache_write_tokens: number;
  cache_read_tokens: number;
  /** Null for models without known rates. */
  provider_cost_usd: number | null;
  list_usd: number;
  price_usd: number;
  free: boolean;
  capped: boolean;
  human_author: boolean;
  author: string | null;
  public: boolean;
  /** YYYY-MM. */
  month: string;
  created_at: number;
}

export interface Usage {
  owner: string;
  month: string;
  totals: {
    reviews: number;
    chats: number;
    price_usd: number;
    list_usd: number;
    provider_cost_usd: number;
    free_reviews: number;
    capped_reviews: number;
    tokens: AiTokens;
  };
  by_repo: { repo: string; repo_id: string; count: number; price_usd: number }[];
  by_mode: Partial<Record<AiMode, { reviews: number; price_usd: number }>>;
  by_key: Partial<Record<KeySource, { count: number; price_usd: number }>>;
  cap: { monthly_cap_usd: number | null; on_cap: OnCap; remaining_usd: number | null };
  /** Newest first, 25 at most. */
  recent: UsageRow[];
}

// ── work items ──

export type WorkState = "open" | "claimed" | "review" | "done" | "closed";

/** Another issue, as a blocker names it. */
export interface WorkRef {
  id: string;
  number: number;
  title: string;
  state: WorkState;
}

export interface WorkItem {
  id: string;
  repo_id: string;
  repo: string;
  /** Shares the per-repo counter with changes. */
  number: number;
  title: string;
  body: string;
  labels: string[];
  priority: number;
  state: WorkState;
  /** `native`, `github#123`, or `linear#<Linear's issue id>` (a preview note's issue roll made there). */
  source: string;
  github_url: string | null;
  /** The host's issue it came from. */
  origin?: Origin | null;
  /** A GitHub issue whose author can't push to the repo: anyone could have opened it (MCP's lockdown withholds its text). */
  outside?: boolean;
  claimed_by: string | null;
  lease_until: number | null;
  /** The person who answers for it (roll bots, docs/code/bots.md §2.1); absent from an API without bots. */
  assignee?: WorkPerson | null;
  /** The bot that does it, under the assignee; absent from an API without bots. */
  delegate?: WorkPerson | null;
  /** The person who opened it (GitHub's "ana opened this issue"); null for an import or a bot's. */
  author?: WorkPerson | null;
  /** The issue (its number, same repo) it was closed as a duplicate of. */
  duplicate_of?: number | null;
  /** The repo's milestone it's in. */
  milestone?: MilestoneRef;
  /** How many of the issues it waits on aren't done or closed (a list's "blocked" mark). */
  blocked?: number;
  /** Change ids. */
  changes: string[];
  /** The same changes, named; absent from an API without bots. */
  linked?: { id: string; number: number; title: string; state: ChangeState }[];
  /** The goal it's part of (roll bots' leads). */
  parent_id?: string | null;
  /** What done means for it; [] when none. */
  acceptance?: { id: string; text: string; check: string | null }[];
  created_at: number;
  updated_at: number;
}

export interface WorkInput {
  title: string;
  body?: string;
  labels?: string[];
  priority?: number;
}

// ── GitHub ──

export interface GithubApp {
  configured: boolean;
  app_slug: string | null;
  /** Where to install the App on an account or organization. */
  install_url: string | null;
  /** People can authorize the App as themselves here (its client id and secret are set). */
  user_auth: boolean;
}

/**
 * A roll owner's own GitHub authorization (`GET /v1/code/github/me`). `enabled` is false when
 * people can't authorize here (no App, no client secret, or no `ROLL_SECRET_KEY`).
 */
export type GithubMe =
  | { connected: false; enabled: boolean }
  | {
      connected: true;
      enabled: true;
      login: string;
      id: number;
      avatar_url: string | null;
      /** Unix seconds when it lapses unless used (the refresh token's expiry); null: never. */
      expires_at: number | null;
      /** Unix seconds since when GitHub refuses to renew it, once that's a day. Missing on an older server. */
      refused_since?: number | null;
    };

/** An installation of roll's GitHub App bound to a roll owner: its one GitHub connection. */
export interface GithubConnection {
  installation_id: number;
  /** The GitHub user or organisation. */
  account: string;
  account_type: "User" | "Organization" | null;
  /** How many repositories it reaches now; null when GitHub didn't say. */
  repositories: number | null;
  suspended: boolean;
  /** GitHub's page for the installation. */
  manage_url: string | null;
  /** A person's name, "admin" or "migration". */
  bound_by: string;
  bound_at: number;
}

/** `GET /v1/code/owners/{owner}/github`. */
export interface OwnerGithub {
  /** roll's App is configured. */
  configured: boolean;
  /** People connect it from roll (else the operator binds one). */
  connect: boolean;
  can_manage: boolean;
  can_import: boolean;
  connections: GithubConnection[];
  /** The caller's own verified installations to pick from, after a trip with several. */
  pending: { installation_id: number; account: string; account_type: "User" | "Organization" }[];
  /** Bots waiting for the owner's admins to install roll's App: the owner's one ask. */
  waiting: { bot: string; bot_owner: string; since: number }[];
  install_url: string | null;
}

/** A repository a GitHub connection reaches, to import. */
export interface GithubRepoChoice {
  owner: string;
  name: string;
  full_name: string;
  private: boolean;
  default_branch: string;
  /** Unix seconds of the last push. */
  pushed_at: number | null;
  installation_id: number;
  /** The caller may import it: write on the owner (its connection), or they can push to it on GitHub (their own). */
  can_import: boolean;
  /** `owner/name` of the roll repo it's already connected to. */
  connected_repo: string | null;
}

export interface GithubRepoList {
  installations: { id: number; account: string; account_type: "User" | "Organization" }[];
  /** Newest push first. */
  repos: GithubRepoChoice[];
  install_url: string | null;
  /** More installations or repositories than one listing reads (10 × 300). */
  truncated: boolean;
}

export interface GithubRepo {
  owner: string;
  name: string;
  full_name: string;
  private: boolean;
  default_branch: string;
  /** `owner/name` of the roll repo it's already connected to. */
  connected_repo: string | null;
}

export interface GithubInstallation {
  id: number;
  account: string;
  account_type: "User" | "Organization";
  repos: GithubRepo[];
}

// ── events (SSE) ──

export interface LandedEvent {
  changeset: string;
  git_commit: string | null;
  ref: string;
  generation: number;
  message: string;
  author: string;
  /** Change id, when it landed through a change. */
  change: string | null;
  files: number;
  at: number;
}

export interface CodeEvents {
  landed: LandedEvent;
  change: Change;
  work: WorkItem;
  /** A check on a change, or a commit status posted for a changeset. */
  check: { change: string; check: Check } | { changeset: string; status: Status };
  preview: { change: string; preview: Preview | null };
  queue: QueueEvent;
  review: Review;
  thread: Thread;
  push: PushEvent;
  /** A workspace project's previews passed a share of their monthly budget (roll previews). */
  budget: { budget: { project: string; project_name: string; percent: number; spent_usd_month: number; max_usd_month: number; action?: "notify" | "sleep"; lifted?: "raised" | "notify" | "month" }; dashboard_url: string | null };
  /** Columns of a workspace project's parents its previews masked by default, each said once (roll previews). */
  masking: { masking: { project: string; project_name: string; resources: { resource: string; columns: number }[] }; dashboard_url: string | null };
  /** A comment on a change or an issue (roll bots): its subject is `{kind, id, repo}`. */
  comment: { action: "created" | "edited" | "deleted"; comment: { id: string }; subject: { kind: "change" | "work"; id: string; repo: string } };
  /** A bot's session in the repo moved (roll bots: `SessionSummary` and `Turn` of `bots-api.ts`; a chat's words are empty). */
  bot: { action: string; bot: { id: string; owner: string; handle: string; via?: string }; session: { id: string; subject: { kind: string; id: string } }; turn: unknown };
  /** One of a bot session's requests opened or moved on. */
  bot_request: { action: "opened" | "answered" | "expired" | "withdrawn"; bot: { id: string; owner: string; handle: string; via?: string }; session: { id: string; subject: { kind: string; id: string } }; request: { id: string } };
  /** A release published, a draft saved, edited or deleted (Releases). */
  release: { action: "published" | "created" | "edited" | "deleted"; release: Release };
  /** Everything passed on a newer commit of the default branch. */
  green: { branch: string; changeset: string; git: string | null; was: string | null };
}

// ── client ──

export { ApiError, INDEXING, isBusy, isIndexing } from "./code-call";

const enc = encodeURIComponent;
/** `owner/name` → `/v1/code/repos/owner/name`. */
const rp = (repo: string) => {
  const [owner, name] = repo.split("/");
  return `/v1/code/repos/${enc(owner)}/${enc(name ?? "")}`;
};
const ch = (id: string) => `/v1/code/changes/${enc(id)}`;
const wk = (id: string) => `/v1/code/work/${enc(id)}`;
/** Paths keep their slashes; each segment is encoded. */
const filePath = (path: string) => path.split("/").filter(Boolean).map(enc).join("/");
const qs = (q: Record<string, string | number | undefined | null>) => {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) if (v != null && v !== "") p.set(k, String(v));
  const s = p.toString();
  return s ? `?${s}` : "";
};

/**
 * The API against one base URL: the browser talks to `VITE_ROLL_API`, server functions to
 * `ROLL_API_URL` (see code-server.ts). Requests aren't cached; pass `token` (or a function that
 * reads it) for private repos and writes. `before` runs ahead of every request.
 * `onUnauthorized` hears every 401.
 */
export function createCodeApi(
  base: string,
  token?: string | (() => string | undefined),
  before?: () => Promise<unknown>,
  onUnauthorized?: () => void,
  more?: () => Record<string, string>,
) {
  const { auth, request, call, prefetch } = codeCall(base, token, before, onUnauthorized, more);

  /**
   * Landing answers 409 with the conflicting paths and 422 with blockers; those are results, not
   * errors. A 202 is the queue taking the change. Anything else (403 for a bypass without the admin
   * token, 409 for a landed change) stays an error.
   */
  const land = async (path: string, body?: unknown): Promise<LandResult> => {
    try {
      return await call<LandResult>("POST", path, body);
    } catch (e) {
      const settled = landOutcome(e);
      if (settled) return settled;
      throw e;
    }
  };

  return {
    /** Start the GETs a page will make (a route's `loader`: on hover, and as its navigation starts). */
    prefetch,
    info: () => call<CodeInfo>("GET", "/v1/code"),
    checkName: (name: string) => call<NameCheck>("GET", `/v1/code/names/${enc(name)}`),

    owners: () => call<Owner[]>("GET", "/v1/code/owners"),
    owner: (name: string) => call<Owner & { repos: Repo[] }>("GET", `/v1/code/owners/${enc(name)}`),
    createOwner: (name: string, kind: OwnerKind, display_name?: string) =>
      call<Owner>("POST", "/v1/code/owners", { name, kind, display_name }),
    updateOwner: (name: string, patch: { display_name?: string; bio?: string; url?: string; show_usage?: boolean }) =>
      call<Owner>("PATCH", `/v1/code/owners/${enc(name)}`, patch),
    ownerProfile: (name: string, at: { year?: number; day?: number } = {}) =>
      call<OwnerProfile>("GET", `/v1/code/owners/${enc(name)}/profile${qs(at)}`),
    follow: (name: string) => call<void>("PUT", `/v1/code/owners/${enc(name)}/follow`),
    unfollow: (name: string) => call<void>("DELETE", `/v1/code/owners/${enc(name)}/follow`),
    followers: (name: string) => call<{ items: Owner[] }>("GET", `/v1/code/owners/${enc(name)}/followers`),
    following: (name: string) => call<{ items: Owner[] }>("GET", `/v1/code/owners/${enc(name)}/following`),
    setPins: (name: string, repos: string[]) => call<{ pins: Repo[] }>("PUT", `/v1/code/owners/${enc(name)}/pins`, { repos }),
    starred: (name: string) => call<{ items: Repo[] }>("GET", `/v1/code/owners/${enc(name)}/starred`),
    star: (repo: string) => call<void>("PUT", `${rp(repo)}/star`),
    unstar: (repo: string) => call<void>("DELETE", `${rp(repo)}/star`),
    /** What of a repo reaches the person's inbox (GitHub's Watch). */
    watching: (repo: string) => call<{ level: WatchLevel }>("GET", `${rp(repo)}/watch`),
    /** Open ones soonest due first; `closed` the latest closed first; `all` both. */
    /** The repo's collaborators and pending invitations (writers). */
    collaborators: (repo: string) => call<Collaborator[]>("GET", `${rp(repo)}/collaborators`),
    /** Invite a person (or change an accepted one's level): the repo's admins, signed in. */
    inviteCollaborator: (repo: string, name: string, permission: "read" | "write") =>
      call<{ name: string; permission: string; state: string }>("PUT", `${rp(repo)}/collaborators/${enc(name)}`, { permission }),
    /** Take a collaborator or an invitation off (an admin), or leave (the person). */
    removeCollaborator: (repo: string, name: string) => call<void>("DELETE", `${rp(repo)}/collaborators/${enc(name)}`),
    acceptInvitation: (repo: string, name: string) => call<{ repo: string; permission: string; state: string }>("POST", `${rp(repo)}/collaborators/${enc(name)}/accept`),
    declineInvitation: (repo: string, name: string) => call<void>("POST", `${rp(repo)}/collaborators/${enc(name)}/decline`),
    /** The signed-in person's saved replies, by title. */
    savedReplies: () => call<SavedReply[]>("GET", "/v1/code/me/saved-replies"),
    saveReply: (title: string, body: string) => call<SavedReply>("POST", "/v1/code/me/saved-replies", { title, body }),
    deleteSavedReply: (id: string) => call<void>("DELETE", `/v1/code/me/saved-replies/${enc(id)}`),
    /** The signed-in person's pending invitations, newest first. */
    myInvitations: () => call<RepoInvitation[]>("GET", "/v1/code/me/invitations"),
    /** The repo's pictures, newest first (writers); `before`: the last one's id. */
    pictures: (repo: string, before?: string) => call<{ items: RepoPicture[]; linked_bytes: number; outside_bytes: number }>("GET", `${rp(repo)}/attachments${qs({ before })}`),
    deletePicture: (repo: string, id: string) => call<void>("DELETE", `${rp(repo)}/attachments/${enc(id)}`),
    milestones: (repo: string, state?: "open" | "closed" | "all") => call<Milestone[]>("GET", `${rp(repo)}/milestones${qs({ state })}`),
    milestone: (repo: string, number: number) => call<Milestone>("GET", `${rp(repo)}/milestones/${number}`),
    createMilestone: (repo: string, body: MilestoneInput & { title: string }) => call<Milestone>("POST", `${rp(repo)}/milestones`, body),
    updateMilestone: (repo: string, number: number, patch: MilestoneInput) => call<Milestone>("PATCH", `${rp(repo)}/milestones/${number}`, patch),
    deleteMilestone: (repo: string, number: number) => call<void>("DELETE", `${rp(repo)}/milestones/${number}`),
    watch: (repo: string, level: WatchLevel) => call<{ level: WatchLevel }>("PUT", `${rp(repo)}/watch`, { level }),
    stargazers: (repo: string) => call<{ items: Owner[] }>("GET", `${rp(repo)}/stargazers`),

    repos: (owner?: string) => call<Repo[]>("GET", `/v1/code/repos${qs({ owner })}`),
    repo: (repo: string) => call<Repo>("GET", rp(repo)),
    createRepo: (input: RepoInput) => call<Repo>("POST", "/v1/code/repos", input),
    updateRepo: (repo: string, settings: RepoSettings) => call<Repo>("PATCH", rp(repo), settings),
    deleteRepo: (repo: string) => call<null>("DELETE", rp(repo)),
    /** Moves the repo to another owner the caller manages (an org, docs/orgs.md); its old URL redirects. */
    transferRepo: (repo: string, owner: string) => call<Repo>("POST", `${rp(repo)}/transfer`, { owner }),

    /** `at`: only the refs at these changesets (200 at most). */
    refs: (repo: string, at?: string[]) => call<Ref[]>("GET", `${rp(repo)}/refs${at ? qs({ at: at.join(",") }) : ""}`),
    /** The refs a path starts with at a `/` (which branch a pasted `feature/login/src` names). */
    refsWithin: (repo: string, path: string) => call<Ref[]>("GET", `${rp(repo)}/refs${qs({ within: path })}`),
    /** `fold`: each folder holding only a folder says the run past it (`fold`), as the file table shows it. */
    tree: (repo: string, rev: string, path = "", fold = false) => call<Tree>("GET", `${rp(repo)}/tree/${enc(rev)}/${filePath(path)}${fold ? "?fold=1" : ""}`),
    /** Raw file bytes; fetch it directly or link to it. */
    blobUrl: (repo: string, rev: string, path: string) => `${base}${rp(repo)}/blob/${enc(rev)}/${filePath(path)}`,
    codeowners: (repo: string, path: string) => call<PathOwners>("GET", `${rp(repo)}/codeowners/${filePath(path)}`),
    symbol: (repo: string, name: string) => call<SymbolLookup>("GET", `${rp(repo)}/symbols/${enc(name)}`),
    /** A compare's unified diffs as one text file (`?format=diff`). */
    compareDiffUrl: (repo: string, from: string, to: string) => `${base}${rp(repo)}/compare/${enc(from)}...${enc(to)}?format=diff`,
    /** Raw file and the changeset it was read at (`X-Roll-Changeset`); null when missing. */
    blob: async (repo: string, rev: string, path: string) => {
      let res = await request("GET", `${rp(repo)}/blob/${enc(rev)}/${filePath(path)}`);
      // The server is sending as many long files as it can (it says when to come again): twice more before a page says so.
      for (let n = 0; n < 2 && res.status === 503; n++) {
        const s = Math.min(Number(res.headers.get("retry-after")) || 1, 5);
        await new Promise((r) => setTimeout(r, s * 1000));
        res = await request("GET", `${rp(repo)}/blob/${enc(rev)}/${filePath(path)}`);
      }
      if (res.status === 404) return null;
      if (!res.ok) throw new ApiError(`${res.status} ${res.statusText}`, res.status, null);
      return { bytes: new Uint8Array(await res.arrayBuffer()), changeset: res.headers.get("x-roll-changeset") };
    },
    /** What a file is without its bytes (`HEAD`): its size and the changeset it was read at; null when missing. */
    blobHead: async (repo: string, rev: string, path: string) => {
      const res = await request("HEAD", `${rp(repo)}/blob/${enc(rev)}/${filePath(path)}`);
      if (res.status === 404) return null;
      if (!res.ok) throw new ApiError(`${res.status} ${res.statusText}`, res.status, null);
      return { size: Number(res.headers.get("content-length") ?? 0), changeset: res.headers.get("x-roll-changeset") };
    },
    readme: (repo: string, rev: string, path?: string) =>
      call<Readme>("GET", `${rp(repo)}/readme/${enc(rev)}${qs({ path })}`),
    /** A notebook's markdown cells rendered (math, pictures), one per cell shown; null for the others. */
    notebook: (repo: string, rev: string, path: string) =>
      call<{ path: string; cells: (string | null)[] }>("GET", `${rp(repo)}/notebook/${enc(rev)}${qs({ path })}`),
    paths: (repo: string, rev: string) => patiently(() => call<Paths>("GET", `${rp(repo)}/paths/${enc(rev)}`)),
    /** `author`: the author's name or email holds it; `q`: the message holds it; `since`/`until`: unix
     *  seconds. A page short of `limit` with a cursor stopped at the API's read cap (20,000). */
    log: (repo: string, q: { rev?: string; path?: string; limit?: number; cursor?: string | null; author?: string; q?: string; since?: number; until?: number; follow?: 1 } = {}) =>
      call<HistoryPage>("GET", `${rp(repo)}/log${qs(q)}`),
    changeset: (repo: string, id: string) => call<Changeset>("GET", `${rp(repo)}/changesets/${enc(id)}`),
    blame: (repo: string, rev: string, path: string) => patiently(() => call<Blame>("GET", `${rp(repo)}/blame/${enc(rev)}/${filePath(path)}`)),
    compare: (repo: string, base: string, head: string) =>
      call<Compare>("GET", `${rp(repo)}/compare/${enc(base)}...${enc(head)}`),
    /** Tree to tree (`base..head`): what differs between two revisions, not since one left the other. */
    compareTrees: (repo: string, base: string, head: string) => call<Compare>("GET", `${rp(repo)}/compare/${enc(base)}..${enc(head)}`),
    writeChangeset: (repo: string, body: WriteChangeset) => call<Changeset>("POST", `${rp(repo)}/changesets`, body),
    land: (repo: string, body: (WriteChangeset | { changeset: string }) & { ref?: string; bypass?: boolean }) =>
      land(`${rp(repo)}/land`, body),

    /** Newest first, 200 at most. `state`: one or several, comma-separated; `before`: numbered
     *  below it (the next page); `q`: the title holds it, any case. */
    /** A page of a repo's pull requests: `before` a number, narrowed as `ChangeQuery` says (`@me`: the caller). */
    changes: (repo: string, state?: ChangeState | string, page: { before?: number; page?: number } & ChangeQuery = {}) =>
      call<Change[]>(
        "GET",
        `${rp(repo)}/changes${qs({ state, before: page.before, q: page.q || undefined, author: page.author, label: page.label, review_requested: page.review_requested, draft: page.draft === undefined ? undefined : String(page.draft), assignee: page.assignee, milestone: page.milestone, sort: page.sort, direction: page.direction, page: page.page })}`,
      ),
    createChange: (repo: string, body: ChangeInput) => call<Change>("POST", `${rp(repo)}/changes`, body),
    /** By per-repo number, or by `chg_…` id (landed events and work items carry ids). */
    change: (repo: string, ref: string | number) =>
      typeof ref === "string" && ref.startsWith("chg_")
        ? call<Change>("GET", ch(ref))
        : call<Change>("GET", `${rp(repo)}/changes/${enc(String(ref))}`),
    revise: (id: string, body: { changeset: string } | WriteChangeset) => call<Change>("POST", `${ch(id)}/revise`, body),
    /** `bypass` (admin token) lands past the merge queue; it's audited. */
    landChange: (id: string, opts: { bypass?: boolean; lane?: Lane; method?: LandMethod } = {}) =>
      land(`${ch(id)}/land`, opts.bypass || opts.lane || opts.method ? opts : undefined),
    updateChange: (id: string, patch: { title?: string; body?: string; draft?: boolean; labels?: string[]; work_item?: string; assignee?: string | null; milestone?: number | null }) => call<Change>("PATCH", ch(id), patch),
    approveRun: (id: string) => call<Change>("POST", `${ch(id)}/approve-run`),
    /** A new pull request undoing a landed one (GitHub's Revert button): opened, not landed. */
    revertChange: (id: string) => call<Change>("POST", `${ch(id)}/revert`),
    enqueue: (id: string, lane?: Lane, method?: LandMethod) => land(`${ch(id)}/enqueue`, { ...(lane ? { lane } : {}), ...(method ? { method } : {}) }),
    /** Moves a queued change to the other lane, keeping its place in time. */
    moveLane: (id: string, lane: Lane) => call<Change>("PATCH", `${ch(id)}/enqueue`, { lane }),
    dequeue: (id: string) => call<Change>("DELETE", `${ch(id)}/enqueue`),
    queue: (repo: string) => call<Queue>("GET", `${rp(repo)}/queue`),
    ci: (repo: string) => call<CiView>("GET", `${rp(repo)}/ci`),
    ciSuggest: (repo: string) => call<CiSuggestion>("POST", `${rp(repo)}/ci/suggest`),
    pauseQueue: (repo: string) => call<Queue>("POST", `${rp(repo)}/queue/pause`),
    /** Throw away what roll CI keeps for the repo (its build outputs and caches): managers only. */
    resetCi: (repo: string) => call<{ repo: string; reset: boolean }>("POST", `${rp(repo)}/ci/reset`),
    resumeQueue: (repo: string) => call<Queue>("POST", `${rp(repo)}/queue/resume`),
    /** A repo's CI runs and decisions, newest first. */
    ciRuns: (repo: string, f: RunFilter = {}) =>
      call<RunList>("GET", `${rp(repo)}/ci/runs${qs({ change: f.change, check: f.check, status: f.status, stage: f.stage, changeset: f.changeset, before: f.before, limit: f.limit })}`),
    /** A change's runs at its head (`all`: every head's), with the failed ones' summaries. */
    changeRuns: (id: string, all?: boolean) => call<ChangeRuns>("GET", `${ch(id)}/runs${qs({ all: all ? "true" : undefined })}`),
    green: (repo: string) => call<Green>("GET", `${rp(repo)}/green`),
    changeReceipt: (id: string) => call<Receipt>("GET", `${ch(id)}/receipt`),
    /** Writers: look at a change's head again (202; read the end in its receipt). */
    secondLook: (id: string, what: LookKind) => call<SecondLook>("POST", `${ch(id)}/second-look`, { what }),
    /** A person who can write: whether a finding (its place in the look's `tests`) was right. */
    judgeLook: (id: string, look: string, test: number, right: boolean) => call<SecondLook>("POST", `${ch(id)}/second-look/${enc(look)}/verdict`, { test, right }),
    ciEstimate: (repo: string) => call<CiEstimate>("GET", `${rp(repo)}/ci/estimate`),
    ciStarter: (repo: string) => call<CiStarter>("GET", `${rp(repo)}/ci/starter`),
    runFiles: (repo: string, run: number) => call<RunFiles>("GET", `${rp(repo)}/ci/runs/${run}/files`),
    ciRun: (repo: string, run: number) => call<Run>("GET", `${rp(repo)}/ci/runs/${run}`),
    /** A piece of a run's log: from `offset` (`limit` bytes, at most 1 MiB), or its last `tail` bytes. */
    ciLog: (repo: string, run: number, q: { offset?: number; limit?: number; tail?: number } = {}) =>
      call<LogPiece>("GET", `${rp(repo)}/ci/runs/${run}/log${qs(q)}`),
    /** Writers: stop a change's run; answers once it stopped. */
    cancelRun: (repo: string, run: number) => call<Run>("POST", `${rp(repo)}/ci/runs/${run}/cancel`),
    /** Writers: run that run's check again on its change's head (202, the new run queued). */
    rerunCheck: (repo: string, run: number) => call<Run>("POST", `${rp(repo)}/ci/runs/${run}/rerun`),
    /** The repo's managers: what its CI runs cost in a month (YYYY-MM; default this UTC month). */
    repoCiUsage: (repo: string, month?: string) => call<CiUsage>("GET", `${rp(repo)}/ci/usage${qs({ month })}`),
    /** Those who manage the owner: what its CI runs cost in a month. */
    ownerCiUsage: (owner: string, month?: string) => call<CiUsage>("GET", `/v1/code/owners/${enc(owner)}/ci/usage${qs({ month })}`),
    /** Those who manage the owner: its GitHub Actions jobs on roll's machines. */
    ciRepos: (owner: string, q?: string) => call<OwnerRepoActions>("GET", `/v1/code/owners/${enc(owner)}/ci/actions/repos${qs({ q })}`),
    /** The pull request on GitHub that moves `repo`'s jobs (`account/name` there). */
    moveToRoll: (owner: string, repo: string) => call<RepoActions>("POST", `/v1/code/owners/${enc(owner)}/ci/actions/repos/${repo.split("/").map(enc).join("/")}`),
    ciActions: (owner: string) => call<ActionsOnRoll>("GET", `/v1/code/owners/${enc(owner)}/ci/actions`),
    /** Jobs that say `runs-on: roll` run on roll's machines, or stop doing so (managers of the owner). */
    setCiActions: (owner: string, on: boolean, installation_id: number) => call<ActionsOnRoll>("PUT", `/v1/code/owners/${enc(owner)}/ci/actions`, { on, installation_id }),
    /** Those who manage the owner: its CI runners (its own machines). */
    ciRunners: (owner: string) => call<{ runners: CiRunner[] }>("GET", `/v1/code/owners/${enc(owner)}/ci/runners`),
    /** Those who manage the owner: register a runner; its token is answered once. */
    addCiRunner: (owner: string, name: string) => call<{ runner: CiRunner; token: string }>("POST", `/v1/code/owners/${enc(owner)}/ci/runners`, { name }),
    /** Those who manage the owner: revoke a runner (its token, link and passes). */
    revokeCiRunner: (owner: string, runner: string) => call<null>("DELETE", `/v1/code/owners/${enc(owner)}/ci/runners/${enc(runner)}`),
    /** The repo's writers: the runners its checks go to. */
    repoCiRunners: (repo: string) => call<RepoRunners>("GET", `${rp(repo)}/ci/runners`),
    /** The repo's managers: run its checks on one of the owner's runners, which may receive these
     *  secrets environments (none by default). */
    enableCiRunner: (repo: string, runner: string, environments: string[] = []) =>
      call<RepoRunners>("PUT", `${rp(repo)}/ci/runners/${enc(runner)}`, { environments }),
    /** The repo's managers: stop its checks going to a runner (its passes there stop counting). */
    disableCiRunner: (repo: string, runner: string) => call<null>("DELETE", `${rp(repo)}/ci/runners/${enc(runner)}`),
    /** The repo's managers: whether its checks fall back to roll's own runner. */
    setCiRunnerFallback: (repo: string, fallback: boolean) => call<RepoRunners>("PATCH", `${rp(repo)}/ci/runners`, { fallback }),
    audit: (repo: string) => call<AuditEntry[]>("GET", `${rp(repo)}/audit`),
    closeChange: (id: string) => call<Change>("POST", `${ch(id)}/close`),
    /** A closed change open again (writers; 409 when its branch has another open change). */
    reopenChange: (id: string) => call<Change>("POST", `${ch(id)}/reopen`),
    /** GitHub's Update branch (with rebase): the change replayed on the default branch as its next revision (409 on a conflict, naming its files). */
    updateBranch: (id: string) => call<Change>("POST", `${ch(id)}/update`),
    /** Auto-land on or off (a repo that lands directly; a person's). */
    autoLand: (id: string, on: boolean) => call<Change>(on ? "PUT" : "DELETE", `${ch(id)}/auto-land`),
    reportCheck: (id: string, check: { name: string; status: CheckStatus; url?: string; summary?: string }) =>
      call<Change>("POST", `${ch(id)}/checks`, check),
    createPreview: (id: string) => call<Change>("POST", `${ch(id)}/preview`),
    deletePreview: (id: string) => call<Change>("DELETE", `${ch(id)}/preview`),
    /** "Store in roll" for a `secret_unstored` notice: where it would go, then storing it as the caller. */
    unstoredTarget: (id: string, fingerprint: string) => call<UnstoredTarget>("GET", `${ch(id)}/unstored/${enc(fingerprint)}`),
    storeUnstored: (id: string, fingerprint: string, body: { key?: string; environment?: string; path?: string }) =>
      call<UnstoredStored>("POST", `${ch(id)}/unstored/${enc(fingerprint)}/store`, body),

    /** A person's Viewed marks on a pull request's files ({path: the fingerprint it was viewed at}). */
    viewed: (id: string) => call<Record<string, string>>("GET", `${ch(id)}/viewed`),
    markViewed: (id: string, path: string, print: string) => call<unknown>("PUT", `${ch(id)}/viewed`, { path, print }),
    unmarkViewed: (id: string, path: string) => call<unknown>("DELETE", `${ch(id)}/viewed${qs({ path })}`),
    /** What happened to it besides its pushes and comments, oldest first, 200 a page (`after`: a seq). */
    changeEvents: (id: string, after?: number) => call<ChangeHistoryEvent[]>("GET", `${ch(id)}/events${after ? `?after=${after}` : ""}`),
    /** Each push's head and base, newest first, 100 a page (`before`: the next page). */
    revisions: (id: string, before?: number) => call<ChangeRevision[]>("GET", `${ch(id)}/revisions${before ? `?before=${before}` : ""}`),
    reviews: (id: string) => call<Review[]>("GET", `${ch(id)}/reviews`),
    submitReview: (id: string, body: { verdict: Verdict; body?: string; comments?: NewReviewComment[] }) =>
      call<Review>("POST", `${ch(id)}/reviews`, body),
    dismissReview: (id: string, review: string, reason?: string) =>
      call<Review>("POST", `${ch(id)}/reviews/${enc(review)}/dismiss`, reason ? { reason } : {}),
    reviewStatus: (id: string) => call<ReviewStatus>("GET", `${ch(id)}/review-status`),
    threads: (id: string) => call<Thread[]>("GET", `${ch(id)}/threads`),
    createThread: (id: string, body: NewReviewComment) => call<Thread>("POST", `${ch(id)}/threads`, body),
    thread: (thread: string) => call<Thread>("GET", `/v1/code/threads/${enc(thread)}`),
    reply: (thread: string, body: string) => call<Thread>("POST", `/v1/code/threads/${enc(thread)}/comments`, { body }),
    /** A comment's author edits it (roll's own comments; 409 for a host's). */
    editThreadComment: (thread: string, comment: string, body: string) => call<Thread>("PATCH", `/v1/code/threads/${enc(thread)}/comments/${enc(comment)}`, { body }),
    /** Its author, or the repo's admins, delete it; the thread's last comment gone resolves it. */
    deleteThreadComment: (thread: string, comment: string) => call<unknown>("DELETE", `/v1/code/threads/${enc(thread)}/comments/${enc(comment)}`),
    resolveThread: (thread: string) => call<Thread>("POST", `/v1/code/threads/${enc(thread)}/resolve`),
    unresolveThread: (thread: string) => call<Thread>("POST", `/v1/code/threads/${enc(thread)}/unresolve`),
    /** Applies a comment's suggestion (default: the latest) as a new revision of the change. */
    /** `seen`: the comment's `updated_at` as read (edited since: 409, nothing applied). */
    applySuggestion: (thread: string, comment?: string, seen?: number) =>
      call<{ change: Change; thread: Thread }>("POST", `/v1/code/threads/${enc(thread)}/apply`, comment ? { comment, ...(seen ? { seen } : {}) } : {}),
    /** Several threads' suggestions as one revision (GitHub's "Add suggestion to batch"). */
    applySuggestions: (change: string, threads: { thread: string; comment?: string }[]) =>
      call<{ change: Change; threads: Thread[] }>("POST", `${ch(change)}/suggestions/apply`, { threads }),
    /** The caller's inbox, newest first; `all`: done rows too; `before` and `before_id`: the last row's `cursor` and `id` (the next page). */
    inbox: (q: { all?: boolean; done?: boolean; unread?: boolean; reason?: string; repo?: string; before?: number; before_id?: string; limit?: number } = {}) =>
      call<InboxItem[]>(
        "GET",
        `/v1/code/inbox${qs({ all: q.all ? "true" : undefined, done: q.done ? "true" : undefined, unread: q.unread ? "true" : undefined, reason: q.reason, repo: q.repo, before: q.before, before_id: q.before_id, limit: q.limit })}`,
      ),
    /** Whether the signed-in person muted a pull request or issue (false for anyone else). */
    muted: (kind: "change" | "work", id: string) => call<{ muted: boolean; subscribed: boolean }>("GET", `/v1/code/${kind === "work" ? "work" : "changes"}/${enc(id)}/mute`),
    /** Subscribe (`on`) to a pull request or issue without taking part (GitHub's Subscribe): every comment there reaches the person's inbox. */
    setSubscribed: (kind: "change" | "work", id: string, on: boolean) => call<null>(on ? "PUT" : "DELETE", `/v1/code/${kind === "work" ? "work" : "changes"}/${enc(id)}/subscription`),
    /** Mute (`on`) or unmute a pull request or issue in the person's own inbox (GitHub's Unsubscribe): only a mention reaches them there while muted. */
    setMuted: (kind: "change" | "work", id: string, on: boolean) => call<null>(on ? "PUT" : "DELETE", `/v1/code/${kind === "work" ? "work" : "changes"}/${enc(id)}/mute`),
    /** What people reacted on a pull request or an issue (`kind`) and on its comments, by comment id. */
    reactions: (kind: "change" | "work", id: string) =>
      call<{ subject: Reaction[]; comments: Record<string, Reaction[]> }>("GET", `/v1/code/${kind === "work" ? "work" : "changes"}/${enc(id)}/reactions`),
    /** The caller's reaction on it, or on comment `comment` of its conversation (`on`: add; else take back). */
    react: (kind: "change" | "work", id: string, emoji: ReactionEmoji, on: boolean, comment?: string) =>
      call<null>(on ? "PUT" : "DELETE", `/v1/code/${kind === "work" ? "work" : "changes"}/${enc(id)}${comment ? `/comments/${enc(comment)}` : ""}/reactions/${enc(emoji)}`),
    /** The caller's open pull requests across the repos they read (the ones they opened). */
    myChanges: () => call<Change[]>("GET", "/v1/code/me/changes"),
    /** The open issues given to the caller across the repos they read. */
    myWork: () => call<WorkItem[]>("GET", "/v1/code/me/work"),
    /** Marks the caller's rows read: `ids`, or every one up to `upto` (the newest row's `cursor` they saw). */
    inboxRead: (mark: { ids: string[] } | { upto: number; unread?: boolean; reason?: string; repo?: string }) => call<null>("POST", "/v1/code/inbox/read", mark),
    /** Marks the caller's rows done: out of the list until something new happens there. */
    inboxDone: (mark: { ids: string[] } | { upto: number; unread?: boolean; reason?: string; repo?: string }) => call<null>("POST", "/v1/code/inbox/done", mark),
    /** Done rows back in the list (an undo of Done). */
    inboxUndone: (ids: string[]) => call<null>("POST", "/v1/code/inbox/undone", { ids }),
    /** Rows back to unread (GitHub's Mark as unread). */
    inboxUnread: (ids: string[]) => call<null>("POST", "/v1/code/inbox/unread", { ids }),
    /** What of the inbox reaches the person's email, and whether mail goes out here at all. */
    myEmail: () => call<EmailSetting>("GET", "/v1/code/me/email"),
    setMyEmail: (level: EmailLevel) => call<EmailSetting>("PUT", "/v1/code/me/email", { level }),
    reviewRequests: (id: string) => call<ReviewRequest[]>("GET", `${ch(id)}/review-requests`),
    /** `@name`, `agent:name`, `app:name` or `roll`. */
    requestReview: (id: string, reviewer: string, required?: boolean) =>
      call<ReviewRequest[]>("POST", `${ch(id)}/review-requests`, required === undefined ? { reviewer } : { reviewer, required }),
    reviewSettings: (repo: string) => call<ReviewSettings>("GET", `${rp(repo)}/review-settings`),
    updateReviewSettings: (repo: string, patch: Partial<ReviewRules>) =>
      call<ReviewSettings>("PATCH", `${rp(repo)}/review-settings`, patch),

    reviewApps: (owner: string) => call<ReviewApp[]>("GET", `/v1/code/owners/${enc(owner)}/review-apps`),
    createReviewApp: (owner: string, input: ReviewAppInput) =>
      call<{ app: ReviewApp } & ReviewAppSecrets>("POST", `/v1/code/owners/${enc(owner)}/review-apps`, input),
    reviewApp: (id: string) => call<ReviewApp>("GET", `/v1/code/review-apps/${enc(id)}`),
    updateReviewApp: (id: string, patch: Partial<ReviewAppInput> & { active?: boolean }) =>
      call<ReviewApp>("PATCH", `/v1/code/review-apps/${enc(id)}`, patch),
    deleteReviewApp: (id: string) => call<null>("DELETE", `/v1/code/review-apps/${enc(id)}`),
    rotateReviewApp: (id: string) => call<ReviewAppSecrets>("POST", `/v1/code/review-apps/${enc(id)}/rotate`),
    deliveries: (id: string) => call<Delivery[]>("GET", `/v1/code/review-apps/${enc(id)}/deliveries`),
    redeliver: (id: string, delivery: string) =>
      call<Delivery>("POST", `/v1/code/review-apps/${enc(id)}/deliveries/${enc(delivery)}/redeliver`),

    reviewer: (repo: string) => call<ReviewerView>("GET", `${rp(repo)}/reviewer`),
    updateReviewer: (repo: string, patch: Partial<ReviewerSettings>) => call<ReviewerView>("PATCH", `${rp(repo)}/reviewer`, patch),
    /** Without `full`, only what changed since roll's last review. */
    runAiReview: (id: string, opts: { mode?: AiModeSetting; full?: boolean } = {}) =>
      call<{ job: AiJob }>("POST", `${ch(id)}/ai-review`, opts),
    aiJobs: (id: string) => call<AiJob[]>("GET", `${ch(id)}/ai-jobs`),
    learnings: (repo: string) => call<Learning[]>("GET", `${rp(repo)}/learnings`),
    addLearning: (repo: string, body: { text: string; path?: string }) => call<Learning>("POST", `${rp(repo)}/learnings`, body),
    deleteLearning: (repo: string, id: string) => call<null>("DELETE", `${rp(repo)}/learnings/${enc(id)}`),
    search: (repo: string, q: SearchQuery) =>
      patiently(() =>
        call<SearchResult>(
          "GET",
          `${rp(repo)}/search${qs({ q: q.q, regex: q.regex ? "true" : undefined, case: q.case ? "true" : undefined, path: q.path, limit: q.limit, rev: q.rev, context: q.context || undefined, after: q.after })}`,
        ),
      ),
    pricing: () => call<Pricing>("GET", "/v1/code/pricing"),
    /** Null when the owner uses roll's hosted reviewer. */
    /** The owner's own key, or null when reviews use roll's hosted key. */
    reviewProvider: async (owner: string) => {
      try {
        const p = await call<ReviewProvider | (Omit<ReviewProvider, "provider"> & { provider: null })>(
          "GET",
          `/v1/code/owners/${enc(owner)}/review-provider`,
        );
        return p.provider === null ? null : (p as ReviewProvider);
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) return null;
        throw e;
      }
    },
    setReviewProvider: (owner: string, input: ReviewProviderInput) =>
      call<ReviewProvider>("PUT", `/v1/code/owners/${enc(owner)}/review-provider`, input),
    clearReviewProvider: (owner: string) => call<null>("DELETE", `/v1/code/owners/${enc(owner)}/review-provider`),
    billing: (owner: string) => call<Billing>("GET", `/v1/code/owners/${enc(owner)}/billing`),
    setBilling: (owner: string, patch: { monthly_cap_usd?: number | null; on_cap?: OnCap }) =>
      call<Billing>("PUT", `/v1/code/owners/${enc(owner)}/billing`, patch),
    usage: (owner: string, month?: string) => call<Usage>("GET", `/v1/code/owners/${enc(owner)}/usage${qs({ month })}`),

    /** `state`: one or several, comma-separated (finished ones come newest first); `before`: numbered below it (the next page); `q`: the title holds it. */
    /** A page of a repo's issues, narrowed as `WorkQuery` says (`@me`: the caller; assignee `none`: nobody). */
    work: (repo: string, q: { state?: WorkState | string; before?: number; page?: number; limit?: number } & WorkQuery = {}) => call<WorkItem[]>("GET", `${rp(repo)}/work${qs({ ...q, q: q.q || undefined })}`),
    createWork: (repo: string, body: WorkInput) => call<WorkItem>("POST", `${rp(repo)}/work`, body),
    /** The highest-priority open item, leased to `agent`; null when there's nothing to do. */
    claim: (repo: string, agent: string, opts: { labels?: string[]; lease_s?: number } = {}) =>
      call<WorkItem | null>("POST", `${rp(repo)}/work/claim`, { agent, ...opts }),
    workItem: (repo: string, number: number) => call<WorkItem>("GET", `${rp(repo)}/work/${number}`),
    /** An issue by its id (`wi_…`): a pull request's linked issue. */
    workById: (id: string) => call<WorkItem>("GET", wk(id)),
    updateWork: (id: string, patch: Partial<WorkInput> & { state?: WorkState; duplicate_of?: number | null; milestone?: number | null }) => call<WorkItem>("PATCH", wk(id), patch),
    /** Every issue this one waits on, done or not (readers). */
    blockers: (id: string) => call<{ blocked_by: WorkRef[] }>("GET", `${wk(id)}/blockers`),
    /** Writers: the whole list (issues of the same repo by id or number, at most 30; 400 `cycle`). */
    setBlockers: (id: string, blocked_by: (string | number)[]) => call<{ blocked_by: WorkRef[] }>("PUT", `${wk(id)}/blockers`, { blocked_by }),
    heartbeat: (id: string, agent?: string) => call<WorkItem>("POST", `${wk(id)}/heartbeat`, { agent }),
    release: (id: string, agent?: string) => call<WorkItem>("POST", `${wk(id)}/release`, { agent }),
    complete: (id: string, agent?: string) => call<WorkItem>("POST", `${wk(id)}/complete`, { agent }),

    scanLeaks: (repo: string, history = 0) => call<LeakScan>("GET", `${rp(repo)}/leaks${history ? `?history=${history}` : ""}`),
    webhooks: (repo: string) => call<Webhook[]>("GET", `${rp(repo)}/webhooks`),
    createWebhook: (repo: string, input: WebhookInput & { url: string }) =>
      call<{ webhook: Webhook; ping: string; secret?: string }>("POST", `${rp(repo)}/webhooks`, input),
    updateWebhook: (repo: string, id: string, patch: WebhookInput) => call<Webhook>("PATCH", `${rp(repo)}/webhooks/${enc(id)}`, patch),
    deleteWebhook: (repo: string, id: string) => call<null>("DELETE", `${rp(repo)}/webhooks/${enc(id)}`),
    pingWebhook: (repo: string, id: string) => call<Delivery>("POST", `${rp(repo)}/webhooks/${enc(id)}/ping`),
    webhookDeliveries: (repo: string, id: string) => call<Delivery[]>("GET", `${rp(repo)}/webhooks/${enc(id)}/deliveries`),
    redeliverWebhook: (repo: string, id: string, delivery: string) =>
      call<Delivery>("POST", `${rp(repo)}/webhooks/${enc(id)}/deliveries/${enc(delivery)}/redeliver`),
    postStatus: (repo: string, rev: string, body: { state: StatusState; context?: string; target_url?: string; description?: string }) =>
      call<{ changeset: string; git_commit: string | null; status: Status; changes: string[] }>("POST", `${rp(repo)}/statuses/${enc(rev)}`, body),
    statuses: (repo: string, rev: string) => call<CombinedStatus>("GET", `${rp(repo)}/statuses/${enc(rev)}`),
    /** A token works until it's revoked, so it takes sudo mode: on `reauth_required` the person confirms it's them, then it's made. */
    createToken: (owner: string, name: string) => {
      const path = `/v1/code/owners/${enc(owner)}/tokens`;
      return withReauth(() => call<OwnerToken>("POST", path, { name }), `POST ${path}`);
    },
    tokens: (owner: string) => call<OwnerTokenInfo[]>("GET", `/v1/code/owners/${enc(owner)}/tokens`),
    revokeToken: (owner: string, id: string) => call<void>("DELETE", `/v1/code/owners/${enc(owner)}/tokens/${enc(id)}`),

    hosts: () => call<{ hosts: HostInfo[] }>("GET", "/v1/code/hosts"),
    hostConnections: (owner: string) => call<{ connections: HostConnection[] }>("GET", `/v1/code/owners/${enc(owner)}/hosts`),
    /** The new connection (no repos yet: `repos` comes with the list). */
    createHostConnection: (owner: string, input: HostConnectionInput) =>
      call<Omit<HostConnection, "repos">>("POST", `/v1/code/owners/${enc(owner)}/hosts`, input),
    /** Connect a repo to its host again: another of the owner's connections, the one it has (`{}`), or a plain remote's new login. */
    reconnectRepo: (repo: string, input: { connection?: string; username?: string; token?: string } = {}) => call<Repo>("PUT", `${rp(repo)}/remote`, input),
    /** Import a connected repo's history again after its import failed: it goes on from what's stored. */
    retryImport: (repo: string) => call<Repo>("POST", `${rp(repo)}/import`),
    deleteHostConnection: (owner: string, id: string) => call<void>("DELETE", `/v1/code/owners/${enc(owner)}/hosts/${enc(id)}`),
    /** A connection's token replaced in place: the host must take it, as the same account. */
    replaceHostToken: (owner: string, id: string, input: { token: string; username?: string; scheme?: string }) =>
      call<Omit<HostConnection, "repos">>("PUT", `/v1/code/owners/${enc(owner)}/hosts/${enc(id)}`, input),
    hostRepos: (owner: string, id: string, q: { search?: string; cursor?: string; limit?: number } = {}) =>
      call<{ repos: HostRepo[]; next: string | null }>("GET", `/v1/code/owners/${enc(owner)}/hosts/${enc(id)}/repos${qs(q)}`),

    github: () => call<GithubApp>("GET", "/v1/code/github"),
    installations: () => call<GithubInstallation[]>("GET", "/v1/code/github/installations"),
    githubMe: (owner: string) => call<GithubMe>("GET", `/v1/code/github/me${qs({ owner })}`),
    /**
     * Where to send the browser to authorize the App; the answer also sets the cookie the
     * callback checks (sent with credentials). GitHub comes back to `returnTo` (a dashboard path)
     * with `github=connected`, or `github=error&reason=state|denied|github|sealing`. The fallback
     * for an owner with no GitHub connection of its own (`ownerGithub`).
     */
    githubAuthorize: (owner: string, returnTo: string) => call<{ url: string }>("POST", "/v1/code/github/me/authorize", { owner, return_to: returnTo }),
    /**
     * Where to send the browser to install the App, or change what an installation reaches (the
     * same cookie as `githubAuthorize`). GitHub's setup redirect comes back to `returnTo` with
     * `github=installed`, or `github=requested` when an organisation's owners must approve it.
     */
    githubInstall: (owner: string, returnTo: string) => call<{ url: string }>("POST", "/v1/code/github/me/install", { owner, return_to: returnTo }),
    githubDisconnect: async (owner: string): Promise<void> => {
      await call<null>("DELETE", `/v1/code/github/me${qs({ owner })}`);
    },
    /** 409 with `{connected: false, reconnect}` when the owner isn't connected or must connect again. */
    githubRepos: (owner: string, q?: string) => call<GithubRepoList>("GET", `/v1/code/github/me/repos${qs({ owner, q })}`),
    /** The owner's one GitHub connection: anyone in the owner reads it (404 to anyone else). */
    ownerGithub: (owner: string) => call<OwnerGithub>("GET", `/v1/code/owners/${enc(owner)}/github`),
    /** What the owner's connection reaches, through its installations' own tokens. */
    ownerGithubRepos: (owner: string, q?: string) => call<GithubRepoList>("GET", `/v1/code/owners/${enc(owner)}/github/repos${qs({ q })}`),
    /**
     * Connect the owner's GitHub (its managers): GitHub's web flow, back to `returnTo` with
     * `github=connected`, `github=pick` (choose one of `pending`, then `ownerGithubBind`), or
     * `github=error&reason=not_admin|bound_elsewhere|not_installed|github|state`. Installed nowhere
     * the person administers: GitHub's install page first.
     */
    ownerGithubConnect: (owner: string, returnTo: string, installationId?: number) =>
      call<{ url: string }>("POST", `/v1/code/owners/${enc(owner)}/github/connect`, { return_to: returnTo, ...(installationId ? { installation_id: installationId } : {}) }),
    ownerGithubBind: (owner: string, installationId: number) => call<OwnerGithub>("POST", `/v1/code/owners/${enc(owner)}/github/bind`, { installation_id: installationId }),
    ownerGithubUnbind: async (owner: string, installationId: number): Promise<void> => {
      await call<null>("DELETE", `/v1/code/owners/${enc(owner)}/github/${installationId}`);
    },

    /** The repo's API base, for snippets agents can copy. */
    url: (repo: string) => `${base}${rp(repo)}`,
    eventsUrl: (repo: string) => `${base}${rp(repo)}/events`,
    /** A run's log as it's written (`LogStreamEvent`s), from byte `offset`. */
    ciLogStreamUrl: (repo: string, run: number, offset = 0) => `${base}${rp(repo)}/ci/runs/${run}/log/stream${qs({ offset })}`,
    /** The MCP endpoint, for agent configs. */
    mcpUrl: () => `${base}/v1/code/mcp`,
    /** Headers every request carries (for the event stream). */
    authHeaders: auth,
  };
}

export type CodeApi = ReturnType<typeof createCodeApi>;

/** The browser's client, against the local control plane, with the signed-in token if there is one. */
export const codeApi = createCodeApi(ROLL_API, getToken, undefined, requestSignIn);

/**
 * The land-like answers that are results rather than failures: 409 with conflicting paths and 422
 * with blockers. Null for anything else.
 */
export function landOutcome(e: unknown): LandResult | null {
  if (!(e instanceof ApiError)) return null;
  if (e.status === 409) {
    const d = e.body as { paths?: string[]; head?: string; error?: string } | null;
    if (d?.paths) return { status: "conflict", error: d.error ?? null, paths: d.paths, head: d.head ?? "" };
  }
  if (e.status === 422) {
    const d = e.body as { blockers?: Blocker[]; error?: string } | null;
    if (Array.isArray(d?.blockers)) return { status: "blocked", error: d.error ?? e.message, blockers: d.blockers };
  }
  return null;
}

/** True for a 404 from the API. */
export const isNotFound = (e: unknown) => e instanceof ApiError && e.status === 404;

export type EventHandlers = { [K in keyof CodeEvents]?: (data: CodeEvents[K]) => void } & { open?: (open: boolean) => void };

const EVENT_KINDS: (keyof CodeEvents)[] = ["landed", "change", "work", "check", "preview", "queue", "review", "thread", "push", "budget", "masking", "comment", "bot", "bot_request", "release", "green"];

/** Route one raw event to its handler; unknown kinds and bad JSON are dropped. */
export function dispatchEvent(handlers: EventHandlers, kind: string, data: string) {
  if (!EVENT_KINDS.includes(kind as keyof CodeEvents)) return;
  const fn = handlers[kind as keyof CodeEvents] as ((d: unknown) => void) | undefined;
  if (!fn) return;
  let parsed: unknown;
  try {
    parsed = JSON.parse(data);
  } catch {
    return;
  }
  fn(parsed);
}

/**
 * Subscribe to a repo's event feed (with the signed-in token, so private repos work). Reconnects
 * by itself after a drop. Returns the unsubscribe function.
 */
export function subscribe(repo: string, handlers: EventHandlers, api: CodeApi = codeApi) {
  return streamSse(api.eventsUrl(repo), {
    headers: api.authHeaders,
    onEvent: (e) => dispatchEvent(handlers, e.event, e.data),
    onOpen: (open) => handlers.open?.(open),
  });
}

// ── names ──

/** Owner names: 1–39 of `[a-z0-9-]`, no leading/trailing `-`, no `--`. Case-insensitive. */
export function validOwnerName(name: string) {
  return /^[a-z0-9](?:[a-z0-9]|-(?!-)){0,38}$/.test(name) && !name.endsWith("-");
}

/** Repo names: 1–100 of `[A-Za-z0-9._-]`, not `.`/`..`, not ending in `.git`. */
export function validRepoName(name: string) {
  return /^[A-Za-z0-9._-]{1,100}$/.test(name) && name !== "." && name !== ".." && !name.toLowerCase().endsWith(".git");
}

// ── formatting ──

/** `cs_` + 12 hex chars, the way ids are shown everywhere. */
/** Merges per second. */
export function formatMergeRate(n: number | null | undefined) {
  if (n == null || !Number.isFinite(n)) return "—";
  if (n === 0) return "0/s";
  if (n < 0.1) return `${n.toFixed(2)}/s`;
  if (n < 10) return `${n.toFixed(1)}/s`;
  return `${Math.round(n).toLocaleString("en-US")}/s`;
}

export function cloneCommand(repo: Pick<Repo, "clone_url">) {
  return `git clone ${repo.clone_url}`;
}

/** Changes still in play first (conflicts, landing, open), then landed and closed; newest first within. */
export function sortChanges(changes: Change[]) {
  const rank: Record<ChangeState, number> = { conflict: 0, queued: 1, open: 2, landed: 3, closed: 4 };
  return [...changes].sort((a, b) => rank[a.state] - rank[b.state] || b.updated_at - a.updated_at);
}

/** Languages by share, largest first. */
export function languageShares(languages: Record<string, number>) {
  const total = Object.values(languages).reduce((s, n) => s + n, 0);
  return Object.entries(languages)
    .filter(([, n]) => n > 0)
    .sort((a, b) => b[1] - a[1])
    .map(([name, bytes]) => ({ name, bytes, share: total ? bytes / total : 0 }));
}
