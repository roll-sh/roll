import { useRef, useState } from "react";
import { Portrait } from "./portrait";
import { Said } from "./said";
import { useStage } from "./use-stage";

/** Saving over a file keeps the one before: you draw on Kit's portrait, and put the first one back. */
export function Over() {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [said, setSaid] = useState("kit-portrait.png, untouched so far.");
  const { stage } = useStage(canvas, (c) => new Portrait(c, setSaid));
  return (
    <section className="st-over" aria-labelledby="storage-over">
      <canvas ref={canvas} aria-hidden />
      <div className="st-over-text">
        <h2 id="storage-over">Saved over it? The&nbsp;old one is still there.</h2>
        <p>Draw on Kit. Every time you lift the pen, your version is saved over the last one. Pick an older one to put it back, and yours is kept instead.</p>
        <div className="st-row">
          <button type="button" className="st-line" onClick={() => stage.current?.doodle()}>
            Draw something for me
          </button>
          <button type="button" className="st-go" onClick={() => stage.current?.putBack()}>
            Put the first one back
          </button>
        </div>
        <Said>{said}</Said>
      </div>
    </section>
  );
}
