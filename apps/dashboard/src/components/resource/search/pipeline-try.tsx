import { useEffect, useId, useMemo, useState } from "react";
import { ChevronDown } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { esJson, indexPath } from "@/lib/search-api";
import { hitsAsDocs, sampleDocs, simulateResults, taggedForSimulate, type Pipeline, type SimDoc } from "@/lib/search-pipelines";
import { Choice, Folded } from "../settings";
import { Button } from "../states";
import { useRecorded, useSearch, why } from "./data";
import { IndexList } from "./index-list";
import { Json } from "./index-made";
import type { Held } from "./indexes";
import { changes, stepName } from "./pipelines";

export const SIMULATE = "/_ingest/pipeline/_simulate";
export type Tried = { of: string; docs: SimDoc[]; at: number };

/** Runs it on documents without storing them. `tried` is kept outside: the steps say what each did. */
export function useTry(pipeline: Pipeline | undefined, begin: string) {
  const { cluster: c } = useSearch();
  const [text, type] = useState(begin);
  const [tried, set] = useState<Tried>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const of = useMemo(() => JSON.stringify([pipeline, text]), [pipeline, text]);
  const run = async () => {
    if (!pipeline || busy) return;
    const given = sampleDocs(text);
    if ("error" in given) return say(given.error.replace(/^The documents aren't JSON: /, "That isn't JSON: "));
    work(true);
    say("");
    try {
      const { body, paths } = taggedForSimulate(pipeline);
      const docs = simulateResults(given.docs, await esJson(c.id, "POST", `${SIMULATE}?verbose=true`, { pipeline: body, docs: given.docs }), paths);
      set((was) => ({ of, docs, at: Math.min(was?.at ?? 0, docs.length - 1) }));
    } catch (e) {
      set(undefined);
      say(why(e));
    }
    work(false);
  };
  return { text, type: (t: string) => (type(t), say("")), tried, pick: (at: number) => set((was) => was && { ...was, at }), busy, wrong, run, /** Something changed since. */ stale: !!tried && tried.of !== of };
}

export function TryIt({ of: t, indexes, empty, bare }: { of: ReturnType<typeof useTry>; indexes: readonly Held[]; /** It has no steps yet. */ empty: boolean; /** Only the fields it begins with are there, with nothing in them. */ bare: boolean }) {
  const doc = t.tried?.docs[t.tried.at];
  const reason = useId();
  return (
    <section className="se-trying" aria-label="Try it">
      <header>
        <h3>Try it on a document</h3>
        {!!indexes.length && <Five indexes={indexes} put={t.type} />}
      </header>
      <textarea className="ls-text" aria-label="The document as JSON" rows={7} spellCheck={false} value={t.text} aria-invalid={!!t.wrong} aria-describedby={t.wrong ? reason : undefined} onChange={(e) => t.type(e.target.value)} />
      <div>
        <Button title="⌘↵" disabled={t.busy || empty} onClick={() => void t.run()}>
          {t.busy ? "Trying it" : "Try it"}
        </Button>
        <p>{empty ? "Add a step first." : bare ? "Fill it in first. Nothing is stored." : "Nothing is stored."}</p>
      </div>
      {t.wrong && (
        <p id={reason} role="alert">
          {t.wrong}
        </p>
      )}
      {t.tried && doc && (
        <div data-stale={t.stale || undefined} aria-live="polite">
          {t.tried.docs.length > 1 && <Choice label="Document" value={String(t.tried.at)} options={t.tried.docs.map((_, i) => [String(i), String(i + 1)] as const)} onChange={(i) => t.pick(Number(i))} />}
          <Becomes key={t.tried.at} of={doc} />
          {t.stale && <p>Something changed since. Try it again to see what it does now.</p>}
        </div>
      )}
    </section>
  );
}

/** Which step it was, by its number where it's one of the pipeline's own. */
const which = (s: SimDoc["steps"][number] | undefined) => (s?.path && /^\d+$/.test(s.path) ? `Step ${Number(s.path) + 1}` : s ? `"${stepName(s.type)}"` : "A step");

function Becomes({ of: d }: { of: SimDoc }) {
  const all = useMemo(() => (d.output && !d.error ? changes(d) : []), [d]);
  const last = d.steps.at(-1);
  if (d.error)
    return (
      <p role="alert">
        <strong>It isn&apos;t stored.</strong>
        {` ${which(last)} failed: ${d.error}`}
      </p>
    );
  if (d.output === null) return <p>{`It isn't stored. ${which(last)} leaves it out.`}</p>;
  const same = all.filter((c) => c.before === c.after);
  const moved = all.filter((c) => c.before !== c.after);
  return (
    <>
      <h3>{moved.length ? "What's stored" : "It's stored as it came"}</h3>
      <dl>
        {moved.map((c) => (
          <div key={c.name} data-how={c.after === undefined ? "gone" : c.before === undefined ? "new" : "changed"}>
            <dt title={c.name}>{c.name}</dt>
            <dd>
              {c.after === undefined ? <i>taken out</i> : <span>{c.after === "" ? <i>empty</i> : c.after}</span>}
              {c.after !== undefined && c.before !== undefined && <small>was {c.before === "" ? "empty" : c.before}</small>}
            </dd>
          </div>
        ))}
        {same.map((c) => (
          <div key={c.name} data-how="same">
            <dt title={c.name}>{c.name}</dt>
            <dd>
              <span>{c.after}</span>
            </dd>
          </div>
        ))}
      </dl>
      <Folded title="As JSON">
        <Json text={JSON.stringify(d.output)} />
      </Folded>
    </>
  );
}

/** Documents of an index, once somebody asks for them. */
function Five({ indexes, put }: { indexes: readonly Held[]; put: (text: string) => void }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const [open, show] = useState(false);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  useEffect(() => say(""), [open]);
  const take = async (h: Held) => {
    work(true);
    say("");
    try {
      const { hits } = await esJson<{ hits: { hits: Parameters<typeof hitsAsDocs>[0] } }>(c.id, "POST", `${indexPath(h.name)}/_search`, { size: 5, query: { match_all: {} } });
      if (!hits.hits.length) say(`There's nothing in ${h.name} yet.`);
      else {
        put(JSON.stringify(hitsAsDocs(hits.hits), null, 2));
        show(false);
      }
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place">
        Take five from an index
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="end" className="ns-pick ns-pick-table">
        <IndexList small indexes={indexes} pick={(h) => !busy && void take(h)}>
          {() => (wrong || busy || recorded) && <p role={wrong ? "alert" : undefined}>{wrong || (busy ? "Reading five" : recorded)}</p>}
        </IndexList>
      </PopoverPopup>
    </Popover>
  );
}
