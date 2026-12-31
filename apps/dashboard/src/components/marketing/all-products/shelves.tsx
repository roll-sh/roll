import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Link } from "@/components/link";
import { PRODUCTS, productBySlug, productHref } from "@/lib/marketing";
import { play, still } from "../building/ticker";
import { WRAP } from "../layout";
import { FOR } from "./need";
import { step, thrown, heightAt, type Ball, type Room } from "./run";
import { Thing } from "./things";
import { usePick } from "./use-pick";

/** As they stand on the shelves, from the top left. */
export const ORDER = ["apps", "agents", "code", "redis", "secrets", "nosql", "storage", "search", "postgres", "tasks", "queues", "streams", "previews", "access", "gateway"];

interface Place {
  /** Which shelf, and how far along the column, 0 to 1. */
  row: number;
  x: number;
}

/** A wide window has the headline where the first shelf's first three would be; a phone has three to a shelf. */
const wide = (i: number): Place => (i < 3 ? { row: 0, x: (i + 3.5) / 6 } : { row: 1 + Math.floor((i - 3) / 6), x: (((i - 3) % 6) + 0.5) / 6 });
const evenly = (n: number) => (i: number): Place => ({ row: Math.floor(i / n), x: ((i % n) + 0.5) / n });
const [middle, narrow] = [evenly(5), evenly(3)];

/** Every other shelf leans the other way. */
const lean = (row: number) => (row % 2 ? -1 : 1);
const at = (i: number) => {
  const [w, m, n] = [wide(i), middle(i), narrow(i)];
  return { "--wx": w.x, "--wr": w.row, "--wd": lean(w.row), "--mx": m.x, "--mr": m.row, "--md": lean(m.row), "--nx": n.x, "--nr": n.row, "--nd": lean(n.row) } as CSSProperties;
};

const STATUS = PRODUCTS.filter((p) => p.status).length;
const COUNT = ["None", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine"];
/** What isn't open yet, counted from `status` in lib/marketing.ts. */
export const NOT_YET = STATUS ? `${COUNT[STATUS]} ${STATUS === 1 ? "isn’t" : "aren’t"} open yet: we’re still trying ${STATUS === 1 ? "it" : "those"} out ourselves.` : "";

/** Ms a thing goes on with its trick after the ball has gone by. */
const LASTS = 1700;

/**
 * The first screen: everything roll has on shelves that lean, and the headline's full stop, which
 * rolls down them past every one. Whatever it passes, or somebody points at, does its trick.
 */
export function Shelves() {
  const stage = useRef<HTMLDivElement>(null);
  const dot = useRef<HTMLSpanElement>(null);
  const ball = useRef<HTMLSpanElement>(null);
  const { at: held, tapped, link } = usePick();
  const [passed, setPassed] = useState<readonly string[]>([]);
  const card = useRef<HTMLAnchorElement>(null);
  useEffect(() => {
    card.current?.scrollIntoView?.({ block: "nearest", behavior: still() ? "auto" : "smooth" });
  }, [tapped]);
  const chosen = tapped ? productBySlug(tapped) : undefined;

  useEffect(() => {
    if (!stage.current || !dot.current || !ball.current) return;
    return letItRoll(stage.current, dot.current, ball.current, (slug) => {
      setPassed((was) => [...was, slug]);
      setTimeout(() => setPassed((was) => was.filter((s) => s !== slug)), LASTS);
    });
  }, []);

  return (
    <section className="al-stage" ref={stage}>
      <div className={`${WRAP} al-words`}>
        <h1>
          <span>Fifteen things</span> <span>your app</span> <span>might need<span ref={dot} className="al-dot"><span className="sr-only">.</span></span></span>
        </h1>
        <p>Take one or take them all. {NOT_YET}</p>
      </div>
      <div className="al-shelves">
        {[0, 1, 2, 3, 4].map((row) => <span key={row} aria-hidden className="al-plank" data-row={row} style={{ "--r": row, "--d": lean(row) } as CSSProperties} />)}
        <ul>
          {ORDER.map((slug, i) => {
            const p = productBySlug(slug)!;
            const on = held === slug || passed.includes(slug);
            return (
              <li key={slug}>
                <Link href={productHref(slug)} className="al-item" style={at(i)} data-on={on || undefined} data-held={held === slug || undefined} {...link(slug)}>
                  <Thing slug={slug} on={on} />
                  <span className="al-name" data-shut={p.status ? true : undefined}>
                    {p.name}
                    {p.status && <small>not yet</small>}
                  </span>
                  <span className="al-for">{FOR[slug]}</span>
                </Link>
              </li>
            );
          })}
        </ul>
        {chosen && (
          <Link key={chosen.slug} href={productHref(chosen.slug)} ref={card} data-pick className="al-card pop pop-in" style={at(ORDER.indexOf(chosen.slug))}>
            <span>
              <b>{chosen.name}</b>
              <span>{FOR[chosen.slug]}. {chosen.status}</span>
            </span>
            <span className="al-go">Open</span>
          </Link>
        )}
      </div>
      <span ref={ball} aria-hidden className="al-ball" />
    </section>
  );
}

/** Runs the ball from the headline's full stop to the last shelf's end, again and again while it's looked at. */
function letItRoll(stage: HTMLElement, dot: HTMLElement, el: HTMLElement, onPass: (slug: string) => void): () => void {
  let room: Room | null = null;
  let things: { slug: string; x: number; row: number }[] = [];
  let ball: Ball | null = null;
  let gone = new Set<string>();
  /** When it sets off next. */
  let next = 0;

  const measure = () => {
    const shown = [...stage.querySelectorAll<HTMLElement>(".al-plank")].filter((p) => p.offsetWidth);
    const top = (e: HTMLElement) => (e.offsetParent === stage ? 0 : (e.offsetParent as HTMLElement).offsetTop) + e.offsetTop;
    const r = el.offsetWidth / 2;
    const planks = shown.map((p) => {
      const slope = Number(getComputedStyle(p).getPropertyValue("--d")) * Number(getComputedStyle(p).getPropertyValue("--t"));
      // Its height is where its middle is: it turns around that. The ball runs along the front edge.
      return { a: p.offsetLeft, b: p.offsetLeft + p.offsetWidth, slope, y: top(p) + 9 - (slope * p.offsetWidth) / 2 };
    });
    room = { planks, r, width: stage.clientWidth, speed: 130 + stage.clientWidth * 0.17 };
    things = [...stage.querySelectorAll<HTMLElement>(".al-item")].map((a) => {
      const row = planks.reduce((best, p, i) => (Math.abs(heightAt(p, a.offsetLeft) - top(a)) < Math.abs(heightAt(planks[best], a.offsetLeft) - top(a)) ? i : best), 0);
      return { slug: a.dataset.pick!, x: a.offsetLeft, row };
    });
  };
  const home = () => {
    ball = null;
    delete stage.dataset.rolling;
  };
  const go = () => {
    measure();
    if (!room?.planks.length) return;
    const from = dot.getBoundingClientRect();
    const s = stage.getBoundingClientRect();
    const [x, y] = [from.left - s.left + from.width / 2, from.top - s.top + from.height / 2];
    const first = room.planks[0];
    const to = Math.max(first.a, 0) + room.r * 2.2;
    ball = { x, y, ...thrown(x, y, to, heightAt(first, to) - room.r, 0.8), on: -1, turn: 0 };
    gone = new Set();
    stage.dataset.rolling = "";
  };

  const stop = play(stage, (now, dt) => {
    if (still()) return ball ? home() : undefined;
    if (!next) next = now + 1500;
    if (!ball) return void (now > next && go());
    for (let left = dt; left > 0; left -= 1 / 120) step(ball, room!, Math.min(left, 1 / 120));
    const { x, y, on, turn } = ball;
    el.style.transform = `translate(${x - room!.r}px, ${y - room!.r}px) rotate(${turn}rad)`;
    if (on >= 0)
      for (const t of things)
        if (t.row === on && !gone.has(t.slug) && Math.abs(t.x - x) < room!.r * 2.5) {
          gone.add(t.slug);
          onPass(t.slug);
        }
    if (x > room!.width + 60 || x < -60 || y > stage.clientHeight + 200) {
      home();
      next = now + 6500;
    }
  });

  let width = stage.clientWidth;
  const ro = new ResizeObserver(() => {
    if (stage.clientWidth === width) return;
    width = stage.clientWidth;
    home();
    next = performance.now() + 1500;
  });
  ro.observe(stage);
  return () => {
    stop();
    ro.disconnect();
    home();
  };
}
