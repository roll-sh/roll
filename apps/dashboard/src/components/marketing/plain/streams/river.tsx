import { useEffect, useRef, useState } from "react";
import { colorVars } from "@/lib/bot-color";
import { onSchemeChange } from "../../in-view";
import { paint, still } from "../../building/ticker";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { JOBS } from "./flow";
import { Water } from "./water";

/** A river of what happens in a shop, with three bots reading it, each at a place of its own. */
export function River() {
  const scene = useRef<HTMLElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const water = useRef<Water>(null);
  const [stopped, setStopped] = useState<readonly boolean[]>(JOBS.map(() => false));
  const [behind, setBehind] = useState<readonly number[]>(JOBS.map(() => 0));

  useEffect(() => {
    const w = new Water(box.current!, canvas.current!);
    w.tell = setBehind;
    water.current = w;
    const stop = onSchemeChange(() => (w.recolour(), paint()));
    return () => {
      stop();
      w.stop();
    };
  }, []);

  const change = (what: (w: Water) => void) => {
    const w = water.current;
    if (!w) return;
    what(w);
    if (still()) w.flow.skip();
    setStopped([...w.flow.stopped]);
    setBehind(JOBS.map((_, i) => w.flow.behind(i)));
    paint();
  };
  const turn = (i: number, stop = !water.current?.flow.stopped[i]) =>
    change((w) => {
      w.flow.stopped[i] = stop;
      // Nothing moves for some: what went by meanwhile is there at once.
      if (stop && still()) w.flow.head += 9;
    });

  const script = useScript();
  useByItself(scene, 3600, () => {
    script.start(async (wait) => {
      turn(1, true);
      await wait(7000);
      turn(1, false);
    });
  }, () => script.stop(), 0.4);

  return (
    <figure ref={scene} className="pl-st-river">
      <div ref={box} className="pl-st-water">
        <canvas
          ref={canvas} aria-hidden
          onClick={(e) => {
            const i = water.current?.hit(e.clientX, e.clientY) ?? -1;
            if (i >= 0) turn(i);
          }}
          onPointerMove={(e) => (e.currentTarget.style.cursor = (water.current?.hit(e.clientX, e.clientY) ?? -1) >= 0 ? "pointer" : "")}
        />
      </div>
      <div className="pl-st-bank">
        <ul aria-label="Bots reading the stream">
          {JOBS.map(({ bot, does }, i) => (
            <li key={bot.name}>
              <p>
                <b><i aria-hidden style={{ background: colorVars(bot.color).fill }} />{bot.name}</b> {does}
              </p>
              <p data-behind={behind[i] > 0 || undefined} className="tabular-nums">{behind[i] > 0 ? `${behind[i]} behind` : stopped[i] ? "Stopped" : "Caught up"}</p>
              <button type="button" onClick={() => turn(i)} className={FOCUS}>{stopped[i] ? "Start" : "Stop"} {bot.name}</button>
            </li>
          ))}
        </ul>
        <button type="button" onClick={() => change((w) => w.flow.happen())} className={`pl-st-sell ${FOCUS}`}>Sell some socks</button>
      </div>
      <figcaption>Stop a bot and it stays at its place while the shop goes on. Start it, and it reads what it missed.</figcaption>
    </figure>
  );
}
