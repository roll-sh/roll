import { useMemo, useRef, useState, type ReactNode } from "react";
import { Columns2, Copy, Ellipsis, Search as Find, SquareTerminal } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { copyAs, defaultConfig, emParts, explainRows, formatScore, hitKey, LANGUAGES, rankMovement, type Config, type Movement, type Offer, type SemanticTarget } from "@/lib/search-playground";
import { Folded, Pick } from "../settings";
import { Heard } from "../states";
import { answered, counted, embedder, moved, reasons, shown, type Answered, type Hit, type Reason } from "./compare";
import { useRecorded, useSearch, why } from "./data";
import { requestOf, useOffer, Way, WayBelow, WAYS } from "./way";
import { Begin } from "./which";
import "../nosql/cql.css";
import "./discover.css";
import "./compare.css";

export const CODE = { curl: "curl", python: "Python", javascript: "JavaScript" };
type Kept = { query: string; size: number; both?: boolean; sides?: [Config, Config] };

/** One search, answered in two ways beside each other. Nothing is sent until somebody presses Enter. */
export function Compare({ index, visit, models }: { index?: string; visit: (index: string) => void; /** Where models are set up, for whoever may. */ models?: () => void }) {
  if (index) return <Of key={index} index={index} models={models} />;
  return <Begin title="Compare two ways of searching" says="Type a search once, and see what each way finds and in which order." visit={visit} />;
}

function Of({ index, models }: { index: string; models?: () => void }) {
  const has = useOffer(index);
  return (
    <Heard of={{ ...has.made, value: has.models && has.offer }} what="its fields">
      {(o) => <Sides index={index} offer={o} meanings={has.meanings} models={models} />}
    </Heard>
  );
}

type Side = { asking?: boolean; has?: Answered & { /** Which of its answers this is. */ turn: number }; wrong?: string };

function Sides({ index, offer, meanings, models }: { index: string; offer: Offer; meanings: SemanticTarget[]; models?: () => void }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const [kept, keep] = useDraft<Kept>(`compare:${c.id}:${index}`, () => ({ query: "", size: 10 }));
  const { query, size } = kept;
  const both = kept.both ?? meanings.length > 0;
  const sides = useMemo(() => kept.sides ?? ([defaultConfig("keyword", offer, meanings), defaultConfig(meanings.length ? "semantic" : "keyword", offer, meanings)] as [Config, Config]), [kept.sides, offer, meanings]);
  const [said, say] = useState<[Side, Side]>([{}, {}]);
  /** What was searched for last. Changing a side searches for it again. */
  const [ran, run] = useState("");
  /** Which side is seen where only one fits. */
  const [seen, see] = useState(0);
  const embed = useMemo(() => embedder(c.id), [c.id]);
  const turns = useRef([0, 0]);
  const put = (i: number, to: (s: Side) => Side) => say((all) => (i ? [all[0], to(all[1])] : [to(all[0]), all[1]]));
  const ask = async (i: number, cfg: Config, q: string, many: number) => {
    const mine = ++turns.current[i];
    put(i, ({ has }) => ({ has, asking: true }));
    try {
      const has = await answered(c.id, index, cfg, q, many, embed);
      if (mine === turns.current[i]) put(i, () => ({ has: { ...has, turn: mine } }));
    } catch (e) {
      if (mine === turns.current[i]) put(i, () => ({ wrong: why(e) }));
    }
  };
  const all = (q: string, many = size, two = both) => {
    if (!q.trim()) return;
    run(q);
    for (const i of two ? [0, 1] : [0]) void ask(i, sides[i], q, many);
  };
  const change = (i: number, cfg: Config) => {
    keep((k) => ({ ...k, both, sides: i ? [sides[0], cfg] : [cfg, sides[1]] }));
    // What's written by hand is sent when it's finished.
    if (ran && cfg.mode !== "raw") void ask(i, cfg, ran, size);
  };
  const [a, b] = said;
  const moves = useMemo(() => (both && a.has && b.has ? rankMovement(a.has.hits.map(hitKey), b.has.hits.map(hitKey)) : undefined), [both, a.has, b.has]);
  return (
    <>
      <form
        className="ns-find se-find"
        onSubmit={(e) => {
          e.preventDefault();
          all(query);
        }}
      >
        <Find />
        <input autoFocus aria-label="Search for" placeholder="Type what somebody would search for" value={query} onChange={(e) => keep((k) => ({ ...k, query: e.target.value }))} />
        <Pick plain label="How many" value={size} options={[10, 20, 50].map((n) => [n, `First ${n}`] as const)} onChange={(n) => (keep((k) => ({ ...k, size: n })), all(ran, n))} />
        <button type="button" className="rp-place" aria-label="Two ways" title="Two ways side by side" aria-pressed={both} onClick={() => (keep((k) => ({ ...k, both: !both })), !both && ran && void ask(1, sides[1], ran, size))}>
          <Columns2 />
          <span className="se-long">Two ways</span>
        </button>
      </form>
      {both && (
        <div className="ns-two se-one" role="group" aria-label="Show">
          {sides.map((s, i) => (
            <button key={i} aria-pressed={seen === i} onClick={() => see(i)}>
              {sides[0].mode === sides[1].mode ? (i ? "Second way" : "First way") : WAYS[s.mode]}
            </button>
          ))}
        </div>
      )}
      <div className="se-sides" data-both={both || undefined}>
        {(both ? [0, 1] : [0]).map((i) => (
          <section key={i} data-seen={seen === i || undefined} aria-label={both ? (i ? "The second way" : "The first way") : "What's found"}>
            <How cfg={sides[i]} change={(cfg) => change(i, cfg)} index={index} query={query} size={size} offer={offer} meanings={meanings} models={models} send={() => (run(query), void ask(i, sides[i], query, size))} />
            <Found side={said[i]} other={said[i ? 0 : 1].has} moves={moves?.[i ? "b" : "a"]} second={!!i} ran={!!ran} />
          </section>
        ))}
      </div>
      <footer className="ns-foot">
        <span className="ns-kept">{ran ? recorded : ""}</span>
      </footer>
    </>
  );
}

/** How one side searches. */
function How({ cfg, change, index, query, size, offer, meanings, models, send }: { cfg: Config; change: (c: Config) => void; index: string; query: string; size: number; offer: Offer; meanings: SemanticTarget[]; models?: () => void; send: () => void }) {
  const { cluster: c, can, write } = useSearch();
  const request = requestOf(cfg, index, query, size);
  const way = { cfg, change, index, offer, meanings };
  const usual = useMemo(() => defaultConfig(cfg.mode, offer, meanings), [cfg.mode, offer, meanings]);
  return (
    <>
      <header>
        <Way {...way} query={query} size={size} name={WAYS[cfg.mode]} usual={usual} />
        <Menu>
          <MenuTrigger className="rp-place rp-more" aria-label="More" title="More" disabled={!request}>
            <Ellipsis />
          </MenuTrigger>
          <MenuPopup align="end">
            {LANGUAGES.map((l) => (
              <MenuItem key={l} onClick={() => request && void copyOrSay(copyAs(l, request, { url: c.url, flavor: c.flavor }))}>
                <Copy />
                {`Copy as ${CODE[l]}`}
              </MenuItem>
            ))}
            {can.manage && (
              <MenuItem onClick={() => request && write(`${request.method} ${request.path}\n${request.body}`)}>
                <SquareTerminal />
                Write it in Console
              </MenuItem>
            )}
          </MenuPopup>
        </Menu>
      </header>
      <WayBelow {...way} models={models} send={send} />
    </>
  );
}

function Found({ side: { asking, has, wrong }, other, moves, second, ran }: { side: Side; other?: Answered; moves?: Map<string, Movement>; second: boolean; ran: boolean }) {
  if (wrong) return <p role="alert">{wrong}</p>;
  if (!has)
    return asking ? (
      <div className="ns-coming" aria-busy="true" style={{ gridTemplateColumns: "1fr" }}>
        {Array.from({ length: 8 }, (_, i) => (
          <i key={i} style={{ width: `${40 + ((i * 37) % 48)}%` }} />
        ))}
      </div>
    ) : (
      !ran && !second && <p>What it finds shows up here, best first.</p>
    );
  const searched = has.cfg.mode === "raw" ? [] : [...(has.cfg.mode === "semantic" ? [] : has.cfg.fields), ...(has.cfg.semantic?.kind === "semantic" && has.cfg.mode !== "keyword" ? [has.cfg.semantic.field] : [])];
  return (
    <div data-asking={asking || undefined}>
      <p role="status">{has.hits.length ? `${has.atLeast ? "More than " : ""}${formatCount(has.total)} found in ${has.took} ms` : "Nothing found"}</p>
      <ol key={has.turn}>
        {has.hits.map((h, i) => (
          <One key={hitKey(h)} hit={h} rank={i + 1} searched={searched} other={other && moved(moves?.get(hitKey(h)), has, other)} of={has} />
        ))}
      </ol>
    </div>
  );
}

const Marked = ({ text }: { text: string }): ReactNode => emParts(text).map((p, i) => (p.em ? <mark key={i}>{p.text}</mark> : p.text));

function One({ hit, rank, searched, other, of }: { hit: Hit; rank: number; searched: string[]; other?: [short: string, says: string]; of: Answered }) {
  const { cluster: c } = useSearch();
  const [open, show] = useState(false);
  const [said, set] = useState<{ all?: Reason[]; wrong?: string }>();
  const { title, says } = useMemo(() => shown(hit, searched), [hit, searched]);
  const press = () => {
    show(!open);
    if (open || said?.all) return;
    set(undefined);
    reasons(c.id, hit, of.cfg, of.inputs).then(
      (all) => set({ all }),
      (e) => set({ wrong: why(e) }),
    );
  };
  return (
    <li>
      <button aria-expanded={open} title={open ? undefined : "Why it's here"} onClick={press}>
        <i>{rank}</i>
        <span>
          <strong>{title ? <Marked text={title} /> : hit._id}</strong>
          {says.map((s, i) => (
            <small key={i}>
              {s.field && s.field !== "" && <b>{s.field}</b>}
              <Marked text={s.text} />
            </small>
          ))}
        </span>
        {other && <em title={other[1]} data-only={other[0] === "Only here" || undefined}>{other[0]}</em>}
      </button>
      {open && (
        <div>
          {other && <p>{other[1]}.</p>}
          {!said ? <p aria-busy="true">Looking why</p> : said.wrong ? <p role="alert">{said.wrong}</p> : said.all!.map((r, i) => <Why key={i} of={r} />)}
          <p>
            <code>{hit._id}</code>
            {hit._score !== null && `, score ${formatScore(hit._score)}`}
          </p>
        </div>
      )}
    </li>
  );
}

function Why({ of: { part, e } }: { of: Reason }) {
  const words = useMemo(() => (e ? counted(e).sort((a, b) => b.counts - a.counts) : []), [e]);
  const name = part === "keyword" ? "By words" : part === "semantic" ? "By meaning" : "";
  if (!e) return <p>{`${name || "This way"}: not found.`}</p>;
  const most = words[0]?.counts || 1;
  return (
    <div>
      {name && <h3>{name}</h3>}
      {words.length ? (
        <ul>
          {words.map((w, i) => (
            <li key={i}>
              <span>
                <b>{w.word}</b> {`in ${w.field}`}
              </span>
              <i>
                <i style={{ transform: `scaleX(${w.counts / most})` }} />
              </i>
              <span>{formatScore(w.counts)}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p>{name === "By words" ? "" : `How close its meaning is: ${formatScore(e.value)}`}</p>
      )}
      <Folded title="How the engine counts it">
        <pre>
          {explainRows(e)
            .map((r) => `${"  ".repeat(r.depth)}${formatScore(r.value)}  ${r.description}`)
            .join("\n")}
        </pre>
      </Folded>
    </div>
  );
}
