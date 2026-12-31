import { useEffect, useRef, useState } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { paint } from "../../building/ticker";
import { onSchemeChange } from "../../in-view";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { DRAWERS, Drawers, held, ROWS, type Way } from "./drawers";
import { grouped, ROOMS, WHO } from "./messages";

const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const KEPT: readonly { way: Way; name: string }[] = [
  { way: "who", name: "Who said it" },
  { way: "room", name: "The room" },
  { way: "day", name: "The day" },
];
const ASKED: readonly { way: Way; drawer: number; name: string; where: string }[] = [
  { way: "who", drawer: 3, name: "What did Rex say?", where: "who = 'rex'" },
  { way: "room", drawer: 0, name: "What was said in the kitchen?", where: "room = 'kitchen'" },
  { way: "day", drawer: 4, name: "What was said on Friday?", where: "day = 'fri'" },
];

/** The same rows kept by one thing or another, and how much of them a question has to go through. */
export function Keys() {
  const scene = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const count = useRef<HTMLElement>(null);
  const drawers = useRef<Drawers>(null);
  const [kept, setKept] = useState<Way>("who");
  const [asked, setAsked] = useState(0);

  useEffect(() => {
    const d = new Drawers(box.current!, canvas.current!);
    drawers.current = d;
    d.onRead = (read) => {
      if (count.current) count.current.textContent = grouped(read);
    };
    d.ask(ASKED[0].way, ASKED[0].drawer);
    const stop = onSchemeChange(() => (d.again(), paint()));
    return () => {
      stop();
      d.stop();
    };
  }, []);

  const again = (way: Way, q: number) => {
    setKept(way);
    setAsked(q);
    drawers.current?.keep(way);
    drawers.current?.ask(ASKED[q].way, ASKED[q].drawer);
    paint();
  };
  const script = useScript();
  useByItself(scene, 1600, () => {
    script.start(async (wait) => {
      again("who", 1);
      await wait(5200);
      again("room", 1);
    });
  }, () => script.stop());

  const q = ASKED[asked];
  const byKey = q.way === kept;
  const read = byKey ? held(q.way, q.drawer) : ROWS;
  const names = kept === "who" ? WHO.map((b) => b.name) : kept === "room" ? ROOMS : DAYS;
  return (
    <Part
      title="Say how you’ll look things up."
      lede="You choose what a table is kept by, and rows that share it lie together. Ask by it and one drawer opens. Ask by something else and roll has to go through them all."
      aside={
        <p className="pl-ns-read">
          <b ref={count}>{grouped(read)}</b>
          <span>of {grouped(ROWS)} rows read</span>
        </p>
      }
    >
      <div ref={scene}>
        <div className="pl-ns-asks">
          <div role="group" aria-label="Keep the rows by">
            <span aria-hidden>Kept by</span>
            {KEPT.map(({ way, name }) => <button key={way} type="button" aria-pressed={way === kept} onClick={() => again(way, asked)} className={FOCUS}>{name}</button>)}
          </div>
          <div role="group" aria-label="Ask">
            <span aria-hidden>Ask</span>
            {ASKED.map(({ way, name }, i) => <button key={way} type="button" aria-pressed={i === asked} onClick={() => again(kept, i)} className={FOCUS}>{name}</button>)}
          </div>
        </div>
        <ul className="pl-ns-names" aria-label="Drawers" style={{ gridTemplateColumns: `repeat(${DRAWERS}, minmax(0, 1fr))` }}>
          {names.map((name, i) => (
            <li key={name} data-open={byKey ? i === q.drawer || undefined : true}>
              {kept === "who" && <BotAvatar owner="roll" handle={WHO[i].seed} avatar={{ kind: "generated", ...WHO[i] }} size={36} state="done" />}
              <span>{name}</span>
            </li>
          ))}
        </ul>
        <div ref={box} className="pl-ns-drawers">
          <canvas ref={canvas} aria-hidden />
          {names.map((name, i) => <i key={i} aria-hidden data-open={(byKey && i === q.drawer) || undefined} />)}
        </div>
        <p aria-live="polite" className="pl-ns-said">
          <b>{byKey ? `One drawer, ${grouped(read)} rows, all of them the answer.` : `All six drawers, for ${grouped(held(q.way, q.drawer))} rows that were wanted.`}</b>
          <code>select * from messages where {q.where}{!byKey && <em> allow filtering</em>};</code>
        </p>
      </div>
    </Part>
  );
}
