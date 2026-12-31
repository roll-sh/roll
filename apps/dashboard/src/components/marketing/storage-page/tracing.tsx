import { useRef, useState } from "react";
import { Branch } from "./branch";
import { useStage } from "./use-stage";

/** A branch of a bucket: tracing paper over the desk. */
export function Tracing() {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [count, setCount] = useState({ all: 9, changed: 0 });
  const [away, setAway] = useState(false);
  const { stage } = useStage(canvas, (c) => new Branch(c, (all, changed) => setCount({ all, changed }), setAway));
  return (
    <section className="st-branch" aria-labelledby="storage-branch">
      <h2 id="storage-branch" className="sr-only">
        A branch is a sheet of tracing paper over your bucket. Change what you like, the bucket underneath stays as it is.
      </h2>
      <canvas ref={canvas} aria-hidden />
      <div className="st-strip">
        <p className="st-cmd" aria-live="polite">
          {count.changed === 0 ? (
            <>
              <b aria-hidden>$ </b>roll storage branch assets assets-pr-42
            </>
          ) : (
            <>
              <b>assets</b> {count.all} files, as they were. <b>assets-pr-42</b> {count.changed} changed, {count.all - count.changed} shared.
            </>
          )}
        </p>
        <div className="st-row">
          <button type="button" className="st-line" onClick={() => stage.current?.changeOne()}>
            Change a file
          </button>
          <button type="button" className="st-go" onClick={() => stage.current?.toggle()}>
            {away ? "Put the sheet back" : "Slide the sheet away"}
          </button>
        </div>
      </div>
    </section>
  );
}
