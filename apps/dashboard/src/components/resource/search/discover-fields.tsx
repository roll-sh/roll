import { useEffect, useMemo, useState } from "react";
import { Check, Columns3, Minus, Plus, Search } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { esJson } from "@/lib/search-api";
import { chartBody, chartData, chartOf, countedOver, localTime, viewSearch, type ChartData, type DiscoverState, type FieldChart, type ViewField } from "@/lib/search-discover";
import type { TimeRange } from "@/lib/search-docs";
import { Beside } from "../beside";
import { Button } from "../states";
import { why } from "./data";
import { share } from "./discover";
import { leaves } from "./documents";

/** As many as are drawn. The rest are found by typing. */
const DRAWN = 300;
export type Narrow = (field: string, value: string | number | boolean, not: boolean) => void;

/** What the documents hold, by name. One opens on what's in it, or becomes a column. */
export function FieldList({ fields, shown, current, open, toggle }: { fields: readonly ViewField[]; shown: readonly string[]; current?: string; open: (name: string) => void; toggle: (name: string) => void }) {
  const [term, find] = useState("");
  const all = useMemo(() => {
    const own = new Set(leaves(fields));
    return fields.filter((f) => own.has(f.name));
  }, [fields]);
  const has = term.trim().toLowerCase();
  const found = all.filter((f) => f.name.toLowerCase().includes(has));
  return (
    <aside className="se-fields" aria-label="Fields">
      <label className="ns-find">
        <Search />
        <input aria-label="Find a field" placeholder={all.length === 1 ? "1 field" : `${formatCount(all.length)} fields`} spellCheck={false} value={term} onChange={(e) => find(e.target.value)} />
      </label>
      <ul>
        {found.slice(0, DRAWN).map((f) => {
          const on = shown.includes(f.name);
          return (
            <li key={f.name}>
              <button aria-expanded={current === f.name} title={`${f.name}: ${typeSaid(f)}`} onClick={() => open(f.name)}>
                <span>{f.name}</span>
              </button>
              <button aria-pressed={on} aria-label={on ? `Take the column ${f.name} away` : `Show ${f.name} as a column`} title={on ? "Take the column away" : "Show as a column"} onClick={() => toggle(f.name)}>
                {on ? <Check /> : <Columns3 />}
              </button>
            </li>
          );
        })}
        {found.length > DRAWN && <li>{found.length - DRAWN} more. Type a part of a name.</li>}
        {!found.length && <li>No field has that name</li>}
      </ul>
    </aside>
  );
}

const typeSaid = (f: ViewField) => (f.conflict ? `${f.types.join(", ")}, not the same in every index` : f.type);
const number = (n: number) => (Number.isInteger(n) ? formatCount(n) : n.toLocaleString("en-US", { maximumSignificantDigits: 5 }));

/** What a field holds in everything that was found: which values and how often, or how they're spread. */
export function OneField({ cluster, state, fields, name, zone, narrow, within, shown, toggle, close }: { cluster: string; state: DiscoverState; fields: ViewField[]; name: string; zone: string; narrow: Narrow; within: (r: TimeRange) => void; shown: boolean; toggle: () => void; close: () => void }) {
  const chart = useMemo(() => chartOf(fields, name), [fields, name]);
  const body = chart && JSON.stringify(chartBody(countedOver(state), chart.kind, chart.field, zone));
  const [got, set] = useState<{ of: string; data?: ChartData; wrong?: string }>();
  const [tries, again] = useState(0);
  useEffect(() => {
    if (!body) return;
    let here = true;
    const r = viewSearch(state.view, JSON.parse(body));
    esJson(cluster, r.method, r.path, r.body).then(
      (v) => here && set({ of: body, data: chartData(chart.kind, v) }),
      (e) => here && set({ of: body, wrong: why(e) }),
    );
    return () => {
      here = false;
    };
  }, [cluster, state.view, body, tries]);
  const now = got?.of === body ? got : undefined;
  const d = now?.data;
  const say = (v: number) => (chart?.kind === "date" ? localTime(v, zone).slice(0, 19) : number(v));
  const field = fields.find((f) => f.name === name);
  const facts = [["Type", field ? typeSaid(field) : ""], ...(d ? [
    ["There in", d.missing === null || !d.total ? "" : d.missing ? share(d.total - d.missing, d.total) : "Every document"],
    ["Different values", d.distinct === null ? "" : `${d.distinct > 3000 ? "About " : ""}${formatCount(d.distinct)}`],
    ["From", d.min === null ? "" : say(d.min)],
    ["To", d.max === null ? "" : say(d.max)],
    ["On average", d.avg === null ? "" : number(d.avg)],
  ] : [])];
  return (
    <Beside title={name} close={close}>
      {!chart ? (
        <p className="se-aside">A text like this can be searched, but its values can&apos;t be counted.</p>
      ) : now?.wrong ? (
        <p className="se-refused" role="alert">
          {now.wrong} <button onClick={() => again(tries + 1)}>Try again</button>
        </p>
      ) : d ? (
          !d.bars.length ? <p className="se-aside">None of the documents has it.</p> : chart.kind === "terms" ? <Values d={d} name={name} field={chart.field} narrow={narrow} /> : <Spread d={d} kind={chart.kind} say={say} within={name === state.timeField ? within : undefined} />
      ) : (
        <p className="se-aside" aria-busy="true">Counting</p>
      )}
      <dl className="se-facts">
        {facts.map(([k, v]) => v && (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
      <div className="se-doing">
        <Button onClick={toggle}>{shown ? "Take the column away" : "Show as a column"}</Button>
      </div>
    </Beside>
  );
}

function Values({ d, name, field, narrow }: { d: ChartData; name: string; field: string; narrow: Narrow }) {
  const most = Math.max(1, ...d.bars.map((b) => b.count));
  return (
    <ul className="se-values" aria-label={`The most common values of ${name}`}>
      {d.bars.map((b) => (
        <li key={`${typeof b.key} ${b.key}`}>
          <span title={String(b.key)}>{String(b.key) || <i>empty</i>}</span>
          <small title={formatCount(b.count)}>{share(b.count, d.total)}</small>
          <button title="Only these" aria-label={`Only where ${name} is ${b.key}`} onClick={() => narrow(field, b.key, false)}>
            <Plus />
          </button>
          <button title="All but these" aria-label={`Not where ${name} is ${b.key}`} onClick={() => narrow(field, b.key, true)}>
            <Minus />
          </button>
          <em>
            <i style={{ transform: `scaleX(${b.count / most})` }} />
          </em>
        </li>
      ))}
      {d.other > 0 && <li data-rest="">{`${formatCount(d.other)} have another value`}</li>}
    </ul>
  );
}

/** Numbers or times where they lie, each bar as wide as what's in it. */
function Spread({ d, kind, say, within }: { d: ChartData; kind: FieldChart; say: (v: number) => string; within?: (r: TimeRange) => void }) {
  const from = d.bars[0].from ?? 0;
  const to = Math.max(from + 1e-9, d.bars.at(-1)!.to ?? from);
  const most = Math.max(1, ...d.bars.map((b) => b.count));
  return (
    <div className="se-spread" role="group" aria-label="How they're spread">
      <div>
        {d.bars.map((b) => {
          const [a, z] = [b.from ?? from, b.to ?? b.from ?? from];
          const said = `${say(a)}${z > a ? ` to ${say(z)}` : ""}: ${formatCount(b.count)}`;
          const place = { left: `${(100 * (a - from)) / (to - from)}%`, width: `max(2px, calc(${(100 * (z - a)) / (to - from)}% - 1px))` };
          const bar = <i style={{ transform: `scaleY(${Math.max(0.04, b.count / most)})` }} />;
          return kind === "date" && within ? (
            <button key={String(b.key)} style={place} title={said} aria-label={said} onClick={() => within({ gte: a, lt: z })}>
              {bar}
            </button>
          ) : (
            <span key={String(b.key)} style={place} title={said}>
              {bar}
            </span>
          );
        })}
      </div>
    </div>
  );
}
