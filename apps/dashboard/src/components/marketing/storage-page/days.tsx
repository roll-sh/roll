import { useEffect, useRef, useState } from "react";
import { Said } from "./said";
import { useStage } from "./use-stage";
import { dayNames, Week } from "./week";

/** What the tabs say until the visitor's own clock is asked. */
const AGO = ["Today", "Yesterday", ...[2, 3, 4, 5, 6].map((i) => `${i} days ago`)];

/** Seven days, a sheet each: turn back to one and bring a file to today. */
export function Days() {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [said, setSaid] = useState("$ roll storage trash assets");
  const [day, setDay] = useState(0);
  const [names, setNames] = useState({ long: AGO, short: AGO.map((_, i) => (i === 0 ? "Today" : `-${i}`)) });
  useEffect(() => setNames({ long: dayNames("long"), short: dayNames("short") }), []);
  const { stage } = useStage(canvas, (c) => new Week(c, setSaid, setDay));
  return (
    <section className="st-week" aria-labelledby="storage-week">
      <h2 id="storage-week" className="sr-only">
        Seven days, one on top of the other. Turn back to any of them and bring a file to today.
      </h2>
      <canvas ref={canvas} aria-hidden />
      <div className="st-tabs" role="group" aria-label="The last seven days">
        {names.long.map((name, i) => (
          <button key={i} type="button" aria-current={i === day || undefined} aria-label={`${name}: see the desk that day`} onClick={() => stage.current?.show(i)}>
            <span>{name}</span>
            <span>{names.short[i]}</span>
          </button>
        ))}
      </div>
      <div className="st-strip">
        <Said>{said}</Said>
        <button type="button" className="st-line" onClick={() => stage.current?.bringNext()}>
          Bring the next one back
        </button>
      </div>
    </section>
  );
}
