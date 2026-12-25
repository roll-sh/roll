import { useEffect, useMemo, useState } from "react";
import { formatCount } from "@/lib/format-count";
import { Beside } from "../beside";
import { Pick } from "../settings";
import { cut, cutsOf, verdict, type Spot, type Token } from "./cut";
import { useSearch, why } from "./data";
import type { Made } from "./made";
import "./try-text.css";

const USUAL = ["standard", "simple", "whitespace", "stop", "keyword", "english", "french", "german", "spanish", "cjk"];
/** Pieces drawn of one text. */
const DRAWN = 200;

/** Why a search finds a text or doesn't: what's kept of the text beside what's kept of what somebody types. Reads no document. */
export function TryText({ made, text, field: asked, pick, close }: { made: Made; text: string; field: string; pick: (field: string) => void; close: () => void }) {
  const { cluster: c } = useSearch();
  const index = made.names.at(-1)!;
  const { fields, own } = useMemo(() => cutsOf(text, index), [text, index]);
  const field = fields.find((f) => f.name === asked) ?? fields[0];
  const [way, by] = useState("");
  const [written, write] = useState("");
  const [typed, type] = useState("");
  const doc = useCut(c.id, index, way ? { analyzer: way } : { field: field.name }, written);
  const ask = useCut(c.id, index, way ? { analyzer: way } : field.searched ? { analyzer: field.searched } : { field: field.name }, typed);
  const found = doc.spots && ask.spots && written.trim() && typed.trim() ? verdict(doc.spots, ask.spots, field.whole && !way) : undefined;
  const wrong = doc.wrong || ask.wrong;
  return (
    <Beside title="Try a text" close={close}>
      <div className="se-try">
        <div>
          <span>Field</span>
          <Pick label="Field" value={field.name} options={fields.slice(0, 300).map((f) => [f.name, <span key={f.name} title={f.name}>{f.name}</span>] as const)} onChange={pick} />
          <span>Split into words</span>
          <Pick label="Split into words" value={way} options={[["", <span key="">as this field does</span>], ...[...own, ...USUAL.filter((a) => !own.includes(a))].map((a) => [a, <span key={a}>{a}</span>] as const)]} onChange={by} />
        </div>
        <label>
          What a document says
          <textarea className="ls-text" data-words="" rows={3} autoFocus value={written} onChange={(e) => write(e.target.value)} />
        </label>
        <Pieces of={doc.spots} other={ask.spots} />
        <label>
          What somebody types
          <input className="ls-text" data-words="" value={typed} onChange={(e) => type(e.target.value)} />
        </label>
        <Pieces of={ask.spots} other={doc.spots} />
        <p role="status" data-found={found?.found || undefined}>
          {wrong ? <span data-bad="">{wrong}</span> : found ? found.says : "Both are split into the pieces a search compares. Only pieces that are the same find each other."}
        </p>
      </div>
    </Beside>
  );
}

/** The pieces of a text, a moment after it was typed. The last ones stay until the next are there. */
function useCut(cluster: string, index: string, by: { field: string } | { analyzer: string }, text: string) {
  const [said, set] = useState<{ spots?: Spot[]; wrong?: string }>({});
  const how = JSON.stringify(by);
  useEffect(() => {
    if (!text.trim()) return set({});
    let here = true;
    const wait = setTimeout(() => {
      cut(cluster, index, JSON.parse(how) as typeof by, text).then(
        (spots) => here && set({ spots }),
        (e) => here && set({ wrong: why(e) }),
      );
    }, 250);
    return () => {
      here = false;
      clearTimeout(wait);
    };
  }, [cluster, index, how, text]);
  return said;
}

const about = (t: Token) => `Piece ${t.position + 1}, characters ${t.start_offset + 1} to ${t.end_offset}, ${t.type.replace(/[<>]/g, "").toLowerCase()}`;

function Pieces({ of, other }: { of?: readonly Spot[]; other?: readonly Spot[] }) {
  const same = useMemo(() => new Set(other?.flatMap((s) => s.tokens.map((t) => t.token))), [other]);
  if (!of) return null;
  if (!of.length) return <p>Nothing is kept of it</p>;
  return (
    <ul>
      {of.slice(0, DRAWN).map((s) => (
        <li key={s.at}>
          {s.tokens.map((t, i) => (
            <code key={i} title={about(t)} data-same={same.has(t.token) || undefined}>
              {t.token}
            </code>
          ))}
        </li>
      ))}
      {of.length > DRAWN && <li>{`and ${formatCount(of.length - DRAWN)} more`}</li>}
    </ul>
  );
}
