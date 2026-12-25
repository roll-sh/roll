import { useCallback, useEffect, useMemo, useState } from "react";
import { ChevronRight, Plus } from "lucide-react";
import { forgetDrafts, useDraft } from "@/lib/drafts";
import { esJson, searchApi } from "@/lib/search-api";
import { pipelineFromJson, PROCESSOR_FORMS, type Pipeline } from "@/lib/search-pipelines";
import { usePageAddress } from "../address";
import { Button, Lost, Say } from "../states";
import { useSearch, why } from "./data";
import { gathered, inOrder, type Held } from "./indexes";
import { draftOf, OnePipeline, type Fresh } from "./pipeline-one";
import { callers, copyOf, inBrief, inShort, managed, STARTS, steps, usersOf, type Raw, type User } from "./pipelines";
import "../nosql/tables.css";
import "./models.css";
import "./tools.css";
import "./pipelines.css";

type Read = { all: Record<string, Raw>; users: ReadonlyMap<string, readonly User[]>; indexes: Held[] };
const SETTINGS = "/*/_settings/index.default_pipeline,index.final_pipeline?expand_wildcards=open,hidden";

/** What changes documents before they're stored: each pipeline, and one of them with its steps. */
export default function Pipelines() {
  const { cluster: c } = useSearch();
  const { asked, go } = usePageAddress();
  const [here, set] = useState<Read>();
  const [types, know] = useState<readonly string[]>([]);
  const [wrong, say] = useState("");
  const [last, keep] = useState<{ id: string; doc: string }>();
  const [fresh, start] = useDraft<Fresh | undefined>(draftOf(c.id), () => undefined);
  const read = useCallback(async () => {
    const [all, settings, indexes] = await Promise.all([esJson<Record<string, Raw>>(c.id, "GET", "/_ingest/pipeline"), esJson<Parameters<typeof usersOf>[0]>(c.id, "GET", SETTINGS), searchApi.indices(c.id)]);
    const held = inOrder(gathered(indexes), "size");
    set({ all, users: usersOf(settings, held), indexes: held.filter((h) => !h.system && !h.closed) });
  }, [c.id]);
  const again = useCallback(() => {
    say("");
    read().catch((e) => say(why(e)));
  }, [read]);
  useEffect(() => {
    again();
    // What this engine has. One that doesn't say has those there's a form for.
    esJson<{ nodes?: Record<string, { ingest?: { processors?: { type: string }[] } }> }>(c.id, "GET", "/_nodes/ingest?filter_path=nodes.*.ingest.processors").then(
      (r) => know([...new Set(Object.values(r.nodes ?? {}).flatMap((n) => n.ingest?.processors?.map((p) => p.type) ?? []))]),
      () => know(Object.keys(PROCESSOR_FORMS)),
    );
  }, [again, c.id]);

  const forget = () => {
    forgetDrafts(draftOf(c.id));
    start(undefined);
  };
  if (!here) return wrong ? <Say title="Couldn't read the pipelines" action={<Button onClick={again}>Try again</Button>}>{wrong}</Say> : null;
  const id = asked.pipeline;
  const shared = {
    types: types.length ? types : Object.keys(PROCESSOR_FORMS),
    indexes: here.indexes,
    users: here.users,
    again: read,
    copy: (pipeline: Pipeline, name: string) => {
      forget();
      start({ name, pipeline: copyOf(pipeline) });
      go({ pipeline: null, make: "pipeline" });
    },
  };
  if (id && here.all[id]) return <OnePipeline key={id} {...shared} id={id} raw={here.all[id]} doc={last?.id === id ? last.doc : undefined} callers={callers(id, here.all)} saved={() => {}} gone={() => go({ pipeline: null })} />;
  if (asked.make && fresh)
    return (
      <OnePipeline
        key="new"
        {...shared}
        fresh={fresh}
        callers={[]}
        saved={(name, doc) => {
          keep({ id: name, doc });
          forget();
          go({ make: null, pipeline: name }, true);
        }}
        gone={() => {
          forget();
          go({ make: null });
        }}
      />
    );
  if (asked.make) return <Begin start={start} />;
  return (
    <>
      {id && <Lost clear={() => go({ pipeline: null }, true)}>{`There's no pipeline called ${id} here.`}</Lost>}
      <List {...here} half={!!fresh} open={(pipeline) => go({ pipeline })} make={() => go({ make: "pipeline" })} />
    </>
  );
}

function List({ all, users, half, open, make }: Read & { /** A new one was begun and isn't saved. */ half: boolean; open: (id: string) => void; make: () => void }) {
  const [others, show] = useState(false);
  const [term, find] = useState("");
  const ids = useMemo(() => Object.keys(all).sort((a, b) => a.localeCompare(b)), [all]);
  const own = ids.filter((id) => !managed(all[id]!));
  const has = term.trim().toLowerCase();
  const drawn = (others ? ids : own).filter((id) => !has || `${id} ${inShort(all[id]!)}`.toLowerCase().includes(has));
  return (
    <div className="ns-rowsof">
      <div className="se-models se-pipes">
        <div>
          <header>
            <p>A pipeline changes documents before they&apos;re stored: it takes a line of a log apart, gives a field another name, or leaves something out.</p>
            <Button data-main onClick={make}>
              <Plus />
              {half ? "Go on with the new one" : "New pipeline"}
            </Button>
          </header>
          {(others ? ids : own).length > 12 && <input className="ls-text" data-words="" aria-label="Find a pipeline" placeholder="Find a pipeline" value={term} onChange={(e) => find(e.target.value)} />}
          {drawn.length ? (
            <ul>
              {drawn.map((id) => {
                const p = all[id]!;
                const by = (users.get(id) ?? []).map((u) => u.of.name);
                const inside = callers(id, all);
                return (
                  <li key={id}>
                    <button onClick={() => open(id)}>
                      <span>
                        <strong title={id}>{id}</strong>
                        <small title={inShort(p)}>{inBrief(p)}</small>
                      </span>
                      <span title={(by.length ? by : inside).join(", ")}>{by.length ? `For ${by[0]}${by.length > 1 ? ` and ${by.length - 1} more` : ""}` : inside.length ? `Part of ${inside[0]}${inside.length > 1 ? ` and ${inside.length - 1} more` : ""}` : managed(p) ? "The engine's own" : "No index runs it"}</span>
                      <span>{steps(p.processors?.length ?? 0)}</span>
                      <ChevronRight />
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : (
            <p>{has ? "No pipeline has that name." : "None of your own yet."}</p>
          )}
          {ids.length > own.length && (
            <button className="ns-follow" onClick={() => show(!others)}>
              {others ? "Only your own" : `Also the engine's own ${ids.length - own.length}`}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

const json = (v: unknown) => JSON.stringify(v, null, 2);
/** What a new one should do. Each begins with a document it can be tried on. */
function Begin({ start }: { start: (f: Fresh) => void }) {
  return (
    <div className="se-tools se-begins">
      <section>
        <h2>What should it do?</h2>
        {STARTS.map((s) => (
          <button key={s.name} onClick={() => start({ name: s.as, pipeline: pipelineFromJson({ processors: s.processors }), doc: json(s.doc) })}>
            <strong>{s.name}</strong>
            <span>{s.says}</span>
            <ChevronRight />
          </button>
        ))}
        <button onClick={() => start({ name: "", pipeline: pipelineFromJson({ processors: [] }) })}>
          <strong>Something else</strong>
          <span>Put its steps together yourself</span>
          <ChevronRight />
        </button>
      </section>
    </div>
  );
}
