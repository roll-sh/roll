import { useEffect, useId, useMemo, useState, type KeyboardEvent, type ReactNode } from "react";
import { Check, ChevronDown, RotateCcw } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { mappingFields } from "@/lib/search-console";
import { buildRequest, offerOf, QUERY_TOKEN, rawFrom, sameTarget, semanticTargets, type Config, type Mode, type Offer, type SemanticTarget } from "@/lib/search-playground";
import { Editor } from "../nosql/editor";
import { useMade, useSearch, why } from "./data";
import { madeOf } from "./made";
import { calledModel, dimsIn, fits, readModels, type Endpoint } from "./models";
import { offersIn } from "./offers";
import { tokensOf } from "./requests";
import "./way.css";

export const WAYS: Record<Mode, string> = { keyword: "By words", semantic: "By meaning", hybrid: "By both", raw: "My own request" };

/** What an index can be searched by, and the models of the cluster, which only admins may list. */
export function useOffer(index: string) {
  const { cluster: c, can } = useSearch();
  const elastic = c.flavor !== "opensearch";
  const asks = elastic && can.manage;
  const made = useMade(c, index);
  const [models, set] = useState<{ all: Endpoint[]; wrong?: string } | undefined>(asks ? undefined : { all: [] });
  useEffect(() => {
    if (!asks) return;
    let here = true;
    readModels(c.id).then(
      (all) => here && set({ all }),
      (e) => here && set({ all: [], wrong: why(e) }),
    );
    return () => {
      here = false;
    };
  }, [c.id, asks]);
  const fields = useMemo(() => (made.value ? mappingFields(JSON.parse(made.value)) : undefined), [made.value]);
  const offer = useMemo(() => fields && offerOf(fields), [fields]);
  const meanings = useMemo(() => {
    if (!made.value || !offer || !models || !elastic) return [];
    const dims = dimsIn(made.value);
    const all = new Map(models.all.filter((e) => e.task_type === "text_embedding").map((e) => [e.inference_id, e]));
    return semanticTargets(offer, [...all.keys()]).filter((t) => t.kind === "semantic" || fits(all.get(t.inferenceId)!, dims.get(t.field)));
  }, [made.value, offer, models, elastic]);
  return { made, fields, offer, meanings, models };
}

/** A search as it's sent. Left out where it's searched by numbers: they're of one question only. */
export function requestOf(cfg: Config, index: string, query: string, size: number) {
  if ((cfg.mode === "semantic" || cfg.mode === "hybrid") && cfg.semantic?.kind === "knn") return;
  const built = buildRequest(cfg, index, { query, size, vectors: {} });
  return built.ok ? built.request : undefined;
}

type How = { cfg: Config; change: (c: Config) => void; index: string; offer: Offer; meanings: SemanticTarget[] };
const byWords = (cfg: Config) => cfg.mode === "keyword" || cfg.mode === "hybrid";
const byMeaning = (cfg: Config) => cfg.mode === "semantic" || cfg.mode === "hybrid";
const called = (t: SemanticTarget) => (t.kind === "semantic" ? t.field : `${t.field}, with ${calledModel(t.inferenceId)}`);

/** Whether somebody chose anything that has a say in the search. */
export function altered(cfg: Config, usual: Config) {
  if (cfg.mode !== usual.mode) return true;
  if (byWords(cfg) && (cfg.fields.length !== usual.fields.length || cfg.fields.some((f) => !usual.fields.includes(f)))) return true;
  if (byMeaning(cfg) && !sameTarget(cfg.semantic, usual.semantic)) return true;
  return cfg.mode === "hybrid" && cfg.fusion !== usual.fusion;
}

const DOES: Record<Mode, string> = {
  keyword: "Documents with the same words",
  semantic: "Documents that mean the same in other words",
  hybrid: "Looks both ways and puts the two lists together",
  raw: "You write the request, as JSON",
};

/** How an index is searched: one control, and what it's made of behind it. */
export function Way({ cfg, change, index, offer, meanings, query, size, name, usual }: How & { query: string; size: number; name: string; /** What it is until somebody changes it. */ usual: Config }) {
  const { cluster: c } = useSearch();
  const modes: Mode[] = c.flavor !== "opensearch" ? ["keyword", "semantic", "hybrid", "raw"] : ["keyword", "raw"];
  const inputs = { query, size, vectors: cfg.semantic?.kind === "knn" ? { [cfg.semantic.inferenceId]: [] } : {} };
  const changed = altered(cfg, usual);
  return (
    <Popover>
      <PopoverTrigger className="ls-pick" data-plain="" title="How it searches">
        {changed ? `${name}, changed` : name}
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="start" className="se-way">
        <div>
          <Some name="How it searches">
            {modes.map((m) => (
              <One
                key={m}
                on={cfg.mode === m}
                name={WAYS[m]}
                says={!meanings.length && (m === "semantic" || m === "hybrid") ? "No field of this index keeps the meaning of a text" : DOES[m]}
                off={!meanings.length && (m === "semantic" || m === "hybrid")}
                press={() => change({ ...cfg, mode: m, raw: m === "raw" && !cfg.raw ? rawFrom(cfg, index, inputs) : cfg.raw })}
              />
            ))}
          </Some>
          {byWords(cfg) && offer.text.length > 1 && (
            <Some name="Where it looks for the words" says="With fewer fields it finds less, and closer to what you mean." many>
              {offer.text.map((f) => (
                <One key={f} many on={cfg.fields.includes(f)} name={f} off={cfg.fields.length === 1 && cfg.fields[0] === f} press={() => change({ ...cfg, fields: offer.text.filter((x) => (x === f ? !cfg.fields.includes(f) : cfg.fields.includes(x))) })} />
              ))}
            </Some>
          )}
          {byMeaning(cfg) && meanings.length > 1 && (
            <Some name="Where it looks for the meaning" says="The fields that keep what a text means.">
              {meanings.map((t) => (
                <One key={called(t)} on={sameTarget(cfg.semantic, t)} name={called(t)} press={() => change({ ...cfg, semantic: t })} />
              ))}
            </Some>
          )}
          {cfg.mode === "hybrid" && meanings.length > 0 && (
            <Some name="How the two lists come together">
              <One on={cfg.fusion === "rrf"} name="By place" says="First comes what stands high in both" press={() => change({ ...cfg, fusion: "rrf" })} />
              <One on={cfg.fusion === "linear"} name="By score" says="The scores are added, and you say which counts more" press={() => change({ ...cfg, fusion: "linear" })} />
            </Some>
          )}
          {cfg.mode === "hybrid" && cfg.fusion === "linear" && (
            <p>
              {(["Words count", "Meaning counts"] as const).map((name, i) => (
                <label key={name}>
                  {name}
                  <input type="number" min={0} step={0.1} className="ls-text" value={cfg.weights[i]} onChange={(e) => change({ ...cfg, weights: (i ? [cfg.weights[0], Math.max(0, +e.target.value || 0)] : [Math.max(0, +e.target.value || 0), cfg.weights[1]]) as [number, number] })} />
                </label>
              ))}
            </p>
          )}
          {changed && (
            <footer>
              <button onClick={() => change({ ...usual, raw: cfg.raw })}>
                <RotateCcw />
                As it was at first
              </button>
            </footer>
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
}

/** Choices of a kind: one of them, or as many as wanted. */
function Some({ name, says, many, children }: { name: string; says?: string; many?: boolean; children: ReactNode }) {
  const id = useId();
  const arrows = (e: KeyboardEvent<HTMLElement>) => {
    const by = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
    if (!by) return;
    e.preventDefault();
    const all = [...e.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled)")];
    all[(all.indexOf(e.target as HTMLElement) + by + all.length) % all.length]?.focus();
  };
  return (
    <section>
      <h3 id={id}>{name}</h3>
      {says && <p>{says}</p>}
      <div role={many ? "group" : "radiogroup"} aria-labelledby={id} onKeyDown={arrows}>
        {children}
      </div>
    </section>
  );
}
/** One of `Some`, a checkbox where several can be on. */
function One({ on, name, says, many, off, press }: { on: boolean; name: string; says?: string; many?: boolean; off?: boolean; press: () => void }) {
  return (
    <button type="button" role={many ? "checkbox" : "radio"} aria-checked={on} disabled={off} onClick={press}>
      <span>
        {name}
        {says && <small>{says}</small>}
      </span>
      {on && <Check />}
    </button>
  );
}

/** What a way needs besides its choices, and what's missing for it. */
export function WayBelow({ cfg, change, index, offer, meanings, models, send }: How & { /** Where models are set up, for whoever may. */ models?: () => void; send: () => void }) {
  return (
    <>
      {cfg.mode === "raw" && (
        <div className="se-own">
          <Own value={cfg.raw} index={index} change={(raw) => change({ ...cfg, raw })} run={send} />
          <p>{`${QUERY_TOKEN} stands for what's typed`}</p>
        </div>
      )}
      {byWords(cfg) && !offer.text.length && <p>No field of this index is searched by words.</p>}
      {byMeaning(cfg) && !meanings.length && (
        <p>
          No field of this index keeps the meaning of a text.{" "}
          {models && (
            <button className="se-again" onClick={models}>
              Set up a model
            </button>
          )}
        </p>
      )}
    </>
  );
}

function Own({ value, index, change, run }: { value: string; index: string; change: (text: string) => void; run: () => void }) {
  const { cluster: c } = useSearch();
  const made = useMade(c, index);
  const fields = useMemo(() => (made.value ? madeOf(made.value).fields : []), [made.value]);
  const parts = useMemo(() => tokensOf(value), [value]);
  return <Editor label="Your request" value={value} change={change} run={run} select={() => {}} lost={null} parts={parts} next={(t, at, asked) => offersIn(t, at, asked, [index], fields)} indents hint={`POST /${index}/_search`} />;
}
