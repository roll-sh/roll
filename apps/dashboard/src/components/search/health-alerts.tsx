import { BellRing, Plus, Send, Trash2 } from "lucide-react";
import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatAlertValue, ruleText, type AlertDelivery, type AlertMetric, type AlertRule } from "@/lib/search-alerts";
import { searchApi } from "@/lib/search-api";
import { ago } from "@/lib/time";
import { btn, CopyButton, input, panel, primary, useCopy } from "../ui";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A rule's state: ok, firing, or stopped (its maker may no longer read the cluster). */
export function RuleState({ rule }: { rule: AlertRule }) {
  const firing = rule.state === "firing";
  const stopped = rule.state === "maker_lost";
  return (
    <span title={`${rule.name ? `${rule.name}: ` : ""}${ruleText(rule)}${stopped && rule.reason ? ` (stopped: ${rule.reason})` : ""}`} className={`inline-flex items-center gap-1 text-[11px] ${firing || stopped ? "text-danger" : "text-subtle"}`}>
      <i className={`inline-block size-1.5 rounded-full ${firing ? "bg-danger" : stopped ? "border border-danger" : "bg-line-2"}`} aria-hidden />
      {stopped ? "stopped" : firing ? "firing" : "ok"}
      <span className="sr-only">: {ruleText(rule)}</span>
    </span>
  );
}

/** What a rule can watch, as the form offers it (docs/search/README.md, "Health alerts"). */
const METRICS: { value: AlertMetric; label: string; unit: string; window: boolean }[] = [
  { value: "p99_ms", label: "p99 latency", unit: "ms", window: true },
  { value: "p95_ms", label: "p95 latency", unit: "ms", window: true },
  { value: "error_rate", label: "5xx rate", unit: "% of requests", window: true },
  { value: "throttle_rate", label: "429 rate", unit: "% of requests", window: true },
  { value: "request_rate", label: "Requests", unit: "a second", window: true },
  { value: "month_cost_usd", label: "This month's cost", unit: "USD", window: false },
  { value: "spend_cap_pct", label: "Spend cap used", unit: "%", window: false },
];
const MAX_RULES = 20;

/** A receiver's secret: 32 random characters, shown once to paste into the receiver. */
function newSecret(): string {
  const bytes = new Uint8Array(24);
  crypto.getRandomValues(bytes);
  return btoa(String.fromCharCode(...bytes)).replace(/[+/=]/g, "").slice(0, 32);
}

/**
 * The cluster's health alert rules: each one's state, last value and targets, a test send with what
 * became of its deliveries, Delete, and a rule made here (Elastic Cloud's and Neon's alerts are made
 * in their consoles). A webhook target here; Slack and Discord channels through `roll search
 * alerts create`, which names a roll code chat install.
 */
export function HealthAlerts({ clusterId, rules, onChanged }: { clusterId: string; rules: AlertRule[]; onChanged: () => void }) {
  const [sent, setSent] = useState<Record<string, string>>({});
  const [deliveries, setDeliveries] = useState<Record<string, AlertDelivery[] | string>>({});
  const [adding, setAdding] = useState(false);
  const showDeliveries = async (r: AlertRule) => {
    try {
      const d = await searchApi.alertDeliveries(clusterId, r.id);
      setDeliveries((x) => ({ ...x, [r.id]: d.deliveries.slice(0, 5) }));
    } catch (e) {
      setDeliveries((x) => ({ ...x, [r.id]: message(e) }));
    }
  };
  const test = async (r: AlertRule) => {
    setSent((x) => ({ ...x, [r.id]: "Sending…" }));
    try {
      const q = await searchApi.testAlert(clusterId, r.id);
      setSent((x) => ({ ...x, [r.id]: `Queued ${q.queued.length} test ${q.queued.length === 1 ? "delivery" : "deliveries"}` }));
      // What became of it: the worker sends at once, so read them back a moment later.
      setTimeout(() => void showDeliveries(r), 2500);
    } catch (e) {
      setSent((x) => ({ ...x, [r.id]: message(e) }));
    }
  };
  const remove = async (r: AlertRule) => {
    if (!(await confirmAction(`Delete the rule "${r.name || ruleText(r)}"? Deliveries it still owes are dropped.`))) return;
    try {
      await searchApi.deleteAlert(clusterId, r.id);
    } catch (e) {
      setSent((x) => ({ ...x, [r.id]: message(e) }));
    }
    onChanged();
  };
  return (
    <section className={`${panel} overflow-hidden`} aria-label="Health alerts">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5">
        <p className="inline-flex items-center gap-1.5 text-[12px] text-muted">
          <BellRing size={14} strokeWidth={1.5} aria-hidden />
          Health alerts, checked every minute by roll, also while the cluster sleeps
        </p>
        {!adding && rules.length < MAX_RULES && (
          <button type="button" className={btn} onClick={() => setAdding(true)}>
            <Plus size={14} strokeWidth={1.5} aria-hidden /> New rule
          </button>
        )}
      </div>
      {adding && (
        <NewRule
          clusterId={clusterId}
          onCancel={() => setAdding(false)}
          onMade={() => {
            setAdding(false);
            onChanged();
          }}
        />
      )}
      {rules.length === 0 ? (
        !adding && <p className="px-4 py-4 text-[13px] text-subtle">No rules yet. A rule sends a signed webhook or a chat message when it fires and when it recovers.</p>
      ) : (
        <ul className="divide-y divide-line">
          {rules.map((r) => {
            const d = deliveries[r.id];
            return (
              <li key={r.id} className="flex flex-wrap items-center gap-x-4 gap-y-1 px-4 py-2.5 text-[13px]">
                <RuleState rule={r} />
                <span className="min-w-48 flex-1">
                  <span>{ruleText(r)}</span>
                  {r.name && <span className="ml-2 text-subtle">{r.name}</span>}
                </span>
                <span className="font-mono text-[12px] text-muted tabular-nums" title="The last evaluation's value">
                  {formatAlertValue(r.metric, r.value)}
                </span>
                <span className="hidden text-[12px] text-subtle sm:inline">{r.targets.map((t) => (t.type === "webhook" ? t.url : `${t.type} ${t.channel}`)).join(", ")}</span>
                <button type="button" className={btn} onClick={() => void test(r)} disabled={sent[r.id] === "Sending…"}>
                  <Send size={14} strokeWidth={1.5} aria-hidden />
                  Send test
                </button>
                <button type="button" className={btn} onClick={() => void showDeliveries(r)}>
                  Deliveries
                </button>
                <button type="button" aria-label={`Delete the rule ${r.name || ruleText(r)}`} title="Delete" className="inline-flex size-7 items-center justify-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-danger" onClick={() => void remove(r)}>
                  <Trash2 size={14} strokeWidth={1.5} aria-hidden />
                </button>
                {sent[r.id] && (
                  <span className="w-full text-[12px] text-subtle" role="status">
                    {sent[r.id]}
                  </span>
                )}
                {d !== undefined && (
                  <div className="w-full">
                    {typeof d === "string" ? (
                      <p className="text-[12px] text-danger">{d}</p>
                    ) : d.length === 0 ? (
                      <p className="text-[12px] text-subtle">Nothing sent yet.</p>
                    ) : (
                      <ul className="space-y-0.5 font-mono text-[11.5px]">
                        {d.map((x) => (
                          <li key={x.id} className="flex flex-wrap gap-x-3">
                            <span className={x.status === "failed" ? "text-danger" : x.status === "delivered" ? "text-ok" : "text-muted"}>{x.status}</span>
                            <span className="text-subtle">{x.event.replace("search.alert.", "")}</span>
                            <span className="text-subtle">{ago(x.delivered_at ?? x.created_at, Math.floor(Date.now() / 1000))}</span>
                            {x.last_status != null && <span className="text-subtle">HTTP {x.last_status}</span>}
                            {x.last_error && <span className="min-w-0 truncate text-danger" title={x.last_error}>{x.last_error}</span>}
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function NewRule({ clusterId, onCancel, onMade }: { clusterId: string; onCancel: () => void; onMade: () => void }) {
  const [metric, setMetric] = useState<AlertMetric>("p99_ms");
  const [op, setOp] = useState<">" | ">=" | "<" | "<=">(">");
  const [threshold, setThreshold] = useState("500");
  const [window, setWindow] = useState("5m");
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [secret] = useState(newSecret);
  const { copied, copy } = useCopy();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const m = METRICS.find((x) => x.value === metric)!;
  const value = Number(threshold);
  const ready = threshold.trim() !== "" && Number.isFinite(value) && /^https?:\/\//.test(url.trim()) && (!m.window || /^\d+[mh]$/.test(window.trim()));
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await searchApi.createAlert(clusterId, {
        name: name.trim() || undefined,
        metric,
        op,
        threshold: value,
        window: m.window ? window.trim() : undefined,
        targets: [{ type: "webhook", url: url.trim(), secret }],
      });
      onMade();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="space-y-3 border-b border-line px-4 py-3.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (ready) void save();
      }}
    >
      <div className="flex flex-wrap items-end gap-2 text-[12.5px]">
        <label className="space-y-1">
          <span className="block text-[11px] text-subtle">When</span>
          <select value={metric} onChange={(e) => setMetric(e.target.value as AlertMetric)} className={`${input} h-8`}>
            {METRICS.map((x) => (
              <option key={x.value} value={x.value}>
                {x.label}
              </option>
            ))}
          </select>
        </label>
        <label className="space-y-1">
          <span className="block text-[11px] text-subtle">is</span>
          <select value={op} onChange={(e) => setOp(e.target.value as typeof op)} className={`${input} h-8 font-mono`}>
            {([">", ">=", "<", "<="] as const).map((o) => (
              <option key={o} value={o}>
                {o}
              </option>
            ))}
          </select>
        </label>
        <label className="space-y-1">
          <span className="block text-[11px] text-subtle">{m.unit}</span>
          <input value={threshold} onChange={(e) => setThreshold(e.target.value)} inputMode="decimal" aria-label="Threshold" className={`${input} h-8 w-24 font-mono`} />
        </label>
        {m.window && (
          <label className="space-y-1">
            <span className="block text-[11px] text-subtle">over</span>
            <input value={window} onChange={(e) => setWindow(e.target.value)} aria-label="Window" placeholder="5m" className={`${input} h-8 w-20 font-mono`} />
          </label>
        )}
        <label className="min-w-40 flex-1 space-y-1">
          <span className="block text-[11px] text-subtle">Name (optional)</span>
          <input value={name} onChange={(e) => setName(e.target.value)} className={`${input} h-8 w-full`} />
        </label>
      </div>
      <label className="block space-y-1 text-[12.5px]">
        <span className="block text-[11px] text-subtle">Send a signed webhook to</span>
        <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://hooks.example.com/roll" aria-label="Webhook URL" className={`${input} h-8 w-full font-mono`} />
      </label>
      <p className="text-[12px] text-muted">
        Its signing secret, for the receiver (shown here only): <code className="font-mono text-fg">{secret}</code> <CopyButton id="secret" text={secret} copied={copied} onCopy={copy} />. Slack and Discord channels: <code className="font-mono">roll search alerts create</code>.
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <button type="submit" disabled={!ready || busy} className={primary}>
          {busy ? "Making…" : "Make the rule"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
        {error && <span className="text-[12px] text-danger">{error}</span>}
      </div>
    </form>
  );
}
