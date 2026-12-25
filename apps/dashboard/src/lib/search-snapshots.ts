/** A repository as `GET _snapshot` lists it. */
export interface Repository {
  type: string;
  settings?: Record<string, unknown>;
}

// --- Snapshots ---------------------------------------------------------------------------------

/** A snapshot as `GET _snapshot/<repository>/_all` lists it (the fields the panel reads). */
export interface SnapshotInfo {
  snapshot: string;
  uuid: string;
  repository?: string;
  indices?: string[];
  data_streams?: string[];
  index_details?: Record<string, { size_in_bytes?: number; shard_count?: number }>;
  include_global_state?: boolean;
  state: string;
  start_time_in_millis?: number;
  end_time_in_millis?: number;
  duration_in_millis?: number;
  failures?: { index?: string; shard_id?: number; reason?: string; status?: string }[];
  shards?: { total: number; failed: number; successful: number };
  metadata?: { policy?: string } & Record<string, unknown>;
}

export interface SnapshotRow {
  repository: string;
  name: string;
  uuid: string;
  state: string;
  indices: string[];
  dataStreams: string[];
  /** Summed from `index_details` (null when the cluster doesn't give them: OpenSearch). */
  sizeBytes: number | null;
  startMs: number | null;
  durationMs: number | null;
  shards: { total: number; failed: number; successful: number };
  failures: string[];
  globalState: boolean;
  /** The SLM policy that took it. */
  policy: string | null;
}

/** Each repository's snapshots as rows, newest first. */
export function snapshotRows(byRepo: Record<string, SnapshotInfo[]>): SnapshotRow[] {
  const rows: SnapshotRow[] = [];
  for (const [repository, list] of Object.entries(byRepo)) {
    for (const s of list) {
      const details = s.index_details ? Object.values(s.index_details) : null;
      rows.push({
        repository,
        name: s.snapshot,
        uuid: s.uuid,
        state: s.state,
        indices: s.indices ?? [],
        dataStreams: s.data_streams ?? [],
        sizeBytes: details ? details.reduce((n, d) => n + (d.size_in_bytes ?? 0), 0) : null,
        startMs: s.start_time_in_millis ?? null,
        durationMs: s.state === "IN_PROGRESS" ? null : (s.duration_in_millis ?? null),
        shards: s.shards ?? { total: 0, failed: 0, successful: 0 },
        failures: (s.failures ?? []).map((f) => [f.index && `${f.index}${f.shard_id !== undefined ? `[${f.shard_id}]` : ""}`, f.reason].filter(Boolean).join(": ")),
        globalState: !!s.include_global_state,
        policy: typeof s.metadata?.policy === "string" ? s.metadata.policy : null,
      });
    }
  }
  return rows.sort((a, b) => (b.startMs ?? 0) - (a.startMs ?? 0) || a.name.localeCompare(b.name));
}

/** A name for a snapshot taken by hand (`snapshot-2026.11.18-1630`, UTC). */
export function snapshotName(now: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `snapshot-${now.getUTCFullYear()}.${p(now.getUTCMonth() + 1)}.${p(now.getUTCDate())}-${p(now.getUTCHours())}${p(now.getUTCMinutes())}`;
}

/** Comma- or space-separated index patterns as a list ([] for none, which means all). */
export function patternList(text: string): string[] {
  return text
    .split(/[\s,]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

// --- Restore -----------------------------------------------------------------------------------

export interface RestoreForm {
  /** null: every index (and data stream) in the snapshot. */
  indices: string[] | null;
  rename: { pattern: string; replacement: string } | null;
  includeAliases: boolean;
  includeGlobalState: boolean;
  partial: boolean;
}

export const RESTORE_DEFAULTS: RestoreForm = { indices: null, rename: null, includeAliases: true, includeGlobalState: false, partial: false };

/** `POST _snapshot/<repo>/<snapshot>/_restore`: only what differs from Elasticsearch's defaults. */
export function restoreRequest(repo: string, snapshot: string, f: RestoreForm): { path: string; body: Record<string, unknown> } {
  const body: Record<string, unknown> = {};
  if (f.indices) body.indices = f.indices.join(",");
  if (f.rename && f.rename.pattern) {
    body.rename_pattern = f.rename.pattern;
    body.rename_replacement = f.rename.replacement;
  }
  if (!f.includeAliases) body.include_aliases = false;
  if (f.includeGlobalState) body.include_global_state = true;
  if (f.partial) body.partial = true;
  return { path: `/_snapshot/${encodeURIComponent(repo)}/${encodeURIComponent(snapshot)}/_restore`, body };
}

/** One restored index's recovery, from `GET <indices>/_recovery`. */
export interface RecoveryProgress {
  index: string;
  /** Recovered bytes over total, 0–100. */
  percent: number;
  done: boolean;
}

interface RecoveryShard {
  stage?: string;
  index?: { size?: { total_in_bytes?: number; recovered_in_bytes?: number; percent?: string } };
}

/** Each index's progress: bytes recovered over all its shards, done when every shard is. */
export function recoveryProgress(r: Record<string, { shards?: RecoveryShard[] }>): RecoveryProgress[] {
  return Object.entries(r).map(([index, { shards = [] }]) => {
    const total = shards.reduce((n, s) => n + (s.index?.size?.total_in_bytes ?? 0), 0);
    const got = shards.reduce((n, s) => n + (s.index?.size?.recovered_in_bytes ?? 0), 0);
    const done = shards.length > 0 && shards.every((s) => s.stage === "DONE");
    const percent = done ? 100 : total > 0 ? Math.min(100, (got / total) * 100) : 0;
    return { index, percent, done };
  });
}

// --- Snapshot lifecycle policies ---------------------------------------------------------------

/** A policy as `GET _slm/policy` gives it. */
export interface SlmPolicyInfo {
  version?: number;
  modified_date_millis?: number;
  policy: {
    name: string;
    schedule: string;
    repository: string;
    config?: { indices?: string | string[]; include_global_state?: boolean; partial?: boolean; ignore_unavailable?: boolean };
    retention?: { expire_after?: string; min_count?: number; max_count?: number };
  };
  last_success?: { snapshot_name: string; time: number; start_time?: number };
  last_failure?: { snapshot_name: string; time: number; details?: string };
  next_execution_millis?: number;
  in_progress?: { name: string; state: string };
  stats?: { snapshots_taken?: number; snapshots_failed?: number; snapshots_deleted?: number };
}

export interface SlmRow {
  id: string;
  info: SlmPolicyInfo;
  /** The last run failed (its failure is newer than its last success). */
  failing: boolean;
}

export function slmRows(r: Record<string, SlmPolicyInfo>): SlmRow[] {
  return Object.entries(r)
    .map(([id, info]) => ({ id, info, failing: !!info.last_failure && (info.last_failure.time ?? 0) > (info.last_success?.time ?? 0) }))
    .sort((a, b) => a.id.localeCompare(b.id));
}

/** The innermost reason of a failure's `details` (Elasticsearch stores the exception as JSON). */
export function failureReason(details: string | undefined): string {
  if (!details) return "";
  try {
    type Cause = { reason?: string; caused_by?: Cause };
    let c = JSON.parse(details) as Cause;
    while (c.caused_by?.reason) c = c.caused_by;
    return c.reason ?? details;
  } catch {
    return details;
  }
}

// --- OpenSearch snapshot management policies (`_plugins/_sm`) ---------------------------------

/** A cron schedule as `_plugins/_sm` keeps it (Unix cron, five fields, in a time zone). */
export interface SmCron {
  cron: { expression: string; timezone: string };
}

/** A policy as `GET _plugins/_sm/policies` gives it (`sm_policy`). */
export interface SmPolicy {
  name: string;
  description?: string;
  creation?: { schedule: SmCron; time_limit?: string };
  deletion?: { schedule: SmCron; condition: { max_age?: string; min_count?: number; max_count?: number }; time_limit?: string };
  snapshot_config: { repository: string; indices?: string | string[]; include_global_state?: string | boolean; partial?: string | boolean; date_format?: string; timezone?: string; [k: string]: unknown };
  enabled?: boolean;
}

export interface SmDoc {
  _id: string;
  _seq_no: number;
  _primary_term: number;
  sm_policy: SmPolicy;
}

/** One workflow of `_explain` (`creation` or `deletion`). */
export interface SmWorkflow {
  current_state: string;
  trigger?: { time: number | null };
  started?: string[];
  latest_execution?: { status: string; start_time: number; end_time: number | null; info?: { message?: string; cause?: string } };
  retry?: { count: number };
}

export interface SmExplain {
  name: string;
  enabled: boolean;
  creation?: SmWorkflow;
  deletion?: SmWorkflow;
}

export interface SmRow {
  name: string;
  doc: SmDoc;
  explain: SmExplain | null;
}

/** The policies with their `_explain` state, by name. */
export function smRows(list: { policies?: SmDoc[] } | null, explain: { policies?: SmExplain[] } | null): SmRow[] {
  const byName = new Map((explain?.policies ?? []).map((e) => [e.name, e]));
  return (list?.policies ?? []).map((doc) => ({ name: doc.sm_policy.name, doc, explain: byName.get(doc.sm_policy.name) ?? null })).sort((a, b) => a.name.localeCompare(b.name));
}
