import { useEffect, useRef, useState } from "react";
import { onSchemeChange } from "../../in-view";
import { paint, still } from "../../building/ticker";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Belt } from "./belt";
import type { Shift } from "./shift";

const seen = (s: Shift) => ({
  waiting: s.waiting.length,
  done: s.done,
  workers: s.workers.map(({ bot, home, parcel }) => ({ name: bot.name, home, job: parcel?.job })),
});

/** Parcels on a belt and three bots taking them away, each of which can be sent home in the middle of it. */
export function Work() {
  const scene = useRef<HTMLElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const belt = useRef<Belt>(null);
  const [now, setNow] = useState<ReturnType<typeof seen> | null>(null);

  useEffect(() => {
    const b = new Belt(box.current!, canvas.current!);
    let told = "";
    b.tell = () => {
      const s = seen(b.shift);
      const is = JSON.stringify(s);
      if (is === told) return;
      told = is;
      setNow(s);
    };
    b.tell();
    belt.current = b;
    const stop = onSchemeChange(() => (b.recolour(), paint()));
    return () => {
      stop();
      b.stop();
    };
  }, []);

  const change = (what: (s: Shift) => void) => {
    const b = belt.current;
    if (!b) return;
    what(b.shift);
    if (still()) b.shift.settle();
    b.tell();
    paint();
  };
  const turn = (i: number) => change((s) => s.send(i, !s.workers[i].home));

  const script = useScript();
  useByItself(scene, 3200, () => {
    script.start(async (wait) => {
      let i = -1;
      // One that's well on its way, so there's something to see it leave behind.
      while ((i = belt.current?.shift.workers.findIndex((w) => w.parcel && w.x > 0.3 && w.x < 0.75) ?? -1) < 0) await wait(120);
      turn(i);
      await wait(7000);
      turn(i);
    });
  }, () => script.stop(), 0.4);

  return (
    <figure ref={scene} className="pl-qu-work">
      <div ref={box} className="pl-qu-stage">
        <canvas
          ref={canvas} aria-hidden
          onClick={(e) => {
            const i = belt.current?.hit(e.clientX, e.clientY) ?? -1;
            if (i >= 0) turn(i);
          }}
          onPointerMove={(e) => (e.currentTarget.style.cursor = (belt.current?.hit(e.clientX, e.clientY) ?? -1) >= 0 ? "pointer" : "")}
        />
        <div className="pl-qu-count">
          <p><b className="tabular-nums">{now?.waiting ?? 6}</b> waiting</p>
          <button type="button" onClick={() => change((s) => s.add(10))} className={`pl-qu-button ${FOCUS}`}>Ten more</button>
        </div>
        <p className="pl-qu-count pl-qu-done"><span><b className="tabular-nums">{(now?.done ?? 1284).toLocaleString("en-US")}</b> done</span></p>
      </div>
      <ul className="pl-qu-crew" aria-label="Bots working on the queue">
        {now?.workers.map(({ name, home, job }, i) => (
          <li key={name}>
            <p><b>{name}</b> <span>{home ? "is home" : job ? `has “${job}”` : "is free"}</span></p>
            <button type="button" onClick={() => turn(i)} aria-label={home ? `Call ${name} back` : `Send ${name} home`} className={`pl-qu-button ${FOCUS}`}>{home ? "Call back" : "Send home"}</button>
          </li>
        ))}
      </ul>
      <figcaption>Send a bot home in the middle of a job. What it was carrying goes back to the front, and whoever’s free takes it.</figcaption>
    </figure>
  );
}
