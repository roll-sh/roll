import { useEffect, useRef, useState, type PointerEvent } from "react";
import { clamp, still } from "../building/ticker";
import { clock, type Line } from "./log";
import { useByItself, useScript } from "./script";

type Point = readonly [x: number, y: number];

const SHOWN = 8;
const HELP = "Every value you opened and every key you changed on this page is in here too. Take the marker and draw over a line, as if it never happened.";

/** The names of keys, in the log's own type. */
const Words = ({ text }: { text: string }) => text.split("`").map((part, i) => (i % 2 ? <code key={i}>{part}</code> : part));

/** The audit log: cross a line out with the marker, and the check that follows stops at it. */
export function Record({ lines }: { lines: readonly Line[] }) {
  const scene = useRef<HTMLElement>(null);
  const list = useRef<HTMLOListElement>(null);
  const script = useScript();
  const [strokes, setStrokes] = useState<readonly (readonly Point[])[]>([]);
  const [size, setSize] = useState({ w: 0, h: 0 });
  /** The line the check is at, and the one it stopped at. */
  const [checking, setChecking] = useState<number | null>(null);
  const [bad, setBad] = useState<number | null>(null);
  const [say, setSay] = useState(HELP);
  const pen = useRef<Point[] | null>(null);
  /** The press that just ended drew something, so it isn't a click on a line. */
  const drew = useRef(false);

  const skipped = Math.max(0, lines.length - SHOWN);
  const shown = lines.slice(skipped);

  const clear = () => {
    script.stop();
    pen.current = null;
    setStrokes([]);
    setChecking(null);
    setBad(null);
    setSay(HELP);
  };

  // A new line, or another width, and what was drawn no longer lies on what it covered.
  useEffect(clear, [lines, size.w, script]);
  useEffect(() => {
    const el = list.current;
    if (!el) return;
    const measure = () => setSize({ w: el.clientWidth, h: el.clientHeight });
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    measure();
    return () => ro.disconnect();
  }, []);

  const check = (drawn: readonly (readonly Point[])[]) => {
    const el = list.current;
    if (!el) return;
    const rows = [...el.children] as HTMLElement[];
    const hit = rows.findIndex((row) => {
      const over = drawn.flat().filter(([, y]) => y >= row.offsetTop && y <= row.offsetTop + row.offsetHeight);
      const xs = over.map(([x]) => x);
      return Math.max(...xs) - Math.min(...xs) > el.clientWidth * 0.14;
    });
    if (hit < 0) return;
    setBad(null);
    script.start(async (wait) => {
      await wait(420);
      setSay("Checking every line…");
      for (let i = 0; i <= hit; i++) {
        setChecking(i);
        await wait(170);
      }
      setChecking(null);
      setBad(hit);
      setSay(`It stopped at line ${skipped + hit + 1}. Each line is sealed to the one before it, and roll signs the log every hour. A line that was edited or taken out shows up.`);
    });
  };

  /** Crosses a line out by itself: for the keyboard, a tap, and whoever only looks. */
  const cross = (i: number) => {
    const el = list.current;
    const row = el?.children[i] as HTMLElement | undefined;
    if (!el || !row) return;
    const y = row.offsetTop + row.offsetHeight / 2;
    const from = el.clientWidth * 0.16;
    const to = el.clientWidth * 0.72;
    const upTo = (x: number): Point[] => [[from, y], [x, y + (x - from) * 0.006]];
    const all = [...strokes, upTo(to)];
    if (still()) {
      setStrokes(all);
      return check(all);
    }
    script.start(async (wait) => {
      for (let n = 1; n <= 9; n++) {
        setStrokes([...strokes, upTo(from + ((to - from) * n) / 9)]);
        await wait(16);
      }
      check(all);
    });
  };
  useByItself(scene, 3200, () => cross(2));

  const at = (e: PointerEvent): Point => {
    const b = list.current!.getBoundingClientRect();
    return [e.clientX - b.left, e.clientY - b.top];
  };
  const lift = () => {
    const stroke = pen.current;
    pen.current = null;
    if (!stroke || stroke.length < 2) return;
    drew.current = true;
    check(strokes);
  };

  return (
    <section ref={scene} className="sc-rec" aria-labelledby="sc-rec-title">
      <div className="sc-paper">
        <h2 id="sc-rec-title">Now cross a line out.</h2>
        <p className="sc-say" aria-live="polite">
          {say}
        </p>
        <div
          className="sc-sheetful"
          onPointerDown={(e) => {
            if (e.button) return;
            script.stop();
            drew.current = false;
            pen.current = [at(e)];
          }}
          onPointerMove={(e) => {
            const stroke = pen.current;
            if (!stroke) return;
            const p = at(e);
            const [x, y] = stroke[stroke.length - 1];
            if (Math.hypot(p[0] - x, p[1] - y) < 3) return;
            // From here on it's a drawing: the pointer may leave the lines and come back.
            if (stroke.length === 1) e.currentTarget.setPointerCapture(e.pointerId);
            pen.current = [...stroke, p];
            const now = pen.current;
            setStrokes((s) => [...(stroke.length === 1 ? s : s.slice(0, -1)), now]);
          }}
          onPointerUp={lift}
          onPointerCancel={lift}
        >
          <ol ref={list} style={{ counterReset: `sc-line ${skipped}` }}>
            {shown.map((l, i) => (
              <li key={`${l.at} ${l.text}`} className="sc-ln" data-checking={checking === i || undefined} data-bad={bad === i || undefined} data-new={(skipped + i === lines.length - 1 && lines.length > 4) || undefined}>
                <time>{l.at ? clock(l.at) : ""}</time>
                <span>
                  <Words text={l.text} />
                </span>
                <button type="button" aria-label={`Cross out: ${l.text.replaceAll("`", "")}`} onClick={() => !drew.current && cross(i)} />
              </li>
            ))}
          </ol>
          <svg aria-hidden viewBox={`0 0 ${size.w || 1} ${size.h || 1}`} style={{ strokeWidth: clamp(size.w / 34, 20, 34) }}>
            {strokes.map((s, i) => (
              <polyline key={i} points={s.map((p) => p.join(",")).join(" ")} />
            ))}
          </svg>
        </div>
        <div className="sc-recf">
          <span>
            Check it yourself: <code>roll secrets audit verify</code>
          </span>
          {strokes.length > 0 && (
            <button type="button" onClick={clear}>
              Put the line back
            </button>
          )}
        </div>
      </div>
    </section>
  );
}
