/**
 * The roll secrets HTTP API's shapes (docs/secrets.md, "Shapes"): what `crates/roll-secrets`
 * answers and takes. The dashboard's client (apps/dashboard/src/lib/secrets-api.ts) and this
 * package's both use them; change them with the contract.
 */

export type Action = "read" | "reveal" | "write" | "delete" | "admin" | "scan";
export type SecretType = "shared" | "personal";
export type LinkMode = "live" | "managed" | "dynamic";

export type Environment = {
  id: string;
  slug: string;
  name: string;
  position: number;
  kind: "standard" | "ephemeral";
  base: string | null;
  labels: Record<string, string>;
  expires_at: number | null;
  protected: boolean;
  approvals: number;
  /** Who may approve: people, or `role:X` (that role or higher); empty: its admins. */
  approvers: string[];
  /** How long an approval of a change here counts, in days (1–30, 7 by default). */
  approval_ttl_days: number;
  /** Who alone may apply a change here without its approvals (people, `group:<id>`, `role:X`); absent: its standing admins. */
  bypass?: string[];
  /** A signed-in person's session needs a recent sign-in here (step-up): to reveal, back up, bypass, purge or delete. Its protection says so, or roll secrets' policy does for every protected environment; never on an unprotected one. */
  step_up: boolean;
  /** Each reveal a person makes here waits on another person's approval (a reveal request); never on an unprotected one. */
  reveal_approval: boolean;
  /** Days each lasting approval recorded here lasts before its maker renews it (1–365); absent: until what it was for is removed. Only where reveals wait on approval. */
  lasting_days?: number;
  /** Days with no recorded use after which a lasting-access row here is flagged unused (30 by default). */
  unused_after_days: number;
  created_at: number;
  secrets: number;
  /** Keys unchanged for longer are flagged stale (insights); null: never. */
  max_age_days: number | null;
  /** The host opened change requests are announced to (the URL itself stays sealed). */
  notify: string | null;
  /** An ephemeral environment that may read a protected base (else it never does). */
  trusted: boolean;
  /** An ephemeral environment's branched resources (absent: none); keys linked to them come back in `followed`. */
  branches?: Branch[];
};
/** A resource a preview branched: a key linked to `kind` `parent` never resolves in its environment. */
export type Branch = { kind: string; parent: string };
/** A key left out because it links a branched resource: roll previews sets `name` from its branch's `field`. */
export type Followed = { name: string; kind: string; parent: string; field: string };
/** A linked key and what it links: the provider's resource kind and the resource. Names only. */
export type Linked = { name: string; kind: string; ref: string };
/** `PUT …/environments/{env}`: what it should be; `replace` also deletes its other own keys at `path`; `branches` replaces the list (absent keeps it). */
export type Ensure = Omit<NewEnvironment, "slug"> & { replace?: boolean };
export type Ensured = { environment: Environment; created: boolean; change: Change | null };
export type NewEnvironment = {
  slug: string;
  name?: string;
  kind?: "standard" | "ephemeral";
  base?: string;
  /** Ephemeral only: it may read a protected base (needs admin on it). */
  trusted?: boolean;
  labels?: Record<string, string>;
  expires_at?: number;
  ttl_minutes?: number;
  secrets?: Op[];
  /** Ephemeral only, and only roll previews (or the operator) adds one: the resources its preview branched. */
  branches?: Branch[];
};
/** `history_days`: how long old values are kept (null: for good). */
/** `validity_checks`: whether credentials found in code are checked with their providers (docs/secrets.md, "Is it live?"). */
/** What deleting the workspace project takes from roll secrets (`holds`: `null` for nothing), and how many days it stays recoverable. */
export type Deletion = { window_days: number; holds: string | null };
/** What a leaked managed key does (docs/secrets.md, "When a value leaks"): `managed` rotates it at once, `off` only reports it. */
export type LeakRotate = "managed" | "off";
export type Overview = { project: string; environments: Environment[]; previews: number; history_days: number | null; validity_checks: "on" | "off"; leaks: { rotate: LeakRotate }; breakglass: string[]; deletion: Deletion; /** How many names the caller may read in the standard environments, one a folder. */ names: number };
/** A credential to check: a found value and, for an AWS access key id, the secret access key next to it. */
export type ValidityProbe = { value: string; pair?: string | null };
/** What a credential's provider said: never its value. `invalid` is revoked, deleted or never real. */
export type CheckedCredential = {
  fingerprint: string;
  kind: string;
  result: "live" | "invalid" | "unknown";
  account?: string;
  checked_at?: number;
  /** Why it's `unknown`. */
  why?: string;
  /** A live one's kind has a roll rotator: roll secrets' AWS IAM users, or a project's GitHub App tokens. */
  rotator?: "aws-iam" | "github-app";
};
export type Folder = { path: string; name: string; secrets: number; folders: number };
/** `project`: a folder another project shares with this one (it exported it). */
export type Import = { project?: string; environment: string; path: string };
/** A project this folder is shared with. */
export type Export = { project: string; created_at: number; created_by: string };
export type Link = { kind: string; ref: string; field: string; mode: LinkMode; options?: Record<string, unknown> };
/** A canvas resource linked nowhere yet, its usual keys, and the environments they'd go to (`GET …/suggestions`). */
export type Suggestion = { kind: string; ref: string; name: string | null; links: { key: string; field: string; mode: LinkMode }[]; environments: string[] };
/** `project` on an import: another project that shares the folder. */
export type Source = { kind: "own" } | { kind: "import"; environment: string; path: string; project?: string } | { kind: "base"; environment: string };
export type Secret = {
  id: string;
  key: string;
  path: string;
  type: SecretType;
  version: number;
  comment: string;
  tags: string[];
  link: Link | null;
  fp: string;
  references: string[];
  updated_at: number;
  updated_by: string;
  source: Source;
  /** A personal value of the caller replaces it. */
  overridden: boolean;
  /** When the value stops working outside roll (ms), if someone said. */
  expires_at: number | null;
  /** Why a credential's value is easy to guess; only for a caller who may reveal it. */
  weak?: string;
  /** That it's a decoy (docs/secrets.md, "Decoys"): only for the project's admins. */
  decoy?: Decoy;
  /** The hosts its value may be sent to through a placeholder ("Using a key without seeing it"). */
  hosts?: Hosts;
};
/** Where a key's value may go through a placeholder: hostnames or `*.` one-label wildcards, and the
 * one header (`Authorization: Bearer {}`) or query parameter that carries it (not both). `untrusted`
 * needs one (400 `placement_required`); a binding with neither, from before that, is health's
 * `unplaced`. */
export type Hosts = { hosts: string[]; header?: string; query?: string; untrusted?: boolean };
/** A placeholder a resolve answered (never the placeholder itself). */
export type Placeholder = { key: string; id: string; hosts: string[]; expires_at: number };
/** A placeholder's record (`GET …/placeholders`). */
export type PlaceholderRecord = { id: string; environment: string; path: string; key: string; consumer: string; issued_by: string; maker: string | null; issued_at: number; expires_at: number; revoked_at: number | null };
/** A decoy key's mark: what it is, and its uses (each refused). The last use's where:
 * `used_ip`, plus the route pattern it called (`rlt`) or the endpoint it tried (`postgres`). */
export type Decoy = { kind: "rlt" | "postgres"; created_at: number; created_by: string; uses: number; used_at: number | null; used_ip: string | null; used_route: string | null; used_endpoint: string | null };
/** `POST …/environments/{env}/decoys`: a new key whose value is a decoy credential (`postgres`: a
 * connection string for a role of `resource`, a roll Postgres database on the project's canvas). */
export type NewDecoy = { key: string; kind: "rlt"; path?: string } | { key: string; kind: "postgres"; resource: string; path?: string };
/** `expires_at`: null clears it; absent keeps it. `confirm`: as a batch's. */
export type SetSecret = { value?: string; comment?: string; tags?: string[]; type?: SecretType; link?: Link | null; message?: string; expires_at?: number | null; if_version?: number; confirm?: string };
/** `path`: another folder for this one operation (default: the batch's). */
export type Op =
  | { op: "set"; key: string; value?: string; comment?: string; tags?: string[]; type?: SecretType; link?: Link | null; path?: string; expires_at?: number | null; if_version?: number }
  | { op: "delete"; key: string; type?: SecretType; path?: string; if_version?: number }
  /** A shared key moved to the folder `to` on the server (value, history, version and all; a sensitive one too). `path`: where it is; `replace`: a key already at `to` goes. */
  | { op: "move"; key: string; to: string; path?: string; if_version?: number; replace?: boolean };
/** `confirm`: the public certificate ids a 409 `confirm_required` named, to share one's private key between a protected environment and one that isn't anyway. */
export type Batch = { path?: string; message?: string; ops: Op[]; if_seq?: number; confirm?: string };
export type ChangeKind = "write" | "rollback" | "promote" | "rotate" | "request" | "rename";
export type Change = { seq: number; environment: string; path: string; message: string; by: string; at: number; keys: number; kind: ChangeKind };
/** `what`: added | changed | deleted | comment | tags | link | rotated */
export type Item = { key: string; path: string; type: SecretType; what: string[]; from_fp: string | null; to_fp: string | null };
export type Written = { change: Change | null; secret: Secret | null; warnings: string[] };
/** The client's `delete`: `deleted` is false when the key wasn't there. */
export type Deleted = { deleted: boolean; change: Change | null };
/**
 * The client's `secret`: one key's record as a folder sees it, never its value. `link_kind` is the
 * kind of the link the value comes from (`postgres`, `github`…), null for a value stored in roll;
 * `source` says where it's set (its own, a base's or an import's).
 */
export type SecretInfo = Pick<Secret, "key" | "path" | "type" | "version" | "comment" | "tags" | "source" | "updated_at" | "updated_by" | "expires_at"> & { link_kind: string | null };
/** `change` is null when nothing changed. */
/** `request`: the change request opened instead (a promotion into a protected environment). */
export type Applied = { change: Change | null; items: Item[]; warnings: string[]; request?: ChangeRequest };
export type StateRow = { key: string; path: string; version: number; fp: string; comment: string; tags: string[]; link: Link | null; at: number; expires_at: number | null };
export type ChangeDetail = Change & { items: Item[]; state?: StateRow[] };
export type Version = { version: number; seq: number; op: "set" | "delete"; what: string[]; purged: boolean; fp: string | null; comment: string; tags: string[]; link: Link | null; at: number; by: string; expires_at: number | null };
export type Problem = { key: string; problem: string };
/** `leases`: ids of dynamic credentials issued; `lease_ends`: when each ends (ms), as the lease list's `expires_at` (absent with no leases, and from a server before it). */
/** `dynamic`: the keys holding a dynamic link's short-lived credential. */
/** `dynamic`: keys holding a dynamic link's short-lived credential; `linked`: keys whose value comes from any link. */
/** `withheld`: sensitive keys left out (only roll's runtimes and syncs read them); `sensitive`: those included (a runtime's read), never to be shown. */
/** `digest` (with `?digest=1`): the folder's `…/digest`, taken just before this read (a watch compares from it). */
/** `followed`: keys linked to a resource the ephemeral environment's preview branched, left out of `values`. */
/** `plain`: keys that aren't credentials (tagged `plain`, and linked keys whose field is a host or a port): logs may show them; every other value is a secret. */
/** `GET …/secrets/{key}/totp`: a TOTP key's code (a credential), valid until `expires_at` (ms: the end of its step). */
export type Totp = { code: string; expires_at: number; period: number };
/** Printed, logged or stringified (`console.log`, `util.inspect`, `JSON.stringify`, `String`), a `Values` the client returns names its keys only; read values through `values`. */
export type Values = { values: Record<string, string>; problems: Problem[]; leases: string[]; lease_ends?: Record<string, number>; dynamic: string[]; linked: string[]; links?: Linked[]; plain?: string[]; withheld?: string[]; sensitive?: string[]; followed?: Followed[]; placeholders?: Placeholder[]; digest?: string };
/** What a watcher holds, for `POST …/values/delta`: its last answer's digest, basis and each key's stamp (`{}`: nothing held). */
export type HeldValues = { digest?: string; basis?: string; stamps?: Record<string, string> };
/**
 * `POST …/values/delta`'s answer. `delta: false`: the full set, with every key's stamp. `delta: true`: in `values` only the keys
 * that changed since the answer held, in `removed` the names it no longer answers, in `stamps` the changed keys'; every list is the
 * folder's whole. `basis` (sent back with the next claim) is absent when the folder's stamps couldn't be worked out.
 */
export type ValuesDelta = Values & { delta: boolean; digest: string; basis?: string; removed: string[]; stamps: Record<string, string> };
export type CellSource = "own" | "import" | "base";
/** `misfit`: the typed-key rule the stored value breaks (shown only to whoever may reveal it). */
export type Cell = { fp: string; version: number; updated_at: number; /** Not for a value another project shares. */ updated_by?: string; link: Link | null; reference: boolean; source: CellSource; comment: boolean; personal: boolean; misfit?: string; expires_at?: number };
/** `hidden`: set everywhere, and the caller may not see enough of the values to be told whether they're the same. */
export type RowStatus = "same" | "different" | "missing" | "hidden";
export type GridRow = { key: string; cells: Record<string, Cell | null>; status: RowStatus; /** The project requires it in every standard environment ("Required keys"). */ required: boolean };
export type Grid = { path: string; environments: string[]; rows: GridRow[]; folders: string[]; previews: number };
/** `GET …/grid?all=true`: every folder at once; `truncated`: there are more. */
export type Grids = { grids: Grid[]; truncated: boolean };
/** `hidden`: in both, but the caller can't compare them (it may not reveal one, or one is sensitive). */
export type CompareStatus = "same" | "different" | "only_from" | "only_to" | "hidden";
export type CompareRow = { key: string; status: CompareStatus; from: number | null; to: number | null };
export type Compare = { from: string; to: string; path: string; rows: CompareRow[] };
/** One key a promote would add or change (`what`: `added`, or `changed`, `comment`, `tags`, `link`, `expiry`), by fingerprint (the target's now → the one it would get; null where the caller may not reveal it there).
 * `per_environment`: why the key probably differs between the two environments by design (the target's own linked credential, a link to the source's resource, a credential's or an address's name); clients leave it unticked. */
/** `source_stamp`: the source key as the plan saw it; send it back in the promote's `expect` so the apply copies what was reviewed (409 `stale` if it moved). */
export type PromoteRow = Item & { per_environment?: string; source_stamp: string };
/** `POST …/promote` with `dry_run: true`: what it would do, writing nothing. `request`: the target takes changes only through approvals, so promoting opens a change request. A promote never removes a key. */
export type PromotePlan = { from: string; to: string; path: string; request: boolean; rows: PromoteRow[] };
export type RequestState = "open" | "approved" | "rejected" | "applied" | "closed" | "stale";
/** `gates`: the gates (folder, or null for the environment's) the review counts for. */
export type Review = { by: string; verdict: "approve" | "reject"; comment: string; at: number; gates?: (string | null)[]; /** The person behind `by` (their session or own token count as one approver). */ person?: string };
/** One item of a change request with its values: `now` is null for a new key or a live/dynamic link. */
/** `proposed_weak`: why the proposed credential is easy to guess. */
export type RequestValue = { key: string; path: string; type: "shared" | "personal"; delete: boolean; now: string | null; now_link: Link | null; proposed: string | null; proposed_link: Link | null; proposed_weak?: string; moved_from?: string; from_version?: number };

export type KeyInsight = { key: string; version: number; updated_at: number; updated_by: string; last_read_at: number | null; last_read_by: string | null; reads_30d: number; stale: boolean; expires_at: number | null; expiring: boolean;
  /** In a protected environment: unprotected environments holding the very same value. */
  exposed_in: string[];
  /** Why a credential's value is easy to guess; only for a caller who may reveal it. */
  weak?: string;
  /** Its value was found leaked and nobody dismissed that: gone once the value changes. */
  leak?: LeakAlert;
};
/** A token or identity that reaches a folder, with what it may do there. */
/** `disabled_at`: an identity a cut-off disabled (it doesn't log in). `skipped`: why the caller's cut-off would leave this token (it reaches beyond the project: only the operator revokes it). */
export type Holder = { id: string; name: string; actions: Action[]; expires_at: number | null; last_used_at: number | null; created_by: string; disabled_at?: number; skipped?: string };
/** A frozen folder: reads of its values answer 423 `frozen` to all but its admins. */
export type Freeze = { why: string; at: number; by: string };
/** `GET …/reach` (a project admin's): every way a folder's (or one key's) values can leave roll. Names only. */
export type Reach = {
  environment: string;
  path: string;
  key: string | null;
  protected: boolean;
  untrusted: boolean;
  /** roll-access tokens (`rlt_…`) whose rules reach it. */
  tokens: Holder[];
  identities: Holder[];
  /** The project's members whose role reveals it now (`admin`: an admin account, which reveals everything). */
  people: { user: string; handle: string; role: string; actions: Action[]; admin?: boolean }[];
  /** How many accounts are the operator's admins (null: nothing tells). */
  admins: number | null;
  /** Who they are to whoever reads this: roll's own people on roll.sh, else the people who run this server. */
  admins_are: "roll" | "server";
  /** Live OAuth connections (`rlo_…`: a person's MCP client or app) that reach it, by person (`created_by`). A cut-off's `tokens` revokes them too. */
  clients: Holder[];
  /** roll apps services that read it: `through` the folder they deploy with (`env:/path`) or a `roll://` variable. */
  services: { service: string; name: string; environment: string; through: string; last_deployed_at: number | null }[];
  /** Live agents sandboxes holding a copy of its values (`from`: `env` or `env:/path`). */
  sandboxes: { id: string; name: string; owner: string; by: string; from: string; keys: string[] }[];
  /** People who read it in 30 days and may no longer reveal it (`why`): they still know it. `via: "backup"`: they took (or compared) a backup, which holds every folder; `registrations`: what its keys carried out, and what to do about each. */
  knew: { user: string; last_at: number; reads: number; why: "left" | "role" | "gone"; via: "read" | "backup"; registrations?: string[] }[];
  /** The project's backup schedule: every value leaves in each backup, which only the holder of `recipient`'s secret key opens. `stopped`: its maker may no longer back the project up. */
  backups: { bucket: string; recipient: string; created_by: string; registrations: boolean; last_at: number | null; paused_at: number | null; stopped: boolean }[];
  syncs: { id: string; kind: string; target: unknown; last_synced_at: number | null; paused_at: number | null }[];
  /** Live dynamic credentials issued for its keys. */
  leases: { id: string; key: string; consumer: string; issued_at: number; expires_at: number }[];
  /** Live placeholders of its keys, wherever they were resolved (`through`: `env:/path` or `project prj_…`). */
  placeholders?: { id: string; key: string; consumer: string; maker: string | null; through: string; expires_at: number }[];
  /** Open one-time shares made from its keys, as their makers said (`from`). */
  shares: { id: string; note: string; key: string; created_by: string; expires_at: number }[];
  /** Shares made from its keys that were opened since `since`: whoever opened one has the value. */
  opened_shares: { key: string; created_by: string; opened_at: number; opens: number }[];
  /** Shares of the project, open or opened since `since`, that don't say where their value came from. */
  unattributed_shares: number;
  projects: string[];
  imported_by: string[];
  truncated: boolean;
  readers: { actor: string; last_at: number; reads: number }[];
  /** How far back `readers`, `knew` and `opened_shares` look (ms). */
  since: number;
  uncounted: string;
  frozen: Freeze | null;
};
/** `POST …/reach/cut-off`: what to cut (each on unless false; `freeze` off unless true), and why. */
export type CutOffRequest = { why: string; tokens?: boolean; identities?: boolean; leases?: boolean; placeholders?: boolean; shares?: boolean; syncs?: boolean; backups?: boolean; freeze?: boolean };
export type Cut = { id: string; name: string };
/** What a cut-off did: what was cut, and what couldn't be with why (the rest went on). `skipped`: tokens that reach beyond the project, left for the operator to revoke. `batches`: calls to roll-access, 500 grants each at most. */
export type CutOff = {
  environment: string;
  path: string;
  key: string | null;
  why: string;
  tokens: Cut[];
  skipped: (Cut & { why: string })[];
  identities: Cut[];
  logins: number;
  batches: number;
  leases: Cut[];
  /** Placeholders of its keys, ended. */
  placeholders?: Cut[];
  shares: Cut[];
  projects: string[];
  syncs: Cut[];
  /** The project's backup schedule, paused. */
  backups: Cut[];
  /** What left in backups taken by people who may no longer read it, and what to do about each: a backup can't be called back. */
  rotate: string[];
  frozen: boolean;
  failed: { what: "tokens" | "identities" | "logins" | "leases" | "placeholders" | "shares" | "syncs" | "backups" | "freeze" | "audit"; ids: string[]; why: string }[];
};
export type Insights = { path: string; max_age_days: number | null; reads_since: number; keys: KeyInsight[] };

export type ChangeRequest = {
  id: string;
  environment: string;
  path: string;
  message: string;
  /** Who opened it, as the audit log names them: an admin's session as its person (`usr_…`), a token as itself. */
  by: string;
  /** The person it counts as on approvals (a person's own token is them). */
  author: string;
  /** The caller opened it: their approval wouldn't count. */
  yours: boolean;
  /** It waits on the caller: open (or rejected), a gate they may approve still needs approvals, and they haven't approved it. */
  waiting_on_you: boolean;
  /** The caller's review would count (a standing approver of one of its gates, not the author); absent from a server before it. */
  may_review?: boolean;
  at: number;
  state: RequestState;
  items: Item[];
  reviews: Review[];
  /** The people whose approval counts for one of its gates now (within its TTL, among its approvers). */
  approvals: number;
  approvals_needed: number;
  /** What it must pass: the environment's policy (no `path`) and each folder policy covering a key it changes. */
  gates: { path?: string; approvals: number; approvers?: string[]; approval_ttl_days: number; approved: number }[];
  applied_seq: number | null;
  /** What it does instead of changing keys: a protected environment's delete, kept for the recovery window once applied, or a leaked key's rotation (its one item), with no grace for the leaked credential. */
  action?: "delete_environment" | "rotate";
  /** What applying it did instead: a leak's rotation whose key was already on another credential says `already rotated (…)` and issued nothing. */
  outcome?: string;
};

/** A person's request to reveal in an environment whose protection asks for approved reveals (docs/secrets.md, "Approved reveals"): names, never a value. */
export type RevealRequestState = "open" | "approved" | "denied" | "used" | "expired" | "withdrawn";
/** What a lasting-access approval is for: one registration that reads an environment as its maker until it's removed. Names and places, never a credential; sent back as a `lasting_approval_required` answer gave it. */
export type Lasting = {
  /** `bootstrap` (one more machine of a workload identity) and `promote` (a copy into another environment) are made once; `backup` is the project's schedule; `preview` is one of roll previews' rules its trusted previews read by (`secrets.allow_production`); `value-reference` (a value's `${env.KEY}`) and `import` (a folder's import) let another environment's readers read it; `base` (a trusted ephemeral environment on it) lets that one's readers read all of it. */
  registration: "sync" | "identity" | "reference" | "hosts" | "export" | "gateway" | "bootstrap" | "backup" | "promote" | "preview" | "value-reference" | "import" | "base";
  /** Which one: a sync's kind, an identity's name, a reference's reader, a gateway's name, a key, a folder, roll previews' rule (`secrets.base`, `env: KEY`), the key that references it (value-reference), the folder that imports it (import, `<environment>:<folder>`), the ephemeral environment (base). */
  name: string;
  environment: string;
  /** The folders it reads. */
  paths: string[];
  keys?: string[];
  /** Where the values go, or what it may do (value-reference and import: the folder whose readers read it, `<environment>:<folder>`; base: the ephemeral environment). */
  to: string;
  /** Who may log in as it: an identity's, a bootstrap token's. */
  trust?: LastingTrust;
  /** A digest of what it holds beyond what's shown (a sync's whole target and a backup's key, keyed by the deployment; a long name): bound, never shown. */
  bound?: string;
};
/** Who may log in as a workload identity, as a lasting approval names it: public parts only. */
export type LastingTrust = {
  kind: "oidc" | "aws" | "machine";
  issuer?: string;
  audience?: string;
  subject?: string;
  claims?: Record<string, string>;
  /** SHA-256 of the issuer keys it pins; absent: fetched from the issuer. */
  keys?: string;
  allowed_ips?: string[];
};
export type RevealRequest = {
  id: string;
  /** `look`: one reveal call. `lasting`: making one registration (`lasting`), once. */
  kind: "look" | "lasting";
  environment: string;
  path: string;
  /** Absent: every key in the folder and the folders under it. */
  keys?: string[];
  lasting?: Lasting;
  /** What it lets happen, in roll's words. */
  what: string;
  reason: string;
  /** Who asked, and the only credential that uses it: `usr_…` (any session of theirs) or `token:<id>`. */
  by: string;
  /** The person (`usr_…`) whose next reveal uses it. */
  person: string;
  state: RevealRequestState;
  created_at: number;
  /** Open: until a decision (a day). Approved: until its one use (an hour; while `held_by` holds it, the hold's end: 14 days after its approval). */
  expires_at: number;
  decided_by?: string;
  decided_at?: number;
  note?: string;
  used_at?: number;
  /** A lasting approval held for its person's change request (`req_…`) that adds the link it's for: used when that's applied, whenever that is, and by nothing else meanwhile. */
  held_by?: string;
  /** The caller asked for it: they never decide it. */
  yours: boolean;
  /** The caller may approve or deny it now. */
  may_decide: boolean;
  /** The caller may withdraw its approval now (`…/withdraw`): approved, not used yet, theirs to decide. */
  may_withdraw: boolean;
};
export type NewRevealRequest = { path?: string; keys?: string[]; reason: string } | { kind: "lasting"; lasting: Lasting; reason: string };
/** One registration that reads an environment as a person (`GET …/environments/{env}/lasting-access`, docs/secrets.md "Reviewing lasting access"): names and hosts, never a value or a credential. */
export type LastingAccess = {
  /** Which one: a sync's, an identity's or a gateway's id; the key's secret id (hosts); `<project>:<folder>` (export); roll previews' rule (preview); `lnk_…` (value-reference, import, base). */
  id: string;
  /** What it is, as a lasting request names it. */
  lasting: Lasting;
  /** The same in roll's words. */
  what: string;
  /** Who made it: `usr_…` or a token of theirs (`token:<id>`). */
  maker: string;
  /** The person (`usr_…`) it reads as; empty for a reference or an import no person wrote. */
  person: string;
  made_at: number;
  /** The lasting approval (a reveal request's id) it was made under; absent: made before approved reveals were turned on here, or while they were off. */
  approval?: string;
  /** It reads now: a paused sync or a disabled identity doesn't. */
  active: boolean;
  /** Why it can't be shown in full: a sync whose sealed URLs don't open (its target by host only, and no `lasting.bound`). */
  problem?: string;
  /** When it last read here: a sync's last push, an identity's last login, a gateway's link's last report, a backup's last run; the rest within the hour. */
  last_used_at?: number;
  /** No use recorded for the environment's `unused_after_days`, counted from when it was made or renewed. */
  unused: boolean;
  /** When its lasting approval here ends (the environment sets `lasting_days`); past it, it reads here no more until its maker renews it. */
  expires_at?: number;
  /** Its end has passed. */
  expired: boolean;
};
/** `POST …/environments/{env}/lasting-access/{registration}/{id}/renew`: the row's lasting approval moved on, spending the caller's approved lasting request for it (absent: renewed by someone who waits on no one). */
export type RenewedLasting = { registration: string; id: string; approval?: string; expires_at: number };
/** Something that stops working when an environment goes: a value elsewhere in the project that references it (`key`), or a folder here or in another project (`project`) that imports from it. Names only. */
/** What stops working when an environment goes: a key referencing it, a folder importing it, a roll apps service or agents sandbox reading it, a sync of it, or an identity or token whose scope names it.
 * `name`: the service, sandbox, identity or token's, or a sync's `kind target` (an identity's or token's, and its `id`, only for a project admin). */
export type EnvironmentBreak = { project?: string; environment: string; path: string; key?: string; via: "reference" | "import" | "service" | "sandbox" | "sync" | "identity" | "token"; name?: string; id?: string };
/** `GET …/environments/{env}/deletion`: what deleting it would do, before it's asked. */
export type EnvironmentDeletion = { environment: string; secrets: number; window_days: number; confirm: boolean; needs_request: boolean; approvals: number; breaks: EnvironmentBreak[] };
/** `DELETE …/environments/{env}`: null for an ephemeral one (gone), the window for a standard one, or the change request that deletes a protected one once approved. */
export type EnvironmentDeleted = null | { environment: string; deleted_at: number; purge_at: number } | { request: ChangeRequest };
/** `POST …/environments/{env}/recover`: the environment is back; managed links got new credentials (`rotated`), or say which didn't. */
export type RecoveredEnvironment = { project: string; environment: string; recovered_at: number; rotated: number; rotation_failed: string[] };
/** A folder's own change policy: its keys change only through approved requests. */
export type FolderPolicy = { path: string; approvals: number; approvers: string[]; approval_ttl_days: number; created_at: number; created_by: string };
export type LinkField = { field: string; label: string; modes: LinkMode[]; secret: boolean; suggest: string; credential?: string };
export type LinkTarget = { kind: string; ref: string; name: string; fields: LinkField[] };
export type Lease = {
  id: string;
  environment: string;
  /** The folder of the secret it was issued for (`/` for a retired credential's). */
  path: string;
  key: string;
  kind: "dynamic" | "retired";
  link: Link | null;
  consumer: string;
  issued_at: number;
  expires_at: number;
  revoked_at: number | null;
};
export type Token = {
  id: string;
  name: string;
  environments: string[] | null;
  paths: string[] | null;
  actions: Action[];
  expires_at: number | null;
  created_at: number;
  created_by: string;
  last_used_at: number | null;
  /** Client addresses (CIDRs) it works from; null: any. */
  allowed_ips: string[] | null;
  /** Only these encryption keys (`payments,pay-*`), when its rule names some; null: the project. */
  keys?: string | null;
  /** Only these secret keys of its folders (`STRIPE_KEY`), when its rule names some; null: every key. */
  only_keys?: string[] | null;
};
/** A one-time share (never its ciphertext): `open` until its last open, expiry or revocation. */
export type Share = { id: string; note: string; views_left: number; created_by: string; created_at: number; expires_at: number; opened_at: number | null; open: boolean; from?: ShareFrom };
/** The key a share's value came from (a cut-off of it expires the share). */
export type ShareFrom = { environment: string; path?: string; key: string };
/** `ciphertext`: base64url(nonce ‖ AES-256-GCM ciphertext) with `roll-share-v1` as associated data; `views` 1–10, `ttl_minutes` 5–10080. */
export type NewShare = { ciphertext: string; note?: string; views?: number; ttl_minutes?: number; from?: ShareFrom };
/** A secret request: a link asking someone outside roll for a folder's values (never a key). `outcome`: what the last answer became. */
export type ValueRequest = { id: string; environment: string; path: string; keys: string[]; note: string; answers_left: number; created_by: string; created_at: number; expires_at: number; answered_at: number | null; cancelled_at: number | null; open: boolean; outcome: { change: number } | { request: string } | null; /** Only in create's answer: the link's answer token (`rlq_…`) and `<dashboard>/request/<token>`. */ token?: string; link?: string };
/** `keys` 1–20; `ttl_minutes` 5–43200 (default 7 days); `answers` 1–10 (default 1). */
export type NewValueRequest = { keys: string[]; note?: string; ttl_minutes?: number; answers?: number };
export type KeyType = "url" | "int" | "port" | "bool" | "json" | "email" | "totp";
/** A key every standard environment must define in a folder; typed keys also say what its value must be. */
/** `owner`: who supplies it (a person or team), named in health and the daily notice. */
export type PasswordClass = "lower" | "upper" | "digit" | "symbol";
/** What a key's values must be made of, and what generators make (`classes` defaults to letters and digits; `symbols` to `!#%&*+-=?^_~`). */
export type PasswordPolicy = { length: number; classes?: PasswordClass[]; symbols?: string };
export type Required = { key: string; path: string; comment: string; type?: KeyType; pattern?: string; owner?: string; password?: PasswordPolicy };
/** A workload identity: CI jobs and clusters whose OIDC tokens match log in for a short-lived token. */
/** What a login proves itself with: an OIDC token, or a signed AWS `GetCallerIdentity`. */
export type IdentityKind = "oidc" | "aws" | "machine";
export type Identity = {
  id: string;
  name: string;
  kind: IdentityKind;
  /** An `aws` identity's role or user (also its `subject`; its `issuer` is `aws`). */
  arn?: string;
  /** What an `aws` identity's signed requests name in `X-Roll-Server-ID` (`ROLL_AWS_SERVER_ID`). */
  server_id?: string;
  /** The token's `iss`. */
  issuer: string;
  audience: string;
  /** The token's `sub`, or a pattern of it (`*` for any run of characters). */
  subject: string;
  /** Other claims that must match: a name (`ref`) or a JSON pointer (`/realm_access/roles`) to a
   *  value or a `*` pattern. An array claim matches when any element does; numbers and booleans
   *  match their JSON text. */
  claims: Record<string, string>;
  environments: string[] | null;
  paths: string[] | null;
  actions: Action[];
  ttl_minutes: number;
  created_at: number;
  created_by: string;
  last_used_at: number | null;
  last_subject: string | null;
  /** Client addresses (CIDRs) a login works from; null: any. */
  allowed_ips: string[] | null;
  /** How many keys it pins, when it carries its issuer's keys (a cluster roll can't reach). */
  pinned_keys?: number;
  /** The gateway it logs in (its tokens open that gateway's link and nothing else). */
  gateway?: string;
  /** The CAs (ids) its logins sign CSRs under, and nothing else: no values read or written. */
  sign_cas?: string[];
  /** When a cut-off disabled it, and why: it doesn't log in until an admin enables it. */
  disabled_at: number | null;
  disabled_why: string | null;
};
/** `sign_cas`: a login kept for certificates, signing CSRs under these CAs (ids) and nothing else (no paths, `actions: []`). */
type IdentityScope = { name: string; environments?: string[]; paths?: string[]; actions: Action[]; ttl_minutes?: number; allowed_ips?: string[]; gateway?: string; sign_cas?: string[] };
/**
 * `jwks`: the issuer's keys (a JWKS document as text); then the issuer is never fetched. An `aws`
 * identity takes one role or user instead (`arn:aws:iam::<account>:role/<name>`, or
 * `arn:aws:sts::<account>:assumed-role/<role>/<session prefix>*`). A `machine` identity takes
 * neither: its machines log in with bootstrap tokens made for it (docs/secrets.md, "On a VM").
 */
export type NewIdentity = IdentityScope & ({ kind?: "oidc"; issuer: string; audience: string; subject: string; claims?: Record<string, string>; jwks?: string } | { kind: "aws"; arn: string } | { kind: "machine" });
/** A machine identity's bootstrap token (`POST …/identities/{id}/bootstrap`): `minutes` 1–60 (default 10) to be exchanged, from `allowed_ips` only if given; each machine credential it leads to lives `credential_hours` (1–720, default 24). */
export type NewBootstrap = { minutes?: number; allowed_ips?: string[]; credential_hours?: number };
/** A bootstrap token (`rlbt_…`, in the answer this once) and the machine's chain. */
export type MadeBootstrap = { identity: string; chain: string; secret: string; expires_at: number };
/** One of a machine identity's machines (`GET …/identities/{id}/machines`): `waiting` until its bootstrap token is exchanged, `live`, `ended` (not replaced before it ended) or `revoked`. Never a secret. */
export type MachineChain = { chain: string; state: "waiting" | "live" | "ended" | "revoked"; credential_hours: number; created_at: number; created_by: string; refreshed_at: number | null; expires_at: number | null; revoked_at: number | null; revoked_why: string | null };
/** `only_keys`: only these keys of its folders (`STRIPE_KEY`), never a folder as a whole. */
export type NewToken = { name: string; environments?: string[]; paths?: string[]; only_keys?: string[]; actions: Action[]; expires_at?: number; ttl_days?: number; allowed_ips?: string[] };
/** `approval`: the approval that let the request through roll-access's gate (an `ask` approved; `until` when a rule it remembered allowed it). */
/** `seq` and `hash` place a row in its project's chain (absent on rows from before it); an `audit.digest` row's `digest` is roll's signed JWS of it. */
/** `actor` is who did it; `as_operator` marks an admin account's session (the actor is its person, acting with the operator's rights). Older rows say `operator` for every admin. */
export type AuditEntry = { id: number; seq?: number; hash?: string; at: number; actor: string; as_operator?: boolean; action: string; environment: string | null; path: string | null; keys: string[]; summary: string; ip: string | null; approval?: Approval; digest?: string };
/** Where the chain breaks: `edited`, `missing`, `rewritten`, `signature`, `pulled`, `truncated`, `cut`, `unchained`, `gap`, `head` or `stale`. */
export type AuditBreak = { seq?: number; reason: string; detail: string };
/** `GET …/audit/verify`: rows `from`–`head` walked, signed by a digest `through` a row. `legacy`: digests roll's issuer key signed before the digest key (they count); `pulled`: digests on keys pulled in an emergency (they don't), each covered by the good digest at `countersigned`, or not (`null`: a `pulled` break). */
export type AuditVerification = { ok: boolean; from: number | null; through: number | null; signed_at: number | null; head: number | null; rows: number; digests: number; unchained: number; broken: AuditBreak | null; legacy?: AuditLegacy; pulled?: AuditPulled[] };
export type AuditLegacy = { signer: "issuer key"; digests: number; through: number };
export type AuditPulled = { kid: string; pulled_at: number; digests: number; first: number; last: number; countersigned: number | null };
/** `by`: who approved it, in order (more than one when a policy asks for two people). */
export type Approval = { id: string; by?: string[]; until?: number };
/** `action`: the start of one (`secrets.`), or several with commas; `since`: rows at or after this time (ms); `before`: rows older than this id. */
export type AuditFilter = { env?: string; key?: string; actor?: string; action?: string; before?: number; since?: number; limit?: number; digests?: boolean };
export type AuditFormat = "csv" | "jsonl";
/** `GET …/backup/schedule`: the project sealed to `recipient` and put in one of its buckets, by itself. `paused_at`: a cut-off stopped it until it's set up again. */
export type BackupSchedule = { bucket: string; recipient: string; every_hours: number; keep: number; next_at: number; last_at: number | null; last_key: string | null; last_error: string | null; created_by: string; registrations: boolean; paused_at: number | null; paused_why: string | null };
export type NewBackupSchedule = { bucket: string; recipient: string; every_hours?: number; keep?: number };
/** What a project's events feed says happened (docs/secrets.md, "Events"); a family is `request.*`. */
export type SecretsEventKind =
  | "secret.changed"
  | "secret.deleted"
  | "secret.leaked"
  | "scan.finding"
  | "rotation.failed"
  | "rotation.succeeded"
  | "request.pending"
  | "request.decided"
  | "sync.failed"
  | "decoy.used"
  | "maker.unreachable"
  | "placeholder.echoed"
  | "placeholder.wrong_consumer"
  | "placeholder.wrong_host"
  | "production.unprotected"
  | "access.changed"
  | "env.deleted"
  | "env.recovered"
  | "project.deleted"
  | "project.recovered";
/** One event: `seq` is the audit chain's row number, so events come in commit order. `data` holds names, ids, versions, counts and reasons (always `actor`; `path` and `keys` when the row has them), never a value. `secret.changed` and `secret.deleted` carry `via`, `change` and `version` or `versions`. */
export type SecretsEvent = { seq: number; at: number; kind: SecretsEventKind; environment?: string; key?: string; data: Record<string, unknown> };
/** `latest: true` answers no events and the head (never with `after`); `limit` 1–500 (100). */
export type EventsQuery = { after?: number; limit?: number; kinds?: (SecretsEventKind | `${string}.*`)[]; environment?: string; latest?: boolean };
export type EventPage = { events: SecretsEvent[]; next: number };
/** Where a person's notifications go (docs/secrets.md, "Being told"): a channel through one of their own roll code chat installs, or their own account's address (never one named). */
export type NotificationChannel = { slack: { install: string; channel: string } } | { discord: { install: string; channel: string } } | { email: "own" };
/** `kinds` left out (or empty) is every kind; `environment` only that one's events. */
export type NewNotification = { kinds?: (SecretsEventKind | `${string}.*`)[]; environment?: string; channel: NotificationChannel };
/** A person's own subscription to a project's events. `disabled` once they can no longer read the project or use the install (`error` says which); `error` on an active one is the last delivery given up on. */
export type SecretsNotification = {
  id: string;
  project: string;
  user: string;
  kinds: string[];
  environment?: string;
  channel: NotificationChannel;
  state: "active" | "disabled";
  error?: string;
  error_at?: number;
  delivered: number;
  delivered_at?: number;
  created_at: number;
};
/** An audit stream to a SIEM: signed batches of new rows, in order. */
/** `format`: how a batch goes (`roll` signed JSON; `splunk`, `datadog` and `bearer` carry a token that is never shown). */
export type SinkFormat = "roll" | "splunk" | "datadog" | "bearer";
/** `paused`: held after its own pause row; `closing`: deleted, taking the rows up to its own delete. */
export type Sink = { id: string; url: string; format: SinkFormat; status: "new" | "ok" | "error" | "paused" | "closing"; error: string | null; failing_since: number | null; retry_at: number | null; cursor: number; delivered_at: number | null; created_at: number; created_by: string };
/** A sink's test event (`POST …/audit/sinks/{id}/test`). */
export type SinkTested = { ok: boolean; error: string | null };
export type Imported = Applied & { skipped: string[] };
/** A local copy against a folder (`POST …/environments/{env}/diff`): names only. */
export type FileDiff = { added: string[]; changed: string[]; same: string[]; missing: string[]; references: string[]; linked: string[] };
export type ImportedAsRequest = { request: ChangeRequest; skipped: string[] };
/** `docker`: Docker's `--env-file`; `kubernetes`: a Secret manifest (`name`, `namespace`). */
export type ExportFormat = "dotenv" | "json" | "shell" | "yaml" | "docker" | "kubernetes";
/** A one-way push of an environment's values to a platform outside roll (docs/secrets.md, "Syncs"). Never holds a value. */
export type Sync = {
  id: string;
  environment: string;
  path: string;
  kind: string;
  target: Record<string, unknown>;
  keys: string[] | null;
  prefix: string;
  /** How a key is named at the target (`{{prefix}}{{key}}` when absent): `{{key}}` once, with `{{prefix}}`, `{{environment}}` or `{{ENVIRONMENT}}`. */
  template?: string;
  /** A key removed in roll stays at the target. */
  keep_removed?: boolean;
  status: "pending" | "ok" | "error";
  error: string | null;
  last_digest: string | null;
  last_synced_at: number | null;
  /** Names at the target. */
  synced: number;
  signed: boolean;
  created_at: number;
  created_by: string;
  /** When it was paused, and why (a cut-off; roll, for a credential changed by someone who may not make the sync, or a day of failing): it pushes nothing until an admin resumes it. */
  paused_at: number | null;
  paused_why: string | null;
  /** A run `…/run` queued that hasn't pushed yet. */
  queued?: true;
  /** A certificate kind's: what the target calls what it pushed (an ACM ARN, a Key Vault certificate's latest version, a Cloudflare custom certificate's id). */
  remote_id?: string;
  /** A sync that signs in with roll's issuer (workload identity federation, a federated credential): the subject its cloud's trust names, `roll-secrets:<project>:sync:<id>`. */
  subject?: string;
};
/** What a sync would push before it exists (`POST …/syncs/preview`): names only. */
export type SyncPreview = { names: string[]; credentials: string[]; missing_credentials: string[]; unknown_keys: string[] };
export type NewSync = { environment: string; path?: string; kind: string; target: Record<string, unknown>; keys?: string[]; prefix?: string; template?: string; keep_removed?: boolean };
/** A sync's definition, edited under its id (`PUT …/syncs/{id}`): its kind, environment and folder stay. */
export type SyncEdit = Pick<NewSync, "target" | "keys" | "prefix" | "template" | "keep_removed">;
export type SyncField = { name: string; label: string; required: boolean; placeholder: string };
/** A kind the server registered: its target's fields, whether pushes carry values, whether it has a signing secret, whether it pushes one managed `pki` key's certificate (named alone in `keys`). */
export type SyncKind = { kind: string; label: string; values: boolean; signed: boolean; certificate: boolean; fields: SyncField[] };
/** `resealed`: "all", or how many projects still need the previous key (null without a key); `links`, `syncs`: the kinds registered. */
/** `customer_managed`: projects whose data key a customer's own KMS key wraps too. */
/** `issuer_pulled`: issuer keys an emergency rotation pulled from the JWKS in the last 30 days. */
export type Health = { ok: boolean; key: "env" | "kms" | "file" | "missing"; resealed: "all" | number | null; customer_managed: number; issuer_pulled?: { kid: string; pulled_at: number; detail: string }[]; links: string[]; syncs: string[] };
/** An IAM user whose access keys roll rotates, acting as one of the project's AWS roles (`role` is its id). */
export type AwsUser = { id: string; name: string; role: string; user: string; created_at: number; created_by: string };
/** An AWS role a project registered for dynamic credentials (its trust policy pins `sts:ExternalId` = `roll-secrets:<project>`). */
/** `trust`: `external_id` (roll's AWS role with the project's ExternalId) or `oidc` (roll's issuer: no AWS credential of roll's). */
export type AwsRole = { id: string; name: string; role_arn: string; trust: "external_id" | "oidc"; created_at: number; created_by: string };
/** Where a key is set (`GET /v1/secrets/search?key=`): names and versions, never a value. */
/** A deleted project in its recovery window (`GET /v1/secrets/deleted`): recoverable until `purge_at`. */
/** A deleted project, or a deleted environment (`environment`) of a project that isn't, in its recovery window. */
export type DeletedProject = { project: string; name: string; environment?: string; deleted_at: number; deleted_by: string; purge_at: number };
/** `POST …/recover`: the project is back; managed links got new credentials (`rotated`), or say which didn't. */
export type Recovered = { project: string; name: string; recovered_at: number; rotated: number; rotation_failed: string[] };
export type Place = { project: string; project_name: string; environment: string; path: string; key: string; version: number; updated_at: number; linked: boolean };
/** `GET /v1/secrets/search?key=`: the places (by project, environment, folder and key), and `truncated` when there are more than these. */
export type Found = { places: Place[]; truncated: boolean };
/** One thing to fix (`GET …/health`), worst first: where, never a value. */
/** How much a finding matters: `critical` and `serious` are to fix now (badges, Home, `roll secrets health`'s exit code), `warning` is worth a look. */
export type FindingLevel = "critical" | "serious" | "warning";
/** Where a leaked value was found, and whether roll can rotate it (`…/rotate`); otherwise revoke it where it was issued and set a new value. */
export type LeakAlert = { found: string; first_at: number; last_at: number; rotatable: boolean };
/** Why a finding isn't to fix (GitHub secret scanning's reasons). */
export type DismissReason = "revoked" | "false_positive" | "used_in_tests" | "wont_fix";
/** A finding someone dismissed (`POST …/health/dismiss`): listed, not counted. A leak's holds for the value that leaked. */
export type Dismissal = { reason: DismissReason; comment?: string; by: string; at: number };
/** A finding as Health lists it: what `…/health/dismiss` and `…/health/reopen` name. */
export type FindingRef = { issue: Finding["issue"]; environment: string; path: string; key: string };
export type Finding = { issue: "leaked" | "resource_leaked" | "decoy_used" | "production_unprotected" | "backup_left" | "off_policy" | "identity_refused" | "backup_failing" | "sink_failing" | "expired" | "rotation_failing" | "link_lapsed" | "revoke_failing" | "missing" | "exposed" | "public" | "weak" | "public_repo_no_leak_rotation" | "unplaced" | "kubernetes_unscoped" | "operator_made" | "sync_stopped" | "sync_holds_sensitive" | "syncs_faked" | "stored_cloud_key" | "identity_by_name" | "identity_any_ref" | "ca_public_domain" | "ca_key_unopened" | "renewal_ending" | "renewal_ended" | "expiring" | "certificate_expiring" | "stale" | "unread" | "unreferenced"; level: FindingLevel; environment: string; path: string; key: string; detail: string; owner?: string; decoy?: Decoy; leak?: LeakAlert; dismissed?: Dismissal; /** The key's version when the finding was made: a fix sends it as `if_version`. */ version?: number; /** An `operator_made` registration a standing admin may adopt (`POST …/adopt {kind: adopt, id: key}`). */ adopt?: string; /** A `resource_leaked` finding's resource, whose password is to be reset: `branch` when it's not the main one's, `public` when anybody may read where it was found. */ resource?: { kind: string; ref: string; name: string; branch?: string; public?: boolean } };
/** What stops once a resource moves to another project (`GET /v1/secrets/moves/{kind}/{ref}`): `more` keys the caller may not see. */
export type MoveStops = { project: string; stops: { environment: string; path: string; key: string; mode: "managed" | "live" | "dynamic" }[]; more: number };
/** roll secrets' policy (`GET`/`PUT /v1/secrets/policy`, the operator's or an admin account's): floors every project may only tighten; `null` is no floor. */
export type Guardrails = { production_approvals: number | null; leaks_rotate: "managed" | null; sync_kinds: string[] | null; no_stored_cloud_keys: boolean; max_token_days: number | null; no_breakglass: boolean; step_up_protected: boolean; updated_at: number | null; updated_by: string | null };
/** One project's findings (`GET /v1/secrets/findings`). `project` is empty for resources at home nowhere, which only roll's admins see. */
export type ProjectFindings = { project: string; project_name: string; findings: Finding[] };
/** A URL roll calls to issue and revoke a value that lives outside roll (`rotator` links). */
/** A managed credential and its rotation: its keys, resource, schedule, and why its last scheduled rotation failed. */
export type Rotation = { environment: string; path: string; keys: string[]; kind: string; ref: string; name: string; rotate_days: number | null; rotate_window: string | null; grace_minutes: number; issued_at: number | null; next_due: number | null; last_error: string | null; failed_at: number | null; waiting?: true /* it leaked, and a new one is on its way */ };
/** An encryption key (encryption as a service): its versions, never its material. */
/** A transit key version's public signing key (Ed25519): raw base64, PEM (SPKI) and a JWK. */
/** A version's public key: base64 (raw for Ed25519, SPKI DER for RSA and ECDSA), SPKI PEM and a JWK (`kid` `<name>:v<version>`). */
export type TransitPublicKey = {
  version: number;
  public_key: string;
  pem: string;
  jwk:
    | { kty: "OKP"; crv: "Ed25519"; x: string; kid: string; alg: "EdDSA"; use: "sig" }
    | { kty: "RSA"; n: string; e: string; kid: string }
    | { kty: "EC"; crv: "P-256"; x: string; y: string; kid: string; alg: "ES256"; use: "sig" };
};
/** Vault's transit names: AES (encrypts, signs Ed25519, HMACs), RSA (signs RS256/PS256, encrypts with OAEP), ECDSA P-256 (signs ES256). */
export type TransitKeyType = "aes256-gcm96" | "rsa-2048" | "rsa-3072" | "rsa-4096" | "ecdsa-p256";
export type TransitKey = {
  id: string;
  name: string;
  type: TransitKeyType;
  /** Seconds between automatic rotations; 0: only by hand. */
  auto_rotate_period: number;
  /** When the sweeper next rotates it (unix ms), with a period. */
  next_rotation?: number;
  latest_version: number;
  min_decrypt_version: number;
  versions: { version: number; created_at: number; imported?: boolean; vault_version?: number }[];
  created_at: number;
  created_by: string;
};
/** A project's certificate authority: what it signs for, and its certificate (PEM) for clients to trust. */
/** A certificate a CA signed for a CSR (`POST …/cas/{id}/sign`): the device keeps its key. */
/** A certificate a CA signed and that hasn't expired (`GET …/cas/{id}/certificates`). */
/** RFC 5280's reasons a project's CA takes on `…/cas/{id}/revoke` (the CRL's `reasonCode`, OCSP's `revocationReason`). */
export type CaRevokeReason = "keyCompromise" | "caCompromise" | "affiliationChanged" | "superseded" | "cessationOfOperation";
/** `reason`: why it was revoked, when one was given (ACME's revocations may give RFC 5280's other codes too). */
export type CaCertificate = { serial: string; names: string[]; source: "csr" | "link" | "acme" | "est"; not_after: number; issued_at: number; issued_by: string; revoked_at?: number; reason?: string };
/** `ca_chain`: the CA's certificate and, for an intermediate, every one above it up to the root (PEM). */
export type SignedCertificate = { certificate: string; ca: string; ca_chain: string; serial: string; names: string[]; not_after: number };
/**
 * A project's CA. An intermediate (`intermediate: true`) is `pending` (no `certificate`, signs nothing) with a `csr` for the
 * customer's root to sign, then `active` once `PUT …/cas/{id}/chain` installs it, with `ca_chain` up to the root.
 */
export type Ca = {
  id: string;
  name: string;
  certificate: string;
  status: "active" | "pending";
  intermediate: boolean;
  csr?: string;
  ca_chain?: string;
  /** Installed without name constraints within its domains (`unconstrained: true` on `…/chain`). */
  unconstrained: boolean;
  /** Which key a root signs with: 1 for its first, one more at each renewal with a new key (`…/renew {rekey: true}`). */
  generation: number;
  /** A root renewed with a new key: its certificate signed by the previous root (PEM), while that lasts. */
  cross_signed?: string;
  /** Roots a renewal with a new key replaced, until they end: each also signed by the newer key (`cross_signed`). */
  previous?: { generation: number; certificate: string; not_after: number; cross_signed?: string }[];
  domains: string[];
  allow_ip: boolean;
  max_days: number;
  /** The environments it links in, each by its own writers; absent: any, by the whole project's writers. */
  environments?: string[];
  created_at: number;
  created_by: string;
};
/** An ACME External Account Binding on a CA: what an account made with it may order (`names`: each takes every name under it; none: the CA's whole policy). */
export type AcmeBinding = { id: string; label: string; names: string[] | null; expires_at: number | null; created_at: number; created_by: string; revoked_at: number | null; revoked_by: string | null; used_at: number | null; accounts: number };
/** The device attestations a CA's ACME server takes for a device's permanent identifier (`device-attest-01`): Apple's Managed Device Attestation, Android's Key Attestation (a TEE's or StrongBox's; `require_strongbox`: StrongBox only). `no_binding`: accounts without an External Account Binding (Apple's MDM ACME payload sends none), which order only devices on the CA's inventory; only with `apple` or `android`. All off by default. */
export type DeviceAttest = {
  apple: boolean;
  android: boolean;
  require_strongbox: boolean;
  no_binding: boolean;
  /** Android keys of these apps only (`attestationApplicationId`'s package names); absent: any app's. */
  android_packages?: string[];
  /** Android keys of apps signed by these only (SHA-256 of a signing certificate, hex); absent: any signer's. */
  android_signers?: string[];
};
/** A CA's ACME directory, whether its bindings' names are pre-authorized (no challenge), the challenges it validates for names, the device attestations it takes, and its bindings (`GET …/cas/{id}/acme`). */
export type AcmeSettings = { directory: string; pre_authorize: boolean; challenges: ("http-01" | "dns-01" | "tls-alpn-01")[]; device_attest: DeviceAttest; devices: number; bindings: AcmeBinding[] };
/** A device on a CA's ACME inventory: its permanent identifier (a serial number, UDID or IMEI, kept upper-case), which an account without a binding may order until `expires_at` (ms; null: until it's removed). */
export type AcmeDevice = { identifier: string; label: string; expires_at: number | null; added_at: number; added_by: string };
/** A page of a CA's device inventory, in identifier order (`GET …/acme/devices?after=&limit=&prefix=`); `next` is the next page's `after`. */
export type AcmeDevicePage = { devices: AcmeDevice[]; next: string | null; total: number };
/** `POST …/acme/devices`: up to 10,000 a call (100,000 on a CA); one already on it has its label and end replaced. */
export type NewAcmeDevice = { identifier: string; label?: string; expires_at?: number };
/** `POST …/acme/devices`: `revoked` counts certificates from the inventory that ended after a device's new, earlier end. */
export type AcmeDevicesAdded = { added: number; updated: number; revoked: number; total: number };
/** `POST …/acme/devices/remove`: `revoked` counts the unexpired certificates they got through the inventory. */
export type AcmeDevicesRemoved = { removed: number; revoked: number; total: number };
/** `PATCH …/cas/{id}/acme`: either or both. */
export type AcmeChange = { pre_authorize?: boolean; device_attest?: Partial<DeviceAttest> };
/** A new binding and its HMAC key (base64url), shown this once. */
export type NewAcmeKey = AcmeBinding & { key_id: string; hmac_key: string; directory: string };
/** An EST enrolment binding on a CA: the HTTP Basic credentials a device enrols with (`names`: each takes every name under it; none: the CA's whole policy; `max_uses`: enrolments it makes, none: no cap; `renew_same_key`: a reenroll's CSR carries the key of the certificate it renews, which its signature proves the device holds; off, a new key with the password as the only proof). */
export type EstBinding = { id: string; label: string; names: string[] | null; expires_at: number | null; max_uses: number | null; uses: number; created_at: number; created_by: string; revoked_at: number | null; revoked_by: string | null; used_at: number | null; renew_same_key: boolean; /** Takes requests only through a TLS proxy the CA trusts: on from its first one through a proxy, or an admin's choice. */ proxied_only: boolean; batch: string | null; client_cert: EstClientCert | null; client_issuers: string[] | null };
/** Whether an enrolment needs (`required`) or checks when presented (`optional`) a device certificate from the binding's `client_issuer`, passed on by a TLS proxy the CA trusts. */
export type EstClientCert = "optional" | "required";
/** A TLS proxy a CA trusts to pass on a device's certificate: recognised by an HMAC with its secret (`hmac`) or by its address (`address`, only where nothing is in front of rolld); the certificate in `Roll-EST-Client-Cert` (`pem`) or Envoy's `X-Forwarded-Client-Cert` (`xfcc`). */
export type EstProxy = { id: string; label: string; proof: "hmac" | "address"; header: "pem" | "xfcc"; addresses: string[] | null; /** Ranges it was registered with before an address proxy took single hosts only: they match nothing now. */ too_wide?: string[]; created_at: number; created_by: string };
/** `POST …/cas/{id}/est/proxies`. */
export type NewEstProxy = { label?: string; proof?: "hmac" | "address"; header?: "pem" | "xfcc"; addresses?: string[] };
/** A new proxy and, for `hmac`, its secret, shown this once. */
export type NewEstProxyKey = EstProxy & { secret: string | null; proof_header: string | null; cert_header: string };
/** A CA's EST bases (roll's and RFC 7030's `/.well-known/est/{ca}`), its bindings and its TLS proxies (`GET …/cas/{id}/est`). */
export type EstSettings = { base: string; well_known: string; bindings: EstBinding[]; total: number; proxies: EstProxy[] };
/** What a new EST binding is (`POST …/cas/{id}/est/bindings`): one enrolment unless `max_uses` (1–100,000) or `reusable` (no cap) says otherwise. */
export type NewEstBinding = { label?: string; names?: string[]; days?: number; max_uses?: number; reusable?: boolean; renew_same_key?: boolean; proxied_only?: boolean; client_cert?: EstClientCert; client_issuer?: string };
/** A new binding with its username (its id) and password, shown this once. */
export type NewEstKey = EstBinding & { username: string; password: string; base: string };
/** A project's SSH CA: the principals it signs for, and its public key for servers' TrustedUserCAKeys. */
export type SshCa = { id: string; name: string; public_key: string; principals: string[]; max_hours: number; host_domains?: string[]; max_host_days: number; environments?: string[]; source_address?: string[]; force_command?: string; known_hosts?: string; created_at: number; created_by: string };
/** A person's own key certified by an SSH CA (`POST …/ssh-cas/{id}/sign-user`). */
export type UserCertificate = { certificate: string; serial: string; principals: string[]; valid_before: number };
/** A server's host key signed by an SSH CA (`POST …/ssh-cas/{id}/sign-host`). */
export type HostCertificate = { certificate: string; known_hosts: string; serial: string; hosts: string[]; valid_before: number };
/** A GCP service account or an Azure app that trusts roll's token for this project (dynamic `access_token` links). */
export type CloudAccount =
  | { id: string; name: string; cloud: "gcp"; audience: string; service_account: string; created_at: number; created_by: string }
  | { id: string; name: string; cloud: "azure"; tenant: string; client_id: string; scope: string; created_at: number; created_by: string };
export type NewCloudAccount = { name: string } & ({ cloud: "gcp"; audience: string; service_account: string } | { cloud: "azure"; tenant: string; client_id: string; scope?: string });
/** A Postgres, MySQL, Redis or MongoDB server outside roll: two login roles that take turns (managed), a group dynamic logins join, or both; the admin URL stays sealed. */
export type OutsideDatabase = { id: string; name: string; host: string; roles: string[]; group?: string; ca?: string; gateway?: string; created_at: number; created_by: string };
/** An LDAP or Active Directory server outside roll: one or two managed accounts (two take turns), a base dynamic users are made under (in `groups`), or both; the bind password stays sealed. */
export type DirectoryFlavor = "openldap" | "active_directory";
export type Directory = { id: string; name: string; url: string; flavor: DirectoryFlavor; bind_dn: string; user_base_dn?: string; managed_accounts: string[]; groups: string[]; ca?: string; gateway?: string; created_at: number; created_by: string };
/** A Snowflake account: a service user whose key slots take turns (managed), roles a user per lease is granted (dynamic), or both; the admin user's private key stays sealed. */
export type SnowflakeAuth = "key_pair" | "password";
export type SnowflakeAccount = { id: string; name: string; account: string; host: string; admin_user: string; admin_role?: string; admin_key_fp: string; auth: SnowflakeAuth; managed_user?: string; roles: string[]; created_at: number; created_by: string };
/** A MongoDB Atlas project, reached through its Admin API: two database users that take turns (managed), roles a user per lease gets (dynamic), or both; the service account's secret stays sealed. */
export type AtlasProject = { id: string; name: string; group_id: string; client_id: string; managed_users: string[]; roles: string[]; created_at: number; created_by: string };
export type NewAtlasProject = { name: string; group_id: string; client_id: string; client_secret: string; managed_users?: string[]; roles?: string[] };
export type NewSnowflakeAccount = { name: string; account: string; privatelink?: boolean; admin_user: string; admin_role?: string; admin_private_key: string; auth?: SnowflakeAuth; managed_user?: string; roles?: string[] };
export type NewDirectory = { name: string; url: string; bind_dn: string; bind_password: string; flavor: DirectoryFlavor; user_base_dn?: string; managed_accounts?: string[]; groups?: string[]; ca?: string; gateway?: string };
/** A gateway into a private network (docs/secrets.md, "Gateways"): a process inside it dials out to roll and relays roll's conversations with private databases and directories. `status` is what its link last reported; `allow` is the gateway's own allow-list, which it enforces. */
export type Gateway = {
  id: string;
  name: string;
  token_id?: string;
  created_at: number;
  created_by: string;
  status: { online: boolean; node?: string; version?: string; allow: string[]; connected_at?: number; last_seen_at?: number };
};
/** A new gateway and its roll token, shown once (none with `token: false`). */
export type MadeGateway = { gateway: Gateway; token?: string };
/** A GitHub App's installation; `repositories` and `permissions` are the most its tokens may reach. */
export type GitHubApp = { id: string; name: string; app_id: number; installation_id: number; api_base: string; repositories: string[]; permissions: Record<string, string>; created_at: number; created_by: string };
export type Rotator = { id: string; name: string; host: string; /** Each value it issues is tested (`{"action": "test"}`) before it's served. */ test: boolean; created_at: number; created_by: string };
/** A vendor roll issues and revokes keys at itself (`saas` links): its account, never the credential. */
export type SaasVendor = "sendgrid" | "twilio" | "okta" | "entra" | "auth0" | "gitlab" | "openai" | "datadog" | "cloudflare" | "databricks" | "confluent" | "sonarqube" | "jenkins" | "salesforce" | "prismacloud" | "paddle" | "cognito";
/** `credential_expires_at`: when the registered credential ends at the vendor (ms), if the admin gave it; health warns two weeks before. `retire_original` (Cognito, the maker's opt-in): a rotation that finds the app client's two slots full deletes the secret that isn't roll's current one, once that one's grace period has passed. */
export type SaasRotator = { id: string; name: string; vendor: SaasVendor; target: Record<string, unknown>; credential_expires_at?: number; created_at: number; created_by: string; retire_original?: boolean };
/** `credential` is sealed at once and never answered; `credential_expires_at` (ms, in the future) is when it ends at the vendor. */
/** `credential`: every vendor's but Cognito's, which acts as the project's AWS role `target.aws_role`. */
export type NewSaasRotator = { name: string; vendor: SaasVendor; target: Record<string, unknown>; credential?: string; credential_expires_at?: number; retire_original?: boolean };
/** `PATCH …/saas/{id}`: a new `credential` is checked with the vendor before it replaces the old one (linked keys keep working); `credential_expires_at: null` clears the date, and a new credential without one has none. */
/** `retire_original`: only the registration's maker turns it on (403 otherwise). */
export type SaasRotatorChange = { name?: string; credential?: string; credential_expires_at?: number | null; retire_original?: boolean };
/** A certificate from a public ACME CA, renewed by roll; keys link to it (`public_cert`, managed). Never a credential, the EAB key or the private key. `status`: `pending` until the first order, `failing` while the last one failed (`last_error`). `renews_at`: when the next renewal is due (0 once one was asked for: it is ordered now). */
export type PublicCertDns = "cloudflare" | "route53" | "rfc2136";
/** RFC 2136's server (`host:port`, port 53 unless given: the zone's primary), the zone every name is in, and the TSIG key's name and algorithm (`hmac-sha256` unless given). The key's secret is the `dns_credential`, never answered. */
export type Rfc2136Target = { server: string; zone: string; key_name: string; algorithm?: "hmac-sha256" | "hmac-sha512" };
/** `aws_role`: Route 53 as that project AWS role (no key kept). `rfc2136`: where RFC 2136 writes the records. `renewals_asked`: renewals asked for (and leaks') in the last 7 days, of 3; `renew_after`: while the caps (one an hour, three a week) hold one asked for now, when one may come. */
export type PublicCert = { id: string; name: string; directory_url: string; domains: string[]; dns_provider: PublicCertDns; aws_role?: string; rfc2136?: Rfc2136Target; eab_kid?: string; rotate_days?: number; status: "pending" | "issued" | "failing"; serial?: string; not_after?: number; issued_at?: number; renews_at?: number; renewals_asked: number; renew_after?: number; last_error?: string; failed_at?: number; previous_serial?: string; revocations?: PublicCertRevocation[]; created_at: number; created_by: string };
export type RevokeReason = "unspecified" | "keyCompromise" | "affiliationChanged" | "superseded" | "cessationOfOperation";
/** A certificate roll revoked (a leak's, `keyCompromise`, or by hand), or is still asking the CA to (`pending`, with why it failed). */
export type PublicCertRevocation = { serial: string; reason: RevokeReason; state: "revoked" | "pending" | "held"; asked_at: number; asked_by: string; revoked_at?: number; last_error?: string };
/** `serial`: `current` (the default: a new certificate is ordered at once) or `previous` (the one the last renewal replaced). */
export type RevokePublicCert = { serial?: "current" | "previous"; reason?: RevokeReason };
/** `directory_url`: Let's Encrypt (production or staging), ZeroSSL, Google Trust Services, or one the operator allows; `dns_credential`: the DNS provider's credential (Cloudflare: an API token with Zone DNS edit on the names' zones; Route 53: `ACCESS_KEY_ID:SECRET_ACCESS_KEY`; RFC 2136: the TSIG secret in base64), or for Route 53 `aws_role` instead (one of the project's AWS roles: no key kept); `rfc2136`: RFC 2136's server, zone and key (needed for it); `eab_*`: External Account Binding, for CAs that ask (ZeroSSL, Google); `rotate_days`: default two thirds of the certificate's lifetime, at most the lifetime less 14 days. */
export type NewPublicCert = { name: string; directory_url: string; domains: string[]; dns_provider: PublicCertDns; dns_credential?: string; aws_role?: string; rfc2136?: Rfc2136Target; eab_kid?: string; eab_hmac_key?: string; rotate_days?: number };
/** New `domains`, a new `dns_credential`, (Route 53) a new `aws_role` or (RFC 2136) a new `rfc2136` order a new certificate at once; `rotate_days: null` goes back to the default. */
export type PublicCertChange = { name?: string; domains?: string[]; dns_credential?: string; aws_role?: string; rfc2136?: Rfc2136Target; rotate_days?: number | null };
/** A Kubernetes cluster whose service accounts get short-lived tokens per lease (dynamic `kubernetes` links); the admin token and the CA stay sealed. */
/** `namespaces`: those its links may name (a name, `prefix-*` or `*`); `null`: registered before allowlists, so any, cluster-wide too. */
export type KubernetesCluster = { id: string; name: string; api_url: string; has_ca: boolean; namespaces: string[] | null; cluster_wide: boolean; created_at: number; created_by: string };
/** `token`: a service account token that may create tokens; `ca_pem`: the cluster's CA, when it isn't publicly trusted; `cluster_wide`: links' roles may be cluster-wide (default not). */
export type NewKubernetesCluster = { name: string; api_url: string; ca_pem?: string; token: string; namespaces: string[]; cluster_wide?: boolean };
/** A project admin's change to where a cluster's links may reach; one registered before allowlists needs `namespaces`. */
/** `token`: a new admin token, checked with the API server first; the cluster is then the caller's. */
export type KubernetesClusterChange = { namespaces?: string[]; cluster_wide?: boolean; token?: string };
/** `personal`: the caller can own personal values (a signed-in person, or a client they signed in as themselves). */
export type WhoAmI = { principal: string; project?: string | null; scopes?: unknown; personal?: boolean };

/** A sealed box (base64url fields): `v` 1 is `roll-seal-v1` (X25519), 2 is `roll-seal-v2-p256` (ECDH P-256); then HKDF-SHA256 and AES-256-GCM. */
export type Sealed = { v: number; epk: string; nonce: string; ct: string };
/** A resolve sealed to the caller's key: `sealed` opens to the JSON of `Values.values`, with `context` as the associated data. */
export type SealedValues = { sealed: Sealed; context: string; problems: Problem[]; leases: string[]; lease_ends?: Record<string, number>; dynamic: string[]; linked: string[]; followed?: Followed[] };
