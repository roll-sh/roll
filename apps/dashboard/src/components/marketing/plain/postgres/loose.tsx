import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { colorVars } from "@/lib/bot-color";
import { CREW, CrewBot } from "../../crew";
import { useInView } from "../../in-view";
import { WRAP } from "../../layout";
import { useByItself, useScript } from "../../secrets-page/script";
import { FOCUS } from "../../nav-panels";
import { newest, ORDERS, said, type Order } from "./orders";

/** What each of the crew does to its copy, and what Postgres answers. */
const HARM = [
  { how: "deleted", sql: "delete from orders;", answer: "DELETE 4821" },
  { how: "free", sql: "update orders set total = 0;", answer: "UPDATE 4821" },
  { how: "dropped", sql: "drop table orders;", answer: "DROP TABLE" },
] as const;
type Phase = "whole" | "typing" | "broken";

const ROWS = newest(ORDERS, 4);
/** Seconds between two orders coming in on the real one. */
const EVERY = 2.8;

/** A bot on a copy of its own: what it may do to it, and the table it did it to. */
function Copy({ seat, phase, typed, let: loose, renew }: { seat: number; phase: Phase; typed: number; let: () => void; renew: () => void }) {
  const { name, color } = CREW[seat];
  const { how, sql, answer } = HARM[seat];
  const broken = phase === "broken";
  return (
    <li className="pl-copy" style={{ "--pl-bot": colorVars(color).fill, "--pl-bot-ink": colorVars(color).ink } as CSSProperties}>
      <div aria-hidden className="pl-seat">
        <CrewBot seat={seat} delay={300 + seat * 140} state={phase === "typing" ? "working" : "done"} activity={phase === "typing" ? "writing" : null} />
      </div>
      <div className="pl-copy-card">
        <p className="pl-copy-head">
          <b>{name}’s copy</b>
          <span>{!broken || how === "free" ? said(ORDERS) : how === "deleted" ? said(0) : "no table"}</span>
        </p>
        <ul className="pl-rows" data-how={broken ? how : undefined} aria-label={`Orders in ${name}’s copy`}>
          {ROWS.map((o, i) => (
            <li key={o.id} style={{ "--i": i } as CSSProperties}>
              <span className="pl-id">{o.id}</span>
              <span className="truncate">{o.item}</span>
              <span className="pl-total">{broken && how === "free" ? "$0.00" : o.total}</span>
            </li>
          ))}
        </ul>
        <p className="pl-sql" aria-live="polite">
          <span aria-hidden={phase === "typing"}>
            <i>=&gt;</i> {phase === "whole" ? "" : broken ? sql : sql.slice(0, typed)}
            {!broken && <span aria-hidden className="pl-caret" />}
          </span>
          <span className="pl-answer">{broken ? answer : ""}</span>
        </p>
        <button type="button" onClick={broken ? renew : loose} aria-disabled={phase === "typing"} className={`pl-loose ${FOCUS}`} data-again={broken || undefined}>
          {broken ? `Give ${name} a new copy` : `Let ${name} loose`}
        </button>
      </div>
    </li>
  );
}

function Real({ last, first }: { last: number; first: boolean }) {
  const row = (o: Order, i: number) => (
    <li key={o.id} data-new={(!first && i === 0) || undefined}>
      <span className="pl-id">{o.id}</span>
      <span className="truncate">{o.item}</span>
      <span className="truncate text-muted max-sm:hidden">{o.who}</span>
      <span className="text-muted max-md:hidden">{i === 0 ? "just now" : "paid"}</span>
      <span className="pl-total">{o.total}</span>
    </li>
  );
  return (
    <div className="pl-real">
      <p className="pl-real-head">
        <b>Your real database</b>
        <span className="tabular-nums">{said(last)}</span>
      </p>
      <ul className="pl-rows" aria-label="Orders in your real database">{newest(last, 5).map(row)}</ul>
    </div>
  );
}

/** Three copies of a shop's database standing on the real one, and a bot on each that you can let loose on it. */
export function Loose() {
  const scene = useRef<HTMLElement>(null);
  const inView = useInView(scene);
  const reduced = useReducedMotion();
  const [phase, setPhase] = useState<Phase[]>(["whole", "whole", "whole"]);
  const [typed, setTyped] = useState([0, 0, 0]);
  const [last, setLast] = useState(ORDERS);
  const scripts = [useScript(), useScript(), useScript()];

  const put = <T,>(list: T[], seat: number, v: T) => list.map((was, i) => (i === seat ? v : was));
  const loose = (seat: number) => {
    if (phase[seat] !== "whole") return;
    const { sql } = HARM[seat];
    setPhase((p) => put(p, seat, "typing"));
    scripts[seat].start(async (wait) => {
      await wait(260);
      for (let n = 1; n <= sql.length; n++) {
        setTyped((t) => put(t, seat, n));
        await wait(sql[n - 1] === " " ? 70 : 34);
      }
      await wait(320);
      setPhase((p) => put(p, seat, "broken"));
    });
  };
  const renew = (seat: number) => {
    setTyped((t) => put(t, seat, 0));
    setPhase((p) => put(p, seat, "whole"));
  };

  // The first two show what it's about, and the third is left for whoever is looking.
  const show = useScript();
  useByItself(scene, 1700, () => {
    show.start(async (wait) => {
      loose(0);
      await wait(2600);
      loose(1);
    });
  }, () => show.stop(), 0.4);

  useEffect(() => {
    if (!inView || reduced) return;
    const timer = setInterval(() => !document.hidden && setLast((n) => n + 1), EVERY * 1000);
    return () => clearInterval(timer);
  }, [inView, reduced]);

  return (
    <figure ref={scene} className={`${WRAP} sandbox-demo pl-stage`} data-live={inView}>
      <ul className="pl-copies" aria-label="Copies, one for each bot">
        {phase.map((p, seat) => <Copy key={seat} seat={seat} phase={p} typed={typed[seat]} let={() => loose(seat)} renew={() => renew(seat)} />)}
      </ul>
      <Real last={last} first={last === ORDERS} />
    </figure>
  );
}
