import { useEffect, useRef, useState, type FormEvent } from "react";
import { BOTS } from "../../bots";
import type { Head } from "../../building/head";
import { LiveBot } from "../../building/live-bot";
import { paint } from "../../building/ticker";
import { onSchemeChange } from "../../in-view";
import { Ending, MAIN } from "../kit";
import { Floor } from "./floor";

/** The page's end: a table with nothing in it yet, and its first row to write. */
export function Start() {
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const floor = useRef<Floor>(null);
  const juno = useRef<Head>(null);
  const zed = useRef<Head>(null);
  const [text, setText] = useState("");
  const [rows, setRows] = useState(0);

  useEffect(() => {
    const f = new Floor(box.current!, canvas.current!, 0, true);
    floor.current = f;
    f.onCount = setRows;
    const stop = onSchemeChange(paint);
    return () => {
      stop();
      f.stop();
    };
  }, []);

  const send = (e: FormEvent) => {
    e.preventDefault();
    if (!text.trim()) return;
    floor.current!.write(text.trim());
    setText("");
    juno.current?.nod();
    zed.current?.nod();
    paint();
  };

  return (
    <Ending title={rows ? (rows === 1 ? "One down." : `${rows} down.`) : "Row one is yours."} lede={rows ? "There’s room for the rest." : "A new table is this empty, and there are no servers to set up around it first."}>
      <div className="pl-ns-start">
        <div className="pl-ns-far" aria-hidden>
          <div className="pl-ns-crew"><LiveBot seed={BOTS.juno.seed} color={BOTS.juno.color} head={juno} look /></div>
          <div className="pl-ns-crew"><LiveBot seed={BOTS.zed.seed} color={BOTS.zed.color} head={zed} look /></div>
        </div>
        <div ref={box} className="pl-ns-floor"><canvas ref={canvas} aria-hidden /></div>
        <form onSubmit={send} className="pl-ns-first">
          <span className="tabular-nums">{rows + 1}</span>
          <input value={text} onChange={(e) => setText(e.target.value)} aria-label={`Row ${rows + 1}`} placeholder="Write something" maxLength={48} autoComplete="off" />
          <button type="submit" className={MAIN}>Write it</button>
        </form>
      </div>
    </Ending>
  );
}
