import { useMemo, useState } from "react";
import { ChevronRight, SquareTerminal } from "lucide-react";
import { api, formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Bar } from "../sql/bar";
import { Heard, Say } from "../states";
import { dateAt } from "../trace";
import { judge, type Advice as One, type Found, type Item, type Judged } from "./advice";
import { AsOf } from "./as-of";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { useDb } from "./data";
import { useAsked, useCompute } from "./read";
import { ReadAgain } from "./read-again";
import { calledOf } from "./tables";
import "./advice.css";

/** What would make it faster, smaller or safer. It only reads: what to do about it opens in SQL, and somebody runs it there. */
export function Advice() {
  const { branch } = useDb();
  const { id, asleep } = useCompute();
  const heard = useAsked<Found & { asOf?: number }>("advice", (endpoint) => api.advice<Found>(endpoint).then(({ as_of, ...found }) => ({ ...found, asOf: as_of ?? undefined })), { kept: true });
  if (!id) return <Say title="Nothing to look at">{`${branch.name} has no compute.`}</Say>;
  return (
    <div className="pg-place">
      <Bar>
        <BranchMenu />
        {!asleep && (
          <div className="pg-end">
            <ReadAgain at={heard.at} read={heard.again} />
          </div>
        )}
      </Bar>
      {heard.needsWake && !heard.value ? (
        <Asleep>What would make it faster, smaller or safer can be read once it's awake.</Asleep>
      ) : (
        <Heard of={heard} what="what could be better">
          {(found) => <Judgement key={branch.id} of={found} />}
        </Heard>
      )}
      <AsOf at={heard.value && (heard.value.asOf ?? heard.at / 1000)}>This is its advice</AsOf>
    </div>
  );
}

const counted = (n: number, one: string, all = one + "s") => `${n.toLocaleString("en-US")} ${n === 1 ? one : all}`;
function Judgement({ of }: { of: Found }) {
  const { branch } = useDb();
  const { advice, size, later, looked } = useMemo(() => judge(of), [of]);
  const [open, show] = useState<ReadonlySet<string>>(new Set());
  if (!looked.tables) return <Say title="No tables yet">{`Once ${branch.name} has some, what could be better about them is here.`}</Say>;
  const seen = `${counted(looked.tables, "table")}, ${counted(looked.indexes, "index", "indexes")} and ${counted(looked.counters, "id counter")}`;
  const cap = of.total > looked.tables && ` The largest of ${counted(of.total, "table")} are looked at.`;
  const wait = later && ` Indexes nothing uses show up from ${dateAt(later)} on: Postgres has to count for a week first.`;
  if (!advice.length)
    return (
      <Say title="Nothing to improve">
        {seen} looked at.{cap}
        {wait}
      </Say>
    );
  return (
    <div className="pga">
      <header>
        <h2>{counted(advice.length, "thing")} to improve</h2>
        <Stored {...size} />
      </header>
      <ul>
        {advice.map((a) => (
          <Row
            key={a.items[0].id}
            of={a}
            open={open.has(a.kind)}
            toggle={() =>
              show((was) => {
                const now = new Set(was);
                if (!now.delete(a.kind)) now.add(a.kind);
                return now;
              })
            }
          />
        ))}
      </ul>
      <p className="pga-looked">
        {seen} looked at.{cap}
        {wait}
      </p>
    </div>
  );
}

/** What its disk goes to. What could go is the part that stands out. */
function Stored({ rows, indexes, needless }: Judged["size"]) {
  const parts = [
    { of: "rows", says: "Rows", bytes: rows },
    { of: "indexes", says: "Indexes", bytes: indexes },
    { of: "needless", says: "Indexes nothing needs", bytes: needless },
  ].filter((p) => p.bytes > 0);
  if (!parts.length) return null;
  return (
    <div className="pga-stored">
      <div aria-hidden>
        {parts.map((p) => (
          <i key={p.of} data-of={p.of} style={{ flexGrow: p.bytes }} />
        ))}
      </div>
      <dl>
        {parts.map((p) => (
          <div key={p.of}>
            <dt data-of={p.of}>{p.says}</dt>
            <dd>{formatBytes(p.bytes)}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function Row({ of: { good, items, all }, open, toggle }: { of: One; open: boolean; toggle: () => void }) {
  const [first] = items;
  return (
    <li data-urgent={first.urgent || undefined}>
      <div className="pga-row">
        <span className="pga-good">{first.urgent ? "Urgent" : good}</span>
        <div>
          <h3>
            {all ? (
              <button type="button" className="pga-open" aria-expanded={open} onClick={toggle}>
                {all.says}
                <ChevronRight />
              </button>
            ) : (
              <>
                <Table of={first} /> {first.says}
              </>
            )}
          </h3>
          <p>{(all ?? first).why}</p>
        </div>
        <Figure figure={(all ?? first).figure} share={all ? undefined : first.share} />
        {all ? <span /> : <Fix of={first} />}
      </div>
      {all && open && (
        <div className="pga-each">
          {items.map((i) => (
            <div key={i.id} className="pga-row">
              <span />
              <div>
                <Table of={i} />
                {i.part && <small title={i.part}>{i.part}</small>}
              </div>
              <Figure figure={i.figure} share={i.share} />
              <Fix of={i} />
            </div>
          ))}
        </div>
      )}
    </li>
  );
}
const Figure = ({ figure, share }: { figure: string; share?: number }) => (
  <span className="pga-figure">
    {share !== undefined && (
      <em aria-hidden>
        <i style={{ transform: `scaleX(${share})` }} />
      </em>
    )}
    {figure}
  </span>
);
function Table({ of }: { of: Item }) {
  const { go } = usePageAddress();
  const called = calledOf(of.table);
  return (
    <button type="button" className="pga-table" title={`Open ${called}`} onClick={() => go({ place: "tables", table: called, view: "columns" })}>
      {called}
    </button>
  );
}
function Fix({ of }: { of: Item }) {
  const { write } = useDb();
  return (
    <button type="button" className="rp-place pga-fix" title="Puts what fixes it in SQL. Nothing runs until you run it." onClick={() => write(of.fix)}>
      <SquareTerminal />
      Open in SQL
    </button>
  );
}
