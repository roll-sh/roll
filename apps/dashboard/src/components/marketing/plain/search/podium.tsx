import { useMemo, useRef, useState } from "react";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { search } from "./engine";
import { Things, type Place, type Places } from "./shelf";
import { thing, THINGS, type ThingId } from "./things";

type First = "best" | "price" | "sold" | "pick";
const FIRST: readonly { way: First; name: string }[] = [
  { way: "best", name: "What fits best" },
  { way: "price", name: "The cheapest" },
  { way: "sold", name: "The best seller" },
  { way: "pick", name: "My own pick" },
];
const LOOKED = ["kitchen", "living room", "yellow"] as const;

/** The three steps: from the left, how high, and how wide, in hundredths of the podium. The second place is on the left. */
const STEPS = {
  wide: [{ x: 27, y: 27, w: 27 }, { x: 0, y: 17, w: 27 }, { x: 54, y: 10, w: 27 }],
  phone: [{ x: 29, y: 38, w: 29 }, { x: 0, y: 26, w: 29 }, { x: 58, y: 18, w: 29 }],
} as const;

function standing(order: readonly ThingId[]): Places {
  return Object.fromEntries(
    order.map((id, i): [string, Place] => {
      if (i > 2) return [id, { wide: { x: 82.5 + (i - 3) * 9, y: 0, s: 8 }, phone: { x: 89, y: (i - 3) * 14, s: 11 }, named: "no" }];
      const w = STEPS.wide[i];
      const p = STEPS.phone[i];
      return [id, { wide: { x: w.x + 4.5, y: w.y, s: w.w - 9 }, phone: { x: p.x + 3, y: p.y, s: p.w - 6 }, named: "all" }];
    }),
  );
}

/** Who stands on top for the same search, by what the shop puts first. A tap puts a thing there by hand. */
export function Podium() {
  const scene = useRef<HTMLDivElement>(null);
  const [looked, setLooked] = useState<string>(LOOKED[0]);
  const [first, setFirst] = useState<First>("best");
  const [pick, setPick] = useState<ThingId>("radio");
  const script = useScript();
  useByItself(scene, 1400, () => {
    script.start(async (wait) => {
      setFirst("price");
      await wait(2600);
      setFirst("sold");
      await wait(2600);
      setFirst("pick");
    });
  }, () => script.stop());

  const fits = useMemo(() => search<ThingId>(THINGS, looked).hits.map((h) => h.id), [looked]);
  const mine = fits.includes(pick) ? pick : fits[fits.length - 1];
  const order = useMemo(() => {
    if (first === "price") return [...fits].sort((a, b) => thing(a).price - thing(b).price);
    if (first === "sold") return [...fits].sort((a, b) => thing(b).sold - thing(a).sold);
    return first === "pick" ? [mine, ...fits.filter((id) => id !== mine)] : fits;
  }, [first, fits, mine]);

  return (
    <Part title="Who goes first is up to you." lede="One search, and four ways to answer it. Tap a thing to put it on top yourself, whatever the search thinks.">
      <div ref={scene} className="pl-se-podium">
        <div className="pl-se-asks">
          <div role="group" aria-label="They look for">
            <span aria-hidden>They look for</span>
            {LOOKED.map((q) => <button key={q} type="button" aria-pressed={q === looked} onClick={() => setLooked(q)} className={FOCUS}>{q}</button>)}
          </div>
          <div role="group" aria-label="Goes first">
            <span aria-hidden>Goes first</span>
            {FIRST.map(({ way, name }) => <button key={way} type="button" aria-pressed={way === first} onClick={() => setFirst(way)} className={FOCUS}>{name}</button>)}
          </div>
        </div>
        <div className="pl-se-stand">
          {STEPS.wide.map((w, i) => {
            const p = STEPS.phone[i];
            return <i key={i} aria-hidden data-empty={i >= order.length || undefined} style={{ "--l": `${w.x}cqw`, "--h": `${w.y}cqw`, "--w": `${w.w}cqw`, "--pl": `${p.x}cqw`, "--ph": `${p.y}cqw`, "--pw": `${p.w}cqw` } as React.CSSProperties}>{i + 1}</i>;
          })}
          <Things
            label="What comes up"
            places={standing(order)}
            pick={{ name: (name) => `Put ${name.toLowerCase()} first`, to: (id) => (setPick(id), setFirst("pick")) }}
            under={(id) => (first === "sold" ? `${thing(id).sold.toLocaleString("en-US")} sold` : `$${thing(id).price}`)}
          />
        </div>
        <Asked looked={looked} first={first} mine={mine} />
        <p aria-live="polite" className="sr-only">{thing(order[0]).name} is first.</p>
      </div>
    </Part>
  );
}

/** The search itself, in Elasticsearch's language, with what the choice above changed in it. */
function Asked({ looked, first, mine }: { looked: string; first: First; mine: ThingId }) {
  const match = `{ "multi_match": {
      "query": "${looked}",
      "fields": ["name^3", "about"],
      "fuzziness": "AUTO" } }`;
  return (
    <figure className="pl-se-asked">
      <pre tabIndex={0} aria-label="The search" className={FOCUS}>
        {first === "pick" ? (
          <>
            {'{\n  "query": { "rule": {\n    "organic": '}{match.replaceAll("\n", "\n  ")}{',\n'}
            <mark>{`    "ruleset_ids": ["shop"],\n    "match_criteria": {\n      "user_query": "${looked}" }`}</mark>
            {" } }\n}\n\n"}
            <mark>{`pinned for "${looked}": ${mine}`}</mark>
          </>
        ) : (
          <>
            {'{\n  "query": '}{match}
            {first !== "best" && <>{",\n"}<mark>{first === "price" ? '  "sort": [{ "price": "asc" }]' : '  "sort": [{ "sold": "desc" }]'}</mark></>}
            {"\n}"}
          </>
        )}
      </pre>
      <figcaption>It’s Elasticsearch’s own way of asking. If your code speaks it already, all it needs is the new address.</figcaption>
    </figure>
  );
}
