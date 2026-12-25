import { useMemo } from "react";
import { ArrowUpRight } from "lucide-react";
import type { NosqlSchema } from "@/lib/nosql-api";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Folded } from "../settings";
import { lasted } from "../trace";
import { CopyButton } from "../copy";
import { madeBy, partitionOf, replication, short, type Table } from "./tables";

const PART: Record<string, string> = { partition_key: "Partition key", static: "Same for the whole partition" };

/** What a table is made of and what it takes: columns, indexes, how it's kept. None of its rows. */
export function TableMade({ table: t, schema, open }: { table: Table; schema: NosqlSchema; open: (full: string) => void }) {
  const { can } = useOpenCard();
  const cql = useMemo(() => madeBy(schema.describe, t.keyspace.name, t.name), [schema, t]);
  const views = t.keyspace.views.filter((v) => v.base_table === t.name);
  const s = t.stats;
  const o = t.options;
  const facts: [string, string | undefined, string?][] = [
    ["Stored", formatBytes(t.bytes)],
    ["Partitions", s && (s.partitions > 1 ? `About ${formatCount(s.partitions)}` : formatCount(s.partitions)), `One partition is one ${partitionOf(t)}: everything stored under it`],
    ["Each partition", s && s.partitions > 0 ? `About ${formatBytes(t.bytes / s.partitions)}` : undefined],
    ["Reads", s && formatCount(s.reads), "Since it last woke"],
    ["Writes", s && formatCount(s.writes), "Since it last woke"],
    ["Rows expire", o.default_time_to_live ? `After ${lasted(o.default_time_to_live)}` : "Never"],
  ];
  const deep: [string, string | undefined, string?][] = [
    ["Files", s && formatCount(s.sstable_count), "SSTables. Fewer are faster to read; Tidy up in Settings joins them"],
    ["In memory", s && formatBytes(s.memtable_bytes)],
    ["Deletions kept", s && formatCount(s.tombstones), "Tombstones: a read goes past each of them"],
    ["Forgotten after", lasted(o.gc_grace_seconds), "gc_grace_seconds"],
    ["Compaction", short(o.compaction.class), Object.entries(o.compaction).map((e) => e.join(": ")).join("\n")],
    ["Compression", short(o.compression.sstable_compression ?? o.compression.class) || "None"],
    ["Replication", replication(t.keyspace)],
    ["Durable writes", t.keyspace.durable_writes ? "On" : "Off"],
    ["Tablets", t.keyspace.tablets === null ? undefined : t.keyspace.tablets ? "On" : "Off"],
  ];
  const line = ([name, value, title]: [string, string | undefined, string?]) =>
    value && (
      <div key={name} title={title}>
        <dt>{name}</dt>
        <dd>{value}</dd>
      </div>
    );
  return (
    <div className="ns-made">
      <div>
        {o.comment && <p className="ns-comment">{o.comment}</p>}
        <table>
          <thead>
            <tr>
              <th scope="col">Column</th>
              <th scope="col">Type</th>
              <th scope="col">
                <span className="sr-only">Its part in the key</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {[...t.columns].sort((a, b) => place(a.kind) - place(b.kind) || (a.kind === b.kind && a.position - b.position) || 0).map((c) => (
              <tr key={c.name}>
                <td>{c.name}</td>
                <td>
                  <code>{c.type}</code>
                </td>
                <td>{c.kind === "clustering" ? `Sorted by, ${c.clustering_order?.toLowerCase() === "desc" ? "highest first" : "lowest first"}` : PART[c.kind]}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {t.view && (
          <section>
            <h3>Made from</h3>
            <p>
              <button className="ns-follow" onClick={() => open(`${t.keyspace.name}.${t.view!.base_table}`)}>
                {t.view.base_table}
                <ArrowUpRight />
              </button>
              <code>{t.view.where_clause}</code>
            </p>
          </section>
        )}
        {t.indexes.length > 0 && (
          <section>
            <h3>Indexes</h3>
            {t.indexes.map((i) => (
              <p key={i.name} title={Object.entries(i.options).map((e) => e.join(": ")).join("\n")}>
                <span>{i.name}</span>
                <code>{i.options.target ?? ""}</code>
                {i.kind === "CUSTOM" && <small>{short(i.options.class_name) || "Custom"}</small>}
              </p>
            ))}
          </section>
        )}
        {views.length > 0 && (
          <section>
            <h3>Views of it</h3>
            {views.map((v) => (
              <p key={v.name}>
                <button className="ns-follow" onClick={() => open(`${t.keyspace.name}.${v.name}`)}>
                  {v.name}
                  <ArrowUpRight />
                </button>
                <code>by {v.partition_key.join(", ")}</code>
              </p>
            ))}
          </section>
        )}
      </div>
      <aside>
        <dl>{facts.map(line)}</dl>
        <Folded title="How it's kept">
          <dl>{deep.map(line)}</dl>
        </Folded>
        {cql && (
          <Folded title="The CQL that makes it">
            <div className="ns-code">
              <pre>{cql}</pre>
              <div>
                <CopyButton text={cql} label="Copy" />
              </div>
            </div>
          </Folded>
        )}
        {!can.contents && (
          <p className="ns-why">
            Its rows are for people who may open what&apos;s stored. <AskAdmins />
          </p>
        )}
      </aside>
    </div>
  );
}
const place = (kind: string) => ["partition_key", "clustering", "static"].indexOf(kind) >>> 0;
