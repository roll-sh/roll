import { createRef, useEffect, useRef, useState, type FormEvent } from "react";
import type { Head } from "../../building/head";
import { LiveBot } from "../../building/live-bot";
import { paint } from "../../building/ticker";
import { onSchemeChange } from "../../in-view";
import { WRAP } from "../../layout";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, QUIET } from "../kit";
import { Floor } from "./floor";
import { grouped, message, WHO } from "./messages";

const START = 12_480_306;
const MILLION = 1_000_000;

type Found = { id: number; text: string; who: string; back: number };

/** A table of messages that goes to the horizon: write in it, pour a million more on top, and have yours back. */
export function Endless() {
  const scene = useRef<HTMLElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const number = useRef<HTMLElement>(null);
  const floor = useRef<Floor>(null);
  const [heads] = useState(() => WHO.map(() => createRef<Head>()));
  const [text, setText] = useState("");
  const [mine, setMine] = useState<{ id: number; text: string; who: string } | null>(null);
  const [found, setFound] = useState<Found | null>(null);
  const [pouring, setPouring] = useState(false);
  const [said, setSaid] = useState("");

  useEffect(() => {
    const f = new Floor(box.current!, canvas.current!, START);
    floor.current = f;
    f.onCount = (count, who) => {
      if (number.current) number.current.textContent = grouped(count);
      if (who !== undefined) heads[who].current?.nod();
    };
    const stop = onSchemeChange(paint);
    return () => {
      stop();
      f.stop();
    };
  }, [heads]);

  const write = (words: string, who = "You") => {
    const id = floor.current!.write(words);
    setMine({ id, text: words, who });
    setFound(null);
    setSaid(`Written in row ${grouped(id)}.`);
    paint();
    return id;
  };
  const pour = async () => {
    setFound(null);
    setPouring(true);
    paint();
    await floor.current!.add(MILLION);
    setPouring(false);
    setSaid(`A million rows more, ${grouped(floor.current!.count)} in all.`);
  };
  const find = (what = mine) => {
    const first = message(1);
    const it = what ?? { id: 1, text: first.text, who: WHO[first.who].name };
    const back = floor.current!.count - it.id;
    setFound({ ...it, back });
    setSaid(`Found row ${grouped(it.id)}: ${it.text}`);
    heads[0].current?.nod();
  };

  const script = useScript();
  useByItself(scene, 1500, () => {
    script.start(async (wait) => {
      const words = "Remember the milk";
      for (let n = 1; n <= words.length; n++) {
        setText(words.slice(0, n));
        await wait(45);
      }
      await wait(350);
      setText("");
      const id = write(words);
      await wait(1100);
      await pour();
      await wait(500);
      find({ id, text: words, who: "You" });
    });
  }, () => script.stop(), 0.4);

  // Reduced motion: the last thing it would have shown.
  useEffect(() => {
    if (!matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const id = write("Remember the milk");
    void pour().then(() => find({ id, text: "Remember the milk", who: "You" }));
  }, []);

  const send = (e: FormEvent) => {
    e.preventDefault();
    write(text.trim() || "Remember the milk");
    setText("");
  };

  return (
    <figure ref={scene} className="pl-ns-scene">
      <div className="pl-ns-far">
        <div aria-hidden className="pl-ns-crew">{WHO.slice(0, 3).map((b, i) => <LiveBot key={b.name} seed={b.seed} color={b.color} doing={pouring ? "running" : "idle"} head={heads[i]} look />)}</div>
        <p className="pl-ns-count"><b ref={number}>{grouped(START)}</b><span>messages in one table</span></p>
        <div aria-hidden className="pl-ns-crew">{WHO.slice(3).map((b, i) => <LiveBot key={b.name} seed={b.seed} color={b.color} doing={pouring ? "running" : "idle"} head={heads[i + 3]} look />)}</div>
      </div>
      <div ref={box} className="pl-ns-floor">
        <canvas ref={canvas} aria-hidden />
        {found && (
          <div key={`${found.id} ${found.back}`} className="pl-ns-found">
            <p>{found.who}<span>row {grouped(found.id)}</span></p>
            <strong>{found.text}</strong>
            <p>{found.back ? `${grouped(found.back)} ${found.back === 1 ? "row" : "rows"} later, and still there at once.` : "Written just now. Pour a million on top of it."}</p>
          </div>
        )}
      </div>
      <form onSubmit={send} className="pl-ns-edge">
        <div className={`${WRAP} pl-ns-tools`}>
          <input value={text} onChange={(e) => setText(e.target.value)} aria-label="Something to write in the table" placeholder="Write something in it" maxLength={48} autoComplete="off" />
          <button type="submit" className={MAIN}>Write it</button>
          <button type="button" onClick={() => void pour()} className={QUIET}>Pour a million on top</button>
          <button type="button" onClick={() => find()} className={QUIET}>{mine ? "Find mine" : "Find the very first"}</button>
        </div>
      </form>
      <p className="sr-only" aria-live="polite">{said}</p>
    </figure>
  );
}
