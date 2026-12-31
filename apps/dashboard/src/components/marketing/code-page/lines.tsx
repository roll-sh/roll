import { useEffect, useRef, useState, type PointerEvent } from "react";
import { Portrait } from "@/components/repo/avatar";
import { LiveBot } from "../building/live-bot";
import { clamp, paint, play, still } from "../building/ticker";
import { edgeOf } from "./colors";
import { CREW, type CrewId } from "./pusher";

interface Edit {
  /** A bot, or Ana. */
  by: CrewId | "ana";
  when: string;
  title: string;
  code: string;
}
const START = { by: "ana", when: "8 months ago", title: "Start the app" } as const;
/** A file line by line: who changed each last, and what was there before. */
const LINES: readonly (readonly [Edit, ...Edit[]])[] = [
  [{ ...START, code: "export async function signIn(req: Request) {" }],
  [
    { by: "pip", when: "2 weeks ago", title: "Move sessions to Redis", code: "  const session = await redis.get(req.cookie);" },
    { by: "kit", when: "3 months ago", title: "Keep sessions in Postgres", code: "  const session = await db.sessions.find(req.cookie);" },
    { ...START, code: "  const session = memory[req.cookie];" },
  ],
  [
    { by: "juno", when: "yesterday", title: "Fix the login redirect", code: '  if (!session) return redirect("/login?next=" + path(req));' },
    { ...START, code: '  if (!session) return redirect("/login");' },
  ],
  [
    { by: "nova", when: "5 weeks ago", title: "Renew old sessions", code: "  if (session.expired) return renew(session);" },
    { by: "rex", when: "2 months ago", title: "Check the expiry date", code: '  if (session.expired) throw new Error("Signed out");' },
  ],
  [
    { by: "bit", when: "3 days ago", title: "Allow 20 sign-ins a minute", code: "  await limit(req, { perMinute: 20 });" },
    { by: "bit", when: "4 weeks ago", title: "Limit sign-ins", code: "  await limit(req, { perMinute: 5 });" },
  ],
  [{ ...START, code: "  return session.user;" }],
  [{ ...START, code: "}" }],
];
/** The one that opens by itself. */
const FIRST = 2;

const nameOf = (by: Edit["by"]) => (by === "ana" ? "Ana" : CREW[by].name);
const colorOf = (by: Edit["by"]) => edgeOf(by === "ana" ? null : CREW[by].color);
const Face = ({ by }: { by: Edit["by"] }) => <span className="cd-face">{by === "ana" ? <Portrait name="Ana" className="size-full" /> : <LiveBot seed={CREW[by].seed} color={CREW[by].color} />}</span>;

/** How far each line is pulled down, on a spring. */
interface Band {
  el: HTMLElement;
  pit: HTMLElement;
  h: number;
  v: number;
  peek: boolean;
  drag: { y: number; from: number; moved: boolean } | null;
}

/** Pull a line down, or press it, and what was there before comes out from under it. */
export function Lines() {
  const box = useRef<HTMLDivElement>(null);
  const bands = useRef<Band[]>([]);
  const [open, setOpen] = useState<readonly number[]>([]);
  const opened = useRef(open);
  opened.current = open;
  const touched = useRef(false);
  /** A click that ends a pull isn't a press. */
  const pulled = useRef(false);

  useEffect(() => {
    const el = box.current!;
    bands.current = Array.from(el.children, (band) => ({ el: band as HTMLElement, pit: band.querySelector<HTMLElement>(".cd-pit")!, h: 0, v: 0, peek: false, drag: null }));
    if (still()) setOpen([FIRST]);
    let seen = 0;
    return play(el, (_, dt) => {
      const calm = still();
      const top = el.getBoundingClientRect().top;
      const full = window.innerHeight;
      // From far away the lines are layers of the ground: they come apart as you get to them.
      const near = calm ? 1 : clamp((full * 1.02 - top) / (full * 0.6), 0, 1);
      const packed = (1 - near) ** 3;
      let y = 0;
      bands.current.forEach((b, i) => {
        b.el.style.transform = packed < 0.002 ? "" : `translateY(${(-(y - i * 12) * packed).toFixed(1)}px)`;
        y += b.el.firstElementChild!.clientHeight;
        const goal = opened.current.includes(i) ? (b.pit.firstElementChild as HTMLElement).offsetHeight : b.peek ? 12 : 0;
        if (!b.drag?.moved) {
          b.v += ((goal - b.h) * 260 - b.v * 27) * dt;
          b.h += b.v * dt;
          if (calm || (Math.abs(goal - b.h) < 0.4 && Math.abs(b.v) < 4)) [b.h, b.v] = [goal, 0];
        }
        const height = `${Math.max(0, b.h).toFixed(1)}px`;
        if (b.pit.style.height !== height) b.pit.style.height = height;
      });
      seen = top < full * 0.6 ? seen + dt : 0;
      if (seen > 0.6 && !touched.current && !calm) {
        touched.current = true;
        setOpen([FIRST]);
      }
    });
  }, []);
  useEffect(paint, [open]);

  const set = (i: number, on: boolean) => {
    touched.current = true;
    setOpen((was) => (on ? [...was.filter((n) => n !== i), i] : was.filter((n) => n !== i)));
  };
  const onDown = (i: number, e: PointerEvent) => {
    pulled.current = false;
    if (e.pointerType !== "mouse" || e.button) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const b = bands.current[i];
    b.drag = { y: e.clientY, from: b.h, moved: false };
  };
  const onMove = (i: number, e: PointerEvent) => {
    const b = bands.current[i];
    if (!b.drag) return;
    const by = e.clientY - b.drag.y;
    if (!b.drag.moved && Math.abs(by) < 5) return;
    b.drag.moved = pulled.current = touched.current = true;
    const full = (b.pit.firstElementChild as HTMLElement).offsetHeight;
    const h = b.drag.from + by;
    // Past its end it gives way less.
    b.h = h > full ? full + (h - full) * 0.25 : Math.max(0, h);
    b.v = 0;
    paint();
  };
  const onUp = (i: number) => {
    const b = bands.current[i];
    const { drag } = b;
    b.drag = null;
    if (!drag?.moved) return;
    set(i, b.h > (b.pit.firstElementChild as HTMLElement).offsetHeight * (drag.from > 20 ? 0.72 : 0.22));
  };

  return (
    <section className="cd-dig" aria-labelledby="code-lines">
      <div className="cd-wrap cd-dig-head">
        <h2 id="code-lines">
          Whose line
          <br />
          is this?
        </h2>
        <p>Every line knows who changed it last, and when. Pull one down, or press it, to see what was there before.</p>
      </div>
      <div ref={box}>
        {LINES.map(([last, ...before], i) => {
          const on = open.includes(i);
          return (
            <div key={i} className="cd-band" style={colorOf(last.by)}>
              <button
                type="button"
                aria-expanded={on}
                aria-controls={`code-line-${i}`}
                onPointerDown={(e) => onDown(i, e)}
                onPointerMove={(e) => onMove(i, e)}
                onPointerUp={() => onUp(i)}
                onPointerCancel={() => onUp(i)}
                onPointerEnter={(e) => (bands.current[i].peek = e.pointerType === "mouse")}
                onPointerLeave={() => (bands.current[i].peek = false)}
                onClick={() => !pulled.current && set(i, !on)}
              >
                <span className="cd-ln">{i + 1}</span>
                <code>{last.code}</code>
                <span className="cd-who">
                  <b>{nameOf(last.by)}</b>
                  <span>{last.when}</span>
                </span>
                <Face by={last.by} />
              </button>
              <div id={`code-line-${i}`} className="cd-pit" inert={!on}>
                <div>
                  <p>
                    {nameOf(last.by)} changed it {last.when}: “{last.title}”. {before.length ? "Before that:" : "Nobody has touched it since."}
                  </p>
                  {before.map((e, j) => (
                    <div key={j} className="cd-old" style={{ ...colorOf(e.by), marginInline: `${(j + 1) * 1.6 + 1}vw` }}>
                      <code>{e.code.trim()}</code>
                      <span>
                        <b>{nameOf(e.by)}</b>, {e.when}
                        <br />
                        {e.title}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
