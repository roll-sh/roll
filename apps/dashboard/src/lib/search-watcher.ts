// The Watcher page's logic (Elasticsearch's alerting, served by roll on the owner node's
// scheduler): watches as `_watcher/_query/watches` lists them, starter watches built from a
// template, and a watch's runs from `.watcher-history-*`.

export interface WatchStatus {
  state?: { active?: boolean; timestamp?: string };
  last_checked?: string;
  last_met_condition?: string;
  execution_state?: string;
  actions?: Record<string, { ack?: { state?: string }; last_execution?: { successful?: boolean; reason?: string } }>;
}

export interface WatchRow {
  _id: string;
  watch: { trigger?: { schedule?: Record<string, unknown> }; input?: Record<string, unknown>; condition?: Record<string, unknown>; actions?: Record<string, unknown>; metadata?: Record<string, unknown> };
  status: WatchStatus;
}

/** The search of a watch's last runs (newest first) in its history. */
export function historyQuery(watchId: string, size = 20): Record<string, unknown> {
  return { size, sort: [{ "trigger_event.triggered_time": "desc" }], query: { term: { watch_id: watchId } } };
}
