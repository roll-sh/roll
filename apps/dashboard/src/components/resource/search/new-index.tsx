import { useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react";
import { Plus, X } from "lucide-react";
import { esRaw, indexPath, searchApi } from "@/lib/search-api";
import { NEW_FIELD_TYPES, newIndexBody, newIndexProblem, type NewField, type NewFieldType } from "@/lib/search-docs";
import { indexNameProblem } from "@/lib/search-import";
import { CopyButton } from "../copy";
import { Choice, Folded, Pick } from "../settings";
import { Button } from "../states";
import { useSearch, why } from "./data";
import { Json } from "./index-made";
import { calledModel, E5, useModels } from "./models";

const TYPES: Record<NewFieldType, string> = {
  text: "Words to search",
  keyword: "Exact text",
  long: "Whole number",
  double: "Number",
  boolean: "Yes or no",
  date: "Date",
  ip: "IP address",
  geo_point: "Place on a map",
  semantic_text: "Searched by meaning",
  dense_vector: "Vector",
};
const LANGUAGES = [["standard", "Any language"], ["english", "English"], ["german", "German"], ["french", "French"], ["spanish", "Spanish"], ["italian", "Italian"], ["portuguese", "Portuguese"], ["dutch", "Dutch"], ["simple", "Letters only"], ["whitespace", "Split at spaces"]] as const;
const NEAR = [["cosine", "By angle"], ["dot_product", "Dot product"], ["l2_norm", "By distance"]] as const;
type Start = "any" | "fields" | "app";
type Row = NewField & { id: number };

/** An index somebody makes before anything is written to it. */
export function NewIndex({ taken, made }: { taken: readonly string[]; made: (name: string) => Promise<void> }) {
  const { cluster: c, can } = useSearch();
  const opensearch = c.flavor === "opensearch";
  const [name, type] = useState("");
  const [start, choose] = useState<Start>("any");
  const [rows, set] = useState<Row[]>([{ id: 0, name: "", type: "text", keyword: true }]);
  const [strict, refuse] = useState<"true" | "strict">("true");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [asks, ready] = useState<{ index: string; application: string }>();
  const field = useRef<HTMLInputElement>(null);
  const next = useRef(1);
  const said = useId();
  useEffect(() => field.current?.focus(), []);
  // Only admins may ask which models there are. Others have roll's own.
  const endpoints = useModels(c.id, start === "fields" && rows.some((r) => r.type === "semantic_text"), can.manage && can.contents);
  const fields = useMemo(() => (start === "fields" ? rows.map(({ id: _, ...r }) => (r.type === "semantic_text" && !r.inferenceId ? { ...r, inferenceId: endpoints?.[0] } : r)) : []), [rows, start, endpoints]);
  const body = useMemo(() => newIndexBody(fields, start === "fields" ? strict : "true", opensearch), [fields, start, strict, opensearch]);
  const change = (id: number, patch: Partial<NewField>) => (say(""), set((all) => all.map((r) => (r.id === id ? { ...r, ...patch } : r))));
  const types = NEW_FIELD_TYPES.filter((t) => t !== "semantic_text" || !opensearch);

  const send = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const n = name.trim();
    const not = (n ? indexNameProblem(n) : "It needs a name.") ?? (taken.includes(n) ? `There's already something called ${n}.` : null) ?? (start === "app" && taken.includes(`${n}-search`) ? `It also makes ${n}-search, and there's already something called that.` : null);
    if (not) return field.current?.focus(), say(not);
    const off = newIndexProblem(fields, opensearch);
    if (off) return say(off);
    work(true);
    say("");
    try {
      if (start === "app") ready(await searchApi.createPresetIndex(c.id, n, "app"));
      else {
        await esRaw(c.id, "PUT", indexPath(n), body);
        await made(n);
      }
    } catch (e) {
      say(why(e));
    }
    work(false);
  };

  if (asks) {
    const request = `POST /_application/search_application/${asks.application}/_search\n{ "params": { "q": "linen shirt" } }`;
    return (
      <div className="se-new">
        <h2>{asks.index} is ready</h2>
        <p>Write any JSON to it. Your app asks for what people type like this:</p>
        <div className="ns-code">
          <pre>{request}</pre>
          <div>
            <CopyButton text={request} label="Copy" />
          </div>
        </div>
        <Button data-main onClick={() => void made(asks.index)}>
          Open it
        </Button>
      </div>
    );
  }
  return (
    <form className="se-new" onSubmit={send}>
      <label>
        Name
        <input ref={field} className="ls-text" placeholder="products" spellCheck={false} autoCapitalize="off" autoComplete="off" value={name} aria-invalid={!!wrong} aria-describedby={wrong ? said : undefined} onChange={(e) => (type(e.target.value), say(""))} />
      </label>
      <div>
        <span>Its fields</span>
        <Choice<Start> label="Its fields" value={start} onChange={(v) => (choose(v), say(""))} options={[["any", "From what's written"], ["fields", "Set them now"], ...(opensearch ? [] : [["app", "For an app's search box"] as const])]} />
      </div>
      {start === "any" && <p>Write any JSON to it. Each field gets its type from the first document that has it, and new ones are added as they come.</p>}
      {start === "app" && <p>Write any JSON to it, and people find it while they&apos;re still typing and with typing mistakes. What matched is marked, and results can be narrowed by any field.</p>}
      {start === "fields" && (
        <>
          <ul>
            {rows.map((r) => (
              <li key={r.id}>
                <input className="ls-text" aria-label="Field" placeholder={r.id ? "price" : "title"} spellCheck={false} autoCapitalize="off" value={r.name} onChange={(e) => change(r.id, { name: e.target.value })} />
                <Pick
                  label="Its type"
                  value={r.type}
                  options={types.map((t) => [t, TYPES[t]] as const)}
                  onChange={(t) => change(r.id, { type: t, ...(t === "dense_vector" && { dims: r.dims ?? 384, similarity: r.similarity ?? "cosine" }), ...(t === "text" && { keyword: true }) })}
                />
                <button type="button" className="ls-remove" aria-label={`Remove ${r.name || "this field"}`} title="Remove" disabled={rows.length === 1} onClick={() => set((all) => all.filter((o) => o.id !== r.id))}>
                  <X />
                </button>
                {r.type === "text" && (
                  <div>
                    <Pick plain label="Its language" value={r.analyzer ?? "standard"} options={LANGUAGES} onChange={(analyzer) => change(r.id, { analyzer })} />
                    <label>
                      <input type="checkbox" checked={!!r.keyword} onChange={(e) => change(r.id, { keyword: e.target.checked })} />
                      Can be put in order
                    </label>
                  </div>
                )}
                {r.type === "dense_vector" && (
                  <div>
                    <label>
                      <input className="ls-text" type="number" min={1} aria-label="Dimensions" value={r.dims ?? ""} onChange={(e) => change(r.id, { dims: e.target.value === "" ? undefined : Number(e.target.value) })} />
                      dimensions
                    </label>
                    <Pick plain label="What's near" value={r.similarity ?? "cosine"} options={NEAR} onChange={(similarity) => change(r.id, { similarity })} />
                  </div>
                )}
                {r.type === "semantic_text" && (
                  <div>
                    {!endpoints ? <span>Looking for models</span> : endpoints.length > 1 ? <Pick plain label="Its model" value={r.inferenceId ?? endpoints[0]} options={endpoints.map((id) => [id, `By ${calledModel(id)}`] as const)} onChange={(inferenceId) => change(r.id, { inferenceId })} /> : <span>{`Its meaning is worked out by ${endpoints[0] === E5.id ? "a model roll runs, in about a hundred languages" : endpoints[0]}.`}</span>}
                  </div>
                )}
              </li>
            ))}
          </ul>
          <button type="button" className="ls-add" onClick={() => set((all) => [...all, { id: next.current++, name: "", type: "keyword" }])}>
            <Plus />
            Add a field
          </button>
          <div>
            <span>Other fields</span>
            <Choice label="Fields that aren't listed" value={strict} onChange={refuse} options={[["true", "Added as they come"], ["strict", "Refused"]]} />
          </div>
          <Folded title="As JSON">
            <Json text={JSON.stringify(body)} />
          </Folded>
        </>
      )}
      {wrong && (
        <p id={said} role="alert" data-bad="">
          {wrong}
        </p>
      )}
      <Button type="submit" data-main disabled={busy}>
        {busy ? "Making it" : "Make index"}
      </Button>
    </form>
  );
}
