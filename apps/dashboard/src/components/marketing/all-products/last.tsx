import { useEffect, useRef, useState, type RefObject } from "react";
import { BOTS } from "../bots";
import type { Head } from "../building/head";
import { LiveBot } from "../building/live-bot";
import { clamp, play, still } from "../building/ticker";
import { WRAP } from "../layout";
import { Actions } from "../plain/kit";
import { G } from "./run";

const TEAM = [BOTS.zed, BOTS.bit, BOTS.juno, BOTS.rex, BOTS.otto, BOTS.clam];
/** Seconds from one head to the next, and from the last one up into the headline. */
const HOP = 0.62;
const UP = 0.95;

/** The page's end: the bots head the ball along, and the last one puts it where the full stop belongs. */
export function Last() {
  const stage = useRef<HTMLElement>(null);
  const dot = useRef<HTMLSpanElement>(null);
  const ball = useRef<HTMLSpanElement>(null);
  const heads = useRef(TEAM.map(() => ({ current: null }) as RefObject<Head | null>)).current;
  const [again, setAgain] = useState(0);

  useEffect(() => {
    const [s, d, b] = [stage.current, dot.current, ball.current];
    if (!s || !d || !b || still()) return;
    const seats = [...s.querySelectorAll<HTMLElement>(".al-team > span")];
    let route: { x: number; y: number }[] = [];
    let begun = 0;
    let hits = -1;
    s.dataset.rolling = "soon";
    const lookAt = (x: number, y: number) =>
      seats.forEach((seat, i) => {
        const head = heads[i].current;
        if (head) head.gaze = { x: clamp((x - seat.offsetLeft - seat.offsetWidth / 2) / 260, -1, 1), y: clamp((y - seat.parentElement!.offsetTop - seat.offsetHeight / 2) / 260, -1, 0.4) };
      });
    const done = () => {
      for (const h of heads) if (h.current) h.current.gaze = null;
      delete s.dataset.rolling;
      stop();
    };
    const stop = play(s, (now) => {
      // Only once the bots can be seen: the headline comes on screen long before them.
      const row = seats[0].parentElement!;
      if (!begun) {
        if (row.getBoundingClientRect().top > window.innerHeight - row.offsetHeight * 0.6) return;
        begun = now + 350;
        const box = s.getBoundingClientRect();
        const to = d.getBoundingClientRect();
        const r = b.offsetWidth / 2;
        const tops = seats.filter((seat) => seat.offsetWidth).map((seat) => ({ x: seat.offsetLeft + seat.offsetWidth / 2, y: row.offsetTop + seat.offsetTop + seat.offsetHeight * 0.1 - r }));
        route = [{ x: -40, y: tops[0].y - 60 }, ...tops, { x: to.left - box.left + to.width / 2, y: to.top - box.top + to.height / 2 }];
      }
      const t = (now - begun) / 1000;
      if (t < 0) return;
      s.dataset.rolling = "";
      const leg = Math.min(route.length - 2, Math.floor(t / HOP));
      const lasts = leg === route.length - 2 ? UP : HOP;
      const u = (t - leg * HOP) / lasts;
      if (u >= 1) return done();
      if (leg > hits + 1) {
        hits = leg - 1;
        const seat = seats.filter((q) => q.offsetWidth)[hits];
        heads[seats.indexOf(seat)].current?.nod();
        seat.animate([{ translate: "0 0" }, { translate: "0 9%", offset: 0.25 }, { translate: "0 -12%", offset: 0.55 }, { translate: "0 0" }], { duration: 420, easing: "ease-out" });
      }
      const [a, z] = [route[leg], route[leg + 1]];
      const s1 = u * lasts;
      const x = a.x + (z.x - a.x) * u;
      const y = a.y + ((z.y - a.y) / lasts - (G * lasts) / 2) * s1 + (G * s1 * s1) / 2;
      b.style.transform = `translate(${x - b.offsetWidth / 2}px, ${y - b.offsetHeight / 2}px) rotate(${x / 14}rad)`;
      lookAt(x, y);
    });
    return done;
  }, [again, heads]);

  return (
    <section ref={stage} className="al-last border-t border-line">
      <div className={`${WRAP} text-center`}>
        <h2>Start with one<span ref={dot} className="al-dot"><span className="sr-only">.</span></span></h2>
        <p>The others are there when you need them.</p>
        <div className="mt-8"><Actions /></div>
      </div>
      <div aria-hidden className="al-team">
        {TEAM.map((bot, i) => (
          <span key={bot.name} onClick={() => setAgain((n) => n + 1)}>
            <LiveBot seed={bot.seed} color={bot.color} look head={heads[i]} />
          </span>
        ))}
      </div>
      <span ref={ball} aria-hidden className="al-ball" />
    </section>
  );
}
