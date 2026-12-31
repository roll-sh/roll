import { useEffect, useRef, useState, type CSSProperties } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BOTS } from "../../bots";
import { paint, smooth, still } from "../../building/ticker";
import { onSchemeChange } from "../../in-view";
import { useByItself, useScript } from "../../secrets-page/script";
import { FOCUS } from "../../nav-panels";
import { MAIN, Part, QUIET } from "../kit";
import { clock, day, held, MIDNIGHTS, moment, NOW_UNIX, OOPS, rfc3339, SINCE, WEEK } from "./history";
import { said } from "./orders";
import { Wall } from "./wall";

type Database = { name: string; orders: number; what: string };
const share = (m: number) => `${(m / WEEK) * 100}%`;
/** Where the scene goes by itself: a minute before it happened. */
const SAFE = OOPS - 1;

/** The table as it was at any minute of the last week, and the two things to do about it. */
export function Week() {
  const scene = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const wall = useRef<Wall>(null);
  const [at, setAt] = useState(WEEK);
  const [main, setMain] = useState<Database>({ name: "main", orders: SINCE, what: "the real one" });
  const [others, setOthers] = useState<Database[]>([]);
  const [ran, setRan] = useState("");
  const orders = held(at);

  useEffect(() => {
    const w = new Wall(box.current!, canvas.current!, held(WEEK));
    wall.current = w;
    const stop = onSchemeChange(() => (w.again(), paint()));
    if (still()) setAt(SAFE);
    return () => {
      stop();
      w.stop();
    };
  }, []);
  useEffect(() => {
    wall.current?.hold(orders);
    paint();
  }, [orders]);

  const script = useScript();
  useByItself(scene, 1200, () => {
    script.start(async (wait) => {
      for (let i = 1; i <= 60; i++) {
        setAt(Math.round(WEEK - (WEEK - SAFE) * smooth(i / 60)));
        await wait(24);
      }
    });
  }, () => script.stop());

  const add = (d: Database) => setOthers((all) => [d, ...all.filter((o) => o.name !== d.name)].slice(0, 3));
  const back = () => {
    setRan(`roll db restore shop main --at ${rfc3339(at)}`);
    add({ name: `main_old_${NOW_UNIX}`, orders: main.orders, what: "what it was until now" });
    setMain({ name: "main", orders, what: at >= WEEK ? "the real one" : `back at ${moment(at)}` });
  };
  const copy = () => {
    const name = at >= WEEK ? "today" : `${day(at)}-${clock(at).replace(":", "")}`.toLowerCase();
    setRan(`roll db branch shop ${name}${at >= WEEK ? "" : ` --at ${rfc3339(at)}`}`);
    add({ name, orders, what: "a copy, with its own address" });
  };

  return (
    <Part
      title="Go back to just before it happened."
      lede="Every minute of the last seven days is kept. Drag to the moment you want, then put your database back there, or make a copy of it and look around first."
      aside={
        <p className="pl-readout" aria-live="off">
          <b>{moment(at)}</b>
          <span data-none={orders < 100 || undefined}>{said(orders)}</span>
        </p>
      }
    >
      <div ref={scene}>
        <div ref={box} className="pl-wall">
          <canvas ref={canvas} aria-hidden />
        </div>
        <div className="pl-time" style={{ "--at": at / WEEK, "--oops": OOPS / WEEK } as CSSProperties}>
          <div aria-hidden className="pl-oops">
            <span><b>Rex ran</b> delete from orders;</span>
            <BotAvatar owner="roll" handle={BOTS.rex.seed} avatar={{ kind: "generated", ...BOTS.rex }} size={44} state="done" />
          </div>
          <input
            type="range" min={0} max={WEEK} step={1} value={at} aria-label="The moment to look at" aria-valuetext={`${moment(at)}, ${said(orders)}`}
            onChange={(e) => setAt(Number(e.target.value))} className={FOCUS}
          />
          <ul aria-hidden className="pl-days">
            {MIDNIGHTS.map((m) => <li key={m} style={{ left: share(m) }}>{day(m)}</li>)}
          </ul>
        </div>
        <div className="mt-8 flex flex-wrap items-center gap-2.5">
          <button type="button" onClick={back} className={MAIN}>Put it back</button>
          <button type="button" onClick={copy} className={QUIET}>Copy it from here</button>
          <p aria-live="polite" className="pl-ran">{ran && <code key={ran}>{ran}</code>}</p>
        </div>
        <ul className="pl-databases" aria-label="Your databases">
          {[main, ...others].map((d) => (
            <li key={d.name} data-main={d.name === "main" || undefined}>
              <b>{d.name}</b>
              <strong className="tabular-nums" data-none={d.orders < 100 || undefined}>{said(d.orders)}</strong>
              <span>{d.what}</span>
            </li>
          ))}
        </ul>
      </div>
    </Part>
  );
}
