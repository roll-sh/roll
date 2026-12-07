import { Waves } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { streams, type StreamInfo } from "@/lib/roll-api";
import { type SearchCluster, searchApi } from "@/lib/search-api";
import { btn, input } from "../ui";
import { errText } from "./relevance-shared";

/**
 * "From a roll stream": links a topic of a roll stream to an index (`POST …/connectors/roll-stream`,
 * docs/search/guides/roll-streams.md). roll checks write on the cluster and read on the stream, and
 * starts the first sync.
 */
export function StreamLink({ cluster, onCreated }: { cluster: SearchCluster; onCreated: () => void }) {
  const [stream, setStream] = useState("");
  const [topic, setTopic] = useState("");
  const [index, setIndex] = useState("");
  const [start, setStart] = useState<"earliest" | "latest">("earliest");
  const [idFrom, setIdFrom] = useState<"offset" | "key">("offset");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The streams this person can read, and the chosen one's topics, offered as they type (the
  // fields still take any name or id: a stream that isn't listed here can still be linked).
  const lists = useId();
  const [known, setKnown] = useState<StreamInfo[]>([]);
  const [topics, setTopics] = useState<string[]>([]);
  useEffect(() => {
    let live = true;
    streams.list().then(
      (all) => live && setKnown(all),
      () => {},
    );
    return () => {
      live = false;
    };
  }, []);
  const chosen = known.find((s) => s.name === stream.trim() || s.id === stream.trim());
  useEffect(() => {
    if (!chosen) return setTopics([]);
    let live = true;
    streams.get(chosen.id).then(
      (d) => live && setTopics(d.topic_list.map((t) => t.name)),
      () => live && setTopics([]),
    );
    return () => {
      live = false;
    };
  }, [chosen?.id]);
  // Elastic's managed connectors write `content-` indices only (roll's API defaults to this one).
  const indexName = index.trim() || (topic.trim() ? `content-${topic.trim().toLowerCase().replace(/[^a-z0-9_-]/g, "-")}` : "");
  const ready = stream.trim() !== "" && topic.trim() !== "" && indexName !== "";

  const link = async () => {
    setBusy(true);
    setError(null);
    try {
      await searchApi.linkStream(cluster.id, { stream: stream.trim(), topic: topic.trim(), index_name: indexName, start, id_from: idFrom });
      onCreated();
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="flex flex-col gap-3 px-5 py-5 text-[13px]"
      onSubmit={(e) => {
        e.preventDefault();
        if (ready && !busy) void link();
      }}
    >
      <p className="text-muted">
        Each record of the topic becomes a document; records that aren&apos;t JSON objects go to <span className="font-mono text-fg">{indexName || "<index>"}-dead-letter</span>.
        It reads while the cluster is awake and never wakes it.
      </p>
      <div className="grid gap-2 sm:grid-cols-3">
        <input value={stream} onChange={(e) => setStream(e.target.value)} placeholder="Stream" aria-label="Stream" list={`${lists}-streams`} autoComplete="off" className={`${input} min-w-0 font-mono`} />
        <input value={topic} onChange={(e) => setTopic(e.target.value)} placeholder="Topic" aria-label="Topic" list={`${lists}-topics`} autoComplete="off" className={`${input} min-w-0 font-mono`} />
        <datalist id={`${lists}-streams`}>
          {known.map((s) => (
            <option key={s.id} value={s.name}>
              {s.id}
            </option>
          ))}
        </datalist>
        <datalist id={`${lists}-topics`}>
          {topics.map((t) => (
            <option key={t} value={t} />
          ))}
        </datalist>
        <input value={index} onChange={(e) => setIndex(e.target.value)} placeholder={indexName || "content-…"} aria-label="Index" className={`${input} min-w-0 font-mono`} />
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <select value={start} onChange={(e) => setStart(e.target.value as "earliest" | "latest")} aria-label="Start from" className={input}>
          <option value="earliest">From the beginning</option>
          <option value="latest">Only new records</option>
        </select>
        <select value={idFrom} onChange={(e) => setIdFrom(e.target.value as "offset" | "key")} aria-label="Document id from" className={input}>
          <option value="offset">A document per record</option>
          <option value="key">A document per key</option>
        </select>
        <button type="submit" disabled={!ready || busy} className={btn}>
          <Waves className="size-3.5" /> {busy ? <span className="shimmer">Linking…</span> : "Link"}
        </button>
      </div>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </form>
  );
}
