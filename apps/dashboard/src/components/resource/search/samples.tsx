import { useMemo, useState } from "react";
import { ChevronRight, Copy, Ellipsis, SquareTerminal } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { esJson, esRaw, esReason, searchApi, type SearchCluster } from "@/lib/search-api";
import { bulkFailures } from "@/lib/search-import";
import { copyAs } from "@/lib/search-playground";
import { bulkPages, esqlSnippet, pageLimit, presentSamples, samplesFor, SNIPPET_LANGUAGES, type SampleDataset, type SampleId, type SampleQuery } from "@/lib/search-samples";
import { Button } from "../states";
import { CODE } from "./compare-place";
import { useSearch, why } from "./data";
import { whyRefused } from "./file";
import { Far, Peek } from "./file-new";

const SAYS: Record<SampleId, string> = {
  "sample-products": "1,000 made-up products of a shop, with brands, prices, ratings and stock",
  "sample-logs": "2,000 lines of a web server's log from the last day, with trouble at the checkout in the last hour",
  "sample-articles": "240 help articles, found by what they mean and not only by their words. A model reads each, so it takes a little longer",
};
const ASKS: Record<string, string> = {
  esql: "How many requests, and how long they took, for each status code. Written in ES|QL",
  paths: "The busiest pages today, and how many of their requests failed",
  facets: "How many there are in each category, brand and price",
  hybrid: "One question asked by its words and by its meaning, ranked together",
  passages: "The part of each article that answers best",
};
type Job = { id: SampleId; far?: number; wrong?: string };

/** What a sample made goes. What's gone already is fine. */
async function clear(c: SearchCluster, set: SampleDataset) {
  for (const r of set.remove) {
    const { status, body } = await searchApi.request(c.id, r.method, r.path);
    if (status < 400 || status === 404) continue;
    let said: unknown = body;
    try {
      said = JSON.parse(body);
    } catch {
      // The status says enough.
    }
    throw new Error(esReason(said, status));
  }
}

/** Something to try searches on, made by roll in the browser. */
export function Samples({ names, changed, open }: { names: string[]; changed: () => Promise<void>; open: (index: string) => void }) {
  const { cluster: c } = useSearch();
  const has = useMemo(() => presentSamples(names), [names]);
  const [job, set] = useState<Job>();
  const [shown, show] = useState<SampleId>();
  const busy = !!job && !job.wrong;
  const doing = async (s: SampleDataset, act: () => Promise<void>) => {
    set({ id: s.id });
    try {
      await act();
      await changed();
      set(undefined);
    } catch (e) {
      set({ id: s.id, wrong: why(e) });
    }
  };
  const add = (s: SampleDataset) =>
    doing(s, async () => {
      // The log's times are counted from now, so it always begins anew.
      await clear(c, s);
      for (const r of s.setup) await esRaw(c.id, r.method, r.path, r.body);
      let sent = 0;
      for (const p of bulkPages(s, Date.now(), pageLimit(c.max_body_mb))) {
        set({ id: s.id, far: sent / s.docs });
        const failed = bulkFailures((await esRaw(c.id, "POST", "/_bulk", p.body)).value);
        if (failed.length) {
          // Half a sample is of no use.
          await clear(c, s).catch(() => {});
          throw new Error(/inference/.test(failed[0]!.reason) ? "The model that reads them didn't answer, so nothing was added. Try again in a while." : `${formatCount(failed.length)} of them were refused, so nothing was added: ${whyRefused(failed[0]!.reason)}`);
        }
        sent += p.docs;
      }
      await esRaw(c.id, "POST", `/${s.id}/_refresh`);
      show(s.id);
    });
  const anew = async (s: SampleDataset) => {
    if (await confirmAction(`Make ${s.id} anew? Everything in it is deleted, also what was added since, and its ${formatCount(s.docs)} documents are put in again.`, { action: "Make it anew", danger: true })) await add(s);
  };
  const remove = async (s: SampleDataset) => {
    if (await confirmAction(`Delete ${s.id}? Its ${formatCount(s.docs)} documents go with it. You can add it again.`, { action: "Delete", danger: true })) await doing(s, () => clear(c, s));
  };
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>Sample data</h2>
            <p>Made up by roll, to try searches on. Each comes with a few that are ready to run.</p>
          </div>
        </header>
        <ul className="se-samples">
          {samplesFor(c.flavor).map((s) => {
            const mine = job?.id === s.id ? job : undefined;
            const here = has.has(s.id);
            return (
              <li key={s.id}>
                <div>
                  <h3>{s.title}</h3>
                  <p>{SAYS[s.id]}</p>
                </div>
                <div>
                  {here ? (
                    <>
                      <Button disabled={busy} aria-expanded={shown === s.id} data-main={shown !== s.id || undefined} onClick={() => show(shown === s.id ? undefined : s.id)}>
                        {shown === s.id ? "Close" : "Try searches"}
                      </Button>
                      <Menu>
                        <MenuTrigger className="rp-place rp-more" aria-label={`More for ${s.title}`} title="More" disabled={busy}>
                          <Ellipsis />
                        </MenuTrigger>
                        <MenuPopup align="end">
                          <MenuItem onClick={() => open(s.id)}>Open its index</MenuItem>
                          <MenuItem onClick={() => void anew(s)}>Make it anew</MenuItem>
                          <MenuItem variant="destructive" onClick={() => void remove(s)}>
                            Delete
                          </MenuItem>
                        </MenuPopup>
                      </Menu>
                    </>
                  ) : (
                    <Button disabled={busy} onClick={() => void add(s)}>
                      {mine && !mine.wrong ? "Adding it" : "Add"}
                    </Button>
                  )}
                </div>
                {mine && !mine.wrong && <Far part={mine.far} label={s.title} />}
                {mine?.wrong && <p role="alert">{mine.wrong}</p>}
                {here && shown === s.id && !mine && (
                  <ul>
                    {s.queries(c.flavor).map((q) => (
                      <Ready key={q.id} of={q} />
                    ))}
                  </ul>
                )}
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}

function Ready({ of: q }: { of: SampleQuery }) {
  const { cluster: c, can, write } = useSearch();
  const [open, show] = useState(false);
  const [has, set] = useState<{ value?: object; wrong?: string }>();
  const { method, path, body } = q.request;
  const sql = path === "/_query" ? (body as { query: string }).query : undefined;
  const press = () => {
    show(!open);
    if (open || has?.value) return;
    set(undefined);
    esJson<object>(c.id, method, path, body).then(
      (value) => set({ value }),
      (e) => set({ wrong: why(e) }),
    );
  };
  return (
    <li>
      <button aria-expanded={open} onClick={press}>
        <strong>{q.title}</strong>
        <span>{ASKS[q.id] ?? q.about.replace(/\.$/, "")}</span>
        <ChevronRight />
      </button>
      <Menu>
        <MenuTrigger className="rp-place rp-more" aria-label={`More for ${q.title}`} title="More">
          <Ellipsis />
        </MenuTrigger>
        <MenuPopup align="end">
          {can.manage && (
            <MenuItem onClick={() => write(`${method} ${path}\n${JSON.stringify(body, null, 2)}`)}>
              <SquareTerminal />
              Write it in Console
            </MenuItem>
          )}
          {SNIPPET_LANGUAGES.map((l) => (
            <MenuItem key={l} onClick={() => void copyOrSay(sql ? esqlSnippet(l, sql, c.url) : copyAs(l, { method, path, body: JSON.stringify(body) }, { url: c.url, flavor: c.flavor }))}>
              <Copy />
              {`Copy as ${CODE[l]}`}
            </MenuItem>
          ))}
        </MenuPopup>
      </Menu>
      {open && <div aria-busy={!has || undefined}>{has?.wrong ? <p role="alert">{has.wrong}</p> : has?.value ? <Found value={has.value} /> : <p>Searching</p>}</div>}
    </li>
  );
}

type Bucket = { key: unknown; key_as_string?: string; doc_count: number };
type Said = { took?: number; hits?: { total?: { value: number; relation?: string } | number; hits: { _id: string; _source?: Record<string, unknown>; highlight?: Record<string, string[]> }[] }; aggregations?: Record<string, { buckets?: Bucket[] | Record<string, Omit<Bucket, "key">> }>; columns?: { name: string }[]; values?: unknown[][] };
/** What's inside a document, by its whole name. */
function flat(o: Record<string, unknown>, under = ""): [string, unknown][] {
  return Object.entries(o).flatMap(([k, v]) => (v && typeof v === "object" && !Array.isArray(v) ? flat(v as Record<string, unknown>, `${under}${k}.`) : [[under + k, v] as [string, unknown]]));
}
/** What a search answers: rows, or how many there are of each. */
function Found({ value }: { value: Said }) {
  const total = typeof value.hits?.total === "number" ? { value: value.hits.total } : value.hits?.total;
  const took = value.took === undefined ? "" : ` in ${value.took} ms`;
  if (value.columns && value.values) return <Peek columns={value.columns} rows={value.values} />;
  const counts = Object.entries(value.aggregations ?? {});
  if (counts.length)
    return (
      <div className="se-counts">
        {counts.map(([name, { buckets = [] }]) => {
          const all: Bucket[] = Array.isArray(buckets) ? buckets : Object.entries(buckets).map(([key, b]) => ({ key, ...b }));
          const most = Math.max(1, ...all.map((b) => b.doc_count));
          return (
            <dl key={name}>
              {all.map((b) => {
                const part = Object.entries(b).find(([k, v]) => k !== "key" && v && typeof v === "object" && "doc_count" in v) as [string, { doc_count: number }] | undefined;
                return (
                  <div key={String(b.key)}>
                    <i style={{ transform: `scaleX(${b.doc_count / most})` }} />
                    <dt>{b.key_as_string ?? String(b.key)}</dt>
                    <dd>
                      {part && part[1].doc_count > 0 && <small>{`${formatCount(part[1].doc_count)} ${part[0]}`}</small>}
                      {formatCount(b.doc_count)}
                    </dd>
                  </div>
                );
              })}
            </dl>
          );
        })}
      </div>
    );
  const hits = value.hits?.hits ?? [];
  if (!hits.length) return <p>Nothing found.</p>;
  const rows = hits.map((h) => new Map([...flat(h._source ?? {}), ...Object.entries(h.highlight ?? {}).map(([k, v]) => [k, v.join(" … ")] as [string, unknown])]));
  const names = [...new Set(rows.flatMap((r) => [...r.keys()]))];
  return (
    <>
      <p role="status">{`${total?.value === undefined ? hits.length : formatCount(total.value)}${total?.relation === "gte" ? " or more" : ""} found${took}. The first ${hits.length === 1 ? "one" : hits.length}:`}</p>
      <Peek columns={names.map((name) => ({ name }))} rows={rows.map((r) => names.map((n) => r.get(n)))} />
    </>
  );
}
