import { useReducer, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "@/components/link";
import { Desk, type Item } from "./desk";
import { useStage } from "./use-stage";

const ARROWS: Record<string, [number, number] | undefined> = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };

/** The first screen: a desk covered in files, the headline lying on it, and Juno in the bin. */
export function Hero({ start, note }: { start: string; note?: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const files = useRef<HTMLDivElement>(null);
  const [said, setSaid] = useState<string | null>(null);
  const [stop, setStop] = useState<string | null>(null);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const { stage, failed } = useStage(canvas, (c) => new Desk(c, setSaid, redraw), (desk) => desk.hear());

  const desk = stage.current;
  const lying = desk?.items.filter((i) => !i.glyph) ?? [];
  const drawn = lying.length > 0 && !failed;

  const onKey = (e: KeyboardEvent, i: Item) => {
    if (!desk) return;
    if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      return desk.remove(i);
    }
    const d = ARROWS[e.key];
    if (!d) return;
    e.preventDefault();
    if (e.shiftKey) return desk.push(i, ...d);
    const to = desk.beside(i, ...d);
    if (!to) return;
    setStop(to.key);
    files.current?.querySelector<HTMLElement>(`[data-file="${CSS.escape(to.key)}"]`)?.focus({ preventScroll: true });
  };

  return (
    <section className="st-desk" aria-labelledby="storage-title" data-drawn={drawn || undefined}>
      <h1 id="storage-title" className="st-title">
        Deleted <br className="st-br-tall" />
        the <br className="st-br-wide" />
        wrong <br className="st-br-tall" />
        file?{" "}
        <span>
          Get it <br className="st-br-tall" />
          back.
        </span>
      </h1>
      <canvas ref={canvas} aria-hidden />
      <div ref={files} className="st-files" role="group" aria-label="The files on the desk. Arrow keys move between them, with Shift they push one, and Delete throws it away.">
        {lying.map((i) => (
          <button
            key={i.key}
            type="button"
            data-file={i.key}
            tabIndex={i.key === (stop ?? "lake") ? 0 : -1}
            aria-label={`Delete ${i.name}`}
            aria-disabled={i.st !== "rest" || undefined}
            style={{ left: i.home.x - i.sp.w / 2, top: i.home.y - i.sp.h / 2, width: i.sp.w, height: i.sp.h }}
            onFocus={(e) => {
              setStop(i.key);
              if (e.currentTarget.matches(":focus-visible")) desk?.ring(i);
            }}
            onBlur={() => desk?.ring(null)}
            onKeyDown={(e) => onKey(e, i)}
            onClick={() => desk?.remove(i)}
          />
        ))}
      </div>
      <div className="st-slip">
        <div>
          <p>roll keeps every file you delete or overwrite for seven days. It speaks Amazon S3’s API, so your tools stay the same.</p>
          {note && <p className="st-note">{note}</p>}
        </div>
        <Link href={start} className="st-go">
          Get started
        </Link>
        <p className="st-say" aria-live="polite">
          {said ?? (
            <>
              <span className="st-fine">Drag a file into the bin, or click it. You can drop in your own, too.</span>
              <span className="st-coarse">Tap a file to delete it, or drag it into the bin.</span>
            </>
          )}
        </p>
      </div>
      <button type="button" className="st-all" onClick={() => desk?.everything()}>
        Delete everything
      </button>
    </section>
  );
}
