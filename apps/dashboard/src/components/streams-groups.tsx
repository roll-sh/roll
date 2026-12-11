import { useCallback, useEffect, useState } from "react";
import { streams, type StreamGroup, type StreamGroupDetail } from "@/lib/roll-api";
import { usePollLoop } from "@/lib/use-poll-loop";
import { confirmAction } from "./confirm-dialog";
import { Connecting, input, pressable } from "./ui";

type Run = (key: string, fn: () => Promise<unknown>) => Promise<void>;

const btn =
  "inline-flex items-center gap-1.5 rounded-lg border border-line px-2.5 py-1.5 text-[12px] text-muted transition hover:border-line-2 hover:text-fg disabled:opacity-40";

/**
 * A stream's consumer groups (Confluent Cloud's Consumers): each group's state, members and how
 * far behind it is; one opened shows its committed offset, each partition's end and the lag, and
 * can be reset (to the beginning, the end or a time) or deleted once its consumers have stopped.
 */
export function GroupsPanel({ streamId, topics, busy, run }: { streamId: string; topics: string[]; busy: string | null; run: Run }) {
  const [groups, setGroups] = useState<StreamGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [detail, setDetail] = useState<StreamGroupDetail | null>(null);
  const read = useCallback(async () => {
    try {
      setGroups(await streams.groups(streamId));
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [streamId]);
  usePollLoop(read, 5000);
  const readOne = useCallback(async () => {
    if (!open) return setDetail(null);
    setDetail(await streams.group(streamId, open).catch(() => null));
  }, [streamId, open]);
  useEffect(() => void readOne(), [readOne, groups]);

  const active = (g: StreamGroup) => g.members > 0 || g.http_consumers > 0;
  const g = groups?.find((x) => x.group_id === open) ?? null;
  return (
    <section className="mt-4 rounded-2xl border border-line bg-panel">
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">Consumer groups</h2>
        <span className="font-mono text-[11px] text-subtle">{groups ? `${groups.length}` : " "}</span>
      </div>
      {error && !groups ? (
        <p role="alert" className="px-5 py-4 text-[12px] text-danger">
          Couldn&apos;t read its groups: {error}
        </p>
      ) : !groups ? (
        <div className="px-5 py-4">
          <Connecting shape="lines" rows={2} label="Reading its groups…" />
        </div>
      ) : groups.length === 0 ? (
        <p className="px-5 py-4 text-[12px] text-subtle">No consumer groups yet. A Kafka client with a group id, or the HTTP API&apos;s group reads, shows here with how far behind it is.</p>
      ) : (
        <table className="w-full text-left text-[12px]">
          <thead className="text-muted">
            <tr>
              <th className="border-b border-line px-5 py-2 font-medium">Group</th>
              <th className="border-b border-line px-2 py-2 font-medium">State</th>
              <th className="border-b border-line px-2 py-2 text-right font-medium">Consumers</th>
              <th className="border-b border-line px-5 py-2 text-right font-medium">Lag</th>
            </tr>
          </thead>
          <tbody>
            {groups.map((x) => (
              <tr key={x.group_id} {...pressable(() => setOpen(open === x.group_id ? null : x.group_id))} aria-expanded={open === x.group_id} className={`cursor-pointer border-b border-line last:border-0 hover:bg-fg/[0.03] ${open === x.group_id ? "bg-fg/[0.04]" : ""}`}>
                <td className="px-5 py-2 font-mono">{x.group_id}</td>
                <td className="px-2 py-2 text-muted">{x.protocol_type === "http" ? "HTTP" : x.state}</td>
                <td className="px-2 py-2 text-right font-mono text-muted tabular-nums">{x.members + x.http_consumers}</td>
                <td className={`px-5 py-2 text-right font-mono tabular-nums ${x.lag > 0 ? "text-fg" : "text-subtle"}`}>{x.lag.toLocaleString()}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {g && (
        <GroupDetail key={g.group_id} streamId={streamId} group={g} detail={detail} topics={topics} active={active(g)} busy={busy} run={async (k, fn) => (await run(k, fn), void read(), void readOne())} onGone={() => setOpen(null)} />
      )}
    </section>
  );
}

function GroupDetail({ streamId, group: g, detail, topics, active, busy, run, onGone }: { streamId: string; group: StreamGroup; detail: StreamGroupDetail | null; topics: string[]; active: boolean; busy: string | null; run: Run; onGone: () => void }) {
  const committed = [...new Set(detail?.offsets.map((o) => o.topic) ?? [])];
  const [topic, setTopic] = useState(committed[0] ?? topics[0] ?? "");
  const [to, setTo] = useState<"earliest" | "latest" | "time">("latest");
  const [at, setAt] = useState("");
  const target = to === "time" ? (at ? `timestamp:${new Date(at).getTime()}` : "") : to;
  const toWords = to === "earliest" ? "the beginning" : to === "latest" ? "the end (skipping what's unread)" : at ? new Date(at).toLocaleString() : "";
  return (
    <div className="space-y-3 border-t border-line px-5 py-4">
      {detail && detail.offsets.length > 0 ? (
        <table className="w-full text-left font-mono text-[11px]">
          <thead className="text-muted">
            <tr>
              <th className="py-1 font-medium">topic · partition</th>
              <th className="py-1 text-right font-medium">committed</th>
              <th className="py-1 text-right font-medium">end</th>
              <th className="py-1 text-right font-medium">lag</th>
            </tr>
          </thead>
          <tbody>
            {detail.offsets.map((o) => (
              <tr key={`${o.topic}:${o.partition}`} className="border-t border-line">
                <td className="py-1">
                  {o.topic} · {o.partition}
                </td>
                <td className="py-1 text-right tabular-nums">{o.committed_offset.toLocaleString()}</td>
                <td className="py-1 text-right text-muted tabular-nums">{o.high_watermark?.toLocaleString() ?? "—"}</td>
                <td className={`py-1 text-right tabular-nums ${o.lag ? "text-fg" : "text-subtle"}`}>{o.lag?.toLocaleString() ?? "—"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        detail ? <p className="text-[12px] text-subtle">It hasn&apos;t committed an offset yet.</p> : <Connecting shape="lines" rows={2} label="Reading its offsets…" />
      )}
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-[12px] text-subtle">Reset</span>
        <select value={topic} onChange={(e) => setTopic(e.target.value)} aria-label="Topic to reset" className={`${input} h-7 !w-auto py-0 font-mono text-[12px]`}>
          {topics.map((t) => (
            <option key={t} value={t}>
              {t}
            </option>
          ))}
        </select>
        <select value={to} onChange={(e) => setTo(e.target.value as typeof to)} aria-label="Reset to" className={`${input} h-7 !w-auto py-0 text-[12px]`}>
          <option value="earliest">to the beginning</option>
          <option value="latest">to the end</option>
          <option value="time">to a time…</option>
        </select>
        {to === "time" && <input type="datetime-local" value={at} onChange={(e) => setAt(e.target.value)} aria-label="Reset to the time" className={`${input} h-7 !w-auto py-0 text-[12px]`} />}
        <button
          type="button"
          className={btn}
          disabled={busy !== null || active || !topic || !target}
          title={active ? "Stop its consumers first: a group with consumers can't be reset" : undefined}
          onClick={async () => {
            if (await confirmAction(`Reset ${g.group_id} on ${topic} to ${toWords}? Its consumers start from there when they come back.`, { action: "Reset", danger: to === "latest" }))
              void run(`reset:${g.group_id}`, () => streams.resetGroup(streamId, g.group_id, topic, target));
          }}
        >
          Reset
        </button>
        <button
          type="button"
          className={`${btn} ml-auto hover:text-danger`}
          disabled={busy !== null || active}
          title={active ? "Stop its consumers first" : undefined}
          onClick={async () => {
            if (await confirmAction(`Delete the group ${g.group_id}? Its committed offsets go with it: a consumer joining it later starts as a new group.`, { action: "Delete" }))
              void run(`delete-group:${g.group_id}`, async () => {
                await streams.deleteGroup(streamId, g.group_id);
                onGone();
              });
          }}
        >
          Delete group
        </button>
      </div>
      {active && <p className="text-[11.5px] text-subtle">It has consumers now: stop them to reset or delete it.</p>}
    </div>
  );
}
