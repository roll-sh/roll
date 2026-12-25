import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson, type SearchCluster } from "@/lib/search-api";
import { retentionOf, retentionPolicy, retentionPolicyId, streamPolicy } from "@/lib/search-ism";
import { Pick } from "../settings";
import { useSearch, why } from "./data";
import { useOnce } from "./once";
import { inEffect, inWords, keptOf, lengthOf, type Lifecycle, type Limits } from "./stream-kept";

type Stream = { ilm_policy?: string; next_generation_managed_by?: string };
type Lifecycles = { data_streams: { lifecycle?: Lifecycle }[]; global_retention?: { max_retention?: string; default_retention?: string } };
/** Its own setting and the cluster's, or whose policy decides. `seq` and `term` name the version of roll's own policy on OpenSearch. */
type Kept = { lifecycle: Lifecycle; limits: Limits; policy?: string; seq?: number; term?: number };

/** Also what a copy that comes back leaves behind. */
export async function readKept(c: SearchCluster, name: string): Promise<Kept> {
  const at = encodeURIComponent(name);
  if (c.flavor !== "opensearch") {
    const [streams, lives] = await Promise.all([esJson<{ data_streams: Stream[] }>(c.id, "GET", `/_data_stream/${at}`), esJson<Lifecycles>(c.id, "GET", `/_data_stream/${at}/_lifecycle`)]);
    const [s] = streams.data_streams;
    const all = lives.global_retention;
    return {
      lifecycle: lives.data_streams[0]?.lifecycle,
      // The engine's own streams don't follow what's set for all.
      limits: name.startsWith(".") ? {} : { longest: all?.max_retention, usual: all?.default_retention },
      policy: s?.next_generation_managed_by === "Index Lifecycle Management" ? s.ilm_policy : undefined,
    };
  }
  const policy = streamPolicy(await esJson(c.id, "GET", `/_plugins/_ism/explain/${at}`));
  if (!policy || policy !== retentionPolicyId(name)) return { lifecycle: {}, limits: {}, policy: policy ?? undefined };
  const p = await esJson<{ _seq_no?: number; _primary_term?: number }>(c.id, "GET", `/_plugins/_ism/policies/${encodeURIComponent(policy)}`);
  return { lifecycle: { data_retention: retentionOf(p) ?? "" }, limits: {}, seq: p._seq_no, term: p._primary_term };
}

/** Elasticsearch keeps it with the stream. OpenSearch has nothing of the kind, so roll keeps a policy for it there. */
async function write(c: SearchCluster, name: string, was: Kept, length: string) {
  const at = encodeURIComponent(name);
  if (c.flavor !== "opensearch") return void (await esJson(c.id, "PUT", `/_data_stream/${at}/_lifecycle`, length ? { data_retention: length } : {}));
  const id = retentionPolicyId(name);
  const path = `/_plugins/_ism/policies/${encodeURIComponent(id)}`;
  if (!length) {
    await esJson(c.id, "POST", `/_plugins/_ism/remove/${at}`);
    return void (await esJson(c.id, "DELETE", path));
  }
  const old = was.seq !== undefined && was.term !== undefined;
  await esJson(c.id, "PUT", old ? `${path}?if_seq_no=${was.seq}&if_primary_term=${was.term}` : path, retentionPolicy(name, length));
  await esJson(c.id, "POST", `/_plugins/_ism/${old ? "change_policy" : "add"}/${at}`, { policy_id: id });
}

/** How long what's written to a data stream is kept. Read when somebody opens it: the server writes that down. */
export function StreamKeeps({ name }: { name: string }) {
  const { cluster: c } = useSearch();
  const [kept, set, coming] = useOnce(`${c.id} ${name}`, () => readKept(c, name));
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  if (!kept) return coming;
  if (kept.policy)
    return (
      <p className="ns-comment">
        The policy <code>{kept.policy}</code> decides it.
      </p>
    );
  const { value, lasts, options, says } = keptOf(kept.lifecycle, kept.limits);
  const pick = async (to: string) => {
    if (to === value) return;
    const then = inEffect(to, kept.limits);
    if (lengthOf(then) < lengthOf(lasts) && !(await confirmAction(`Keep ${name} for ${inWords(then)}? Documents older than that are deleted, and more as they get that old.`, { action: "Keep it shorter", danger: true }))) return;
    work(true);
    say("");
    try {
      await write(c, name, kept, to);
      set(await readKept(c, name));
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  return (
    <div className="se-stream" aria-busy={busy}>
      <Pick label="How long it's kept" value={busy ? "…" : value} options={busy ? [["…", "Changing it"]] : options} onChange={(v) => void pick(v)} />
      {says && !busy && <small>{says}</small>}
      {wrong && <p role="alert">{wrong}</p>}
    </div>
  );
}
