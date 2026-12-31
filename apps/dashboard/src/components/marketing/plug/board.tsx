import { useEffect, useLayoutEffect, useRef, type CSSProperties } from "react";
import { botFace } from "@/lib/bot-face";
import type { BotColor } from "@/lib/bot-color";
import type { Head } from "../building/head";
import { LiveBot } from "../building/live-bot";
import { clamp, play, pointer, still } from "../building/ticker";
import { WRAP } from "../layout";
import { nth, ranked, rankOf, RIVALS, useDb, type Keys, type Player } from "./keys";
import { once } from "./strip";

const BOTS: Record<(typeof RIVALS)[number], { name: string; seed: string; color: BotColor }> = {
  juno: { name: "Juno", seed: "shape_rabbit_tall", color: "pink" },
  bit: { name: "Bit", seed: "shape_pixel_round", color: "green" },
  nova: { name: "Nova", seed: "shape_screen_dot", color: "blue" },
  zed: { name: "Zed", seed: "shape_saucer_tall", color: "violet" },
  rex: { name: "Rex", seed: "shape_crown_tall", color: "yellow" },
};
const PLAYERS: readonly Player[] = [...RIVALS, "you"];
/** How much of a head shows over its plate: down to under its eyes. */
const PEEK = Object.fromEntries(RIVALS.map((id) => [id, Math.max(...botFace(`bot:${BOTS[id].seed}`, 100).eyes.map((e) => e.y + e.h)) + 0.09]));

/** Once, if nobody touches it, Bit climbs past Nova: seconds until each of its moves. */
const CLIMB = [1.6, 0.7, 0.7, 0.7, 0.7];
/** The bots score back only while somebody plays: this long after a click. */
const PLAYING = 7000;

/** One plate: how far it still is from its place, and how high it's lifted off the wall. */
class Body {
  x = 0;
  y = 0;
  vx = 0;
  vy = 0;
  lift = 0;
  climbs = false;
  hop = 0;
  hopV = 0;
  /** Its place, as it was last laid out. */
  left = 0;
  top = 0;
}

/** A sorted set as a scoreboard screwed to the wall. Every click is ten points. */
export function Board({ keys }: { keys: Keys }) {
  const { scores, name } = useDb(keys);
  const rack = useRef<HTMLUListElement>(null);
  const rows = useRef(new Map<Player, HTMLElement>());
  const bodies = useRef(new Map(PLAYERS.map((id) => [id, new Body()])));
  const heads = useRef(new Map(RIVALS.map((id) => [id, { current: null as Head | null }])));
  const clicked = useRef(0);
  const order = ranked(scores);
  const places = order.join();
  const before = useRef(order);

  // A plate that changed its place starts from where it was.
  useLayoutEffect(() => {
    const was = before.current;
    const now = places.split(",") as Player[];
    before.current = now;
    for (const [id, el] of rows.current) {
      const b = bodies.current.get(id)!;
      const { offsetLeft, offsetTop } = el;
      const move = now.indexOf(id) - was.indexOf(id);
      if (move && !still()) {
        b.x += b.left - offsetLeft;
        b.y += b.top - offsetTop;
        el.style.transform = `translate3d(${b.x}px,${b.y}px,0)`;
      }
      b.left = offsetLeft;
      b.top = offsetTop;
      if (move < 0) b.climbs = true;
      if (id === "you" || !move) continue;
      const head = heads.current.get(id)?.current;
      if (move < 0) head?.nod();
      else head?.shake();
    }
  }, [places]);

  useEffect(() => {
    let shown = 0;
    let wait = CLIMB[0];
    let answer = 0;
    const score = (id: Player) => keys.write({ scores: { ...keys.db.scores, [id]: keys.db.scores[id] + 10 } });
    return play(rack.current!, (now, dt) => {
      if (still()) return;
      if (!clicked.current && shown < CLIMB.length) {
        wait -= dt;
        if (wait < 0) {
          score("bit");
          wait = CLIMB[++shown];
        }
      } else if (now - clicked.current < PLAYING) {
        answer -= dt;
        if (answer < 0) {
          answer = 2.1 + Math.random() * 2.6;
          const id = RIVALS[Math.floor(Math.random() * RIVALS.length)];
          if (keys.db.scores[id] < keys.db.scores.you + 140) score(id);
          bodies.current.get(id)!.hopV = -110;
        }
      }
      const you = rows.current.get("you")!.getBoundingClientRect();
      for (const [id, el] of rows.current) {
        const b = bodies.current.get(id)!;
        const [k, c] = b.climbs ? [150, 19] : [120, 20];
        b.vx += (-b.x * k - b.vx * c) * dt;
        b.vy += (-b.y * k - b.vy * c) * dt;
        b.x += b.vx * dt;
        b.y += b.vy * dt;
        if (Math.abs(b.y) < 6) b.climbs = false;
        b.lift += ((b.climbs ? 1 : 0) - b.lift) * Math.min(1, dt * (b.climbs ? 14 : 8));
        el.style.transform = `translate3d(${b.x.toFixed(1)}px,${b.y.toFixed(1)}px,0) scale(${(1 + b.lift * 0.045).toFixed(4)})`;
        el.style.setProperty("--lift", b.lift.toFixed(3));
        el.style.zIndex = b.lift > 0.12 ? "20" : "";
        if (id === "you") continue;
        b.hopV += (-b.hop * 520 - b.hopV * 15) * dt;
        b.hop += b.hopV * dt;
        el.style.setProperty("--hop", `${b.hop.toFixed(1)}px`);
        // They watch you climb, or your pointer when it's near.
        const head = heads.current.get(id)?.current;
        if (!head) continue;
        const r = el.getBoundingClientRect();
        const [hx, hy] = [r.right - 138, r.top];
        const near = pointer.x !== null && pointer.y !== null && Math.hypot(pointer.x - hx, pointer.y - hy) < 320;
        const [dx, dy] = near ? [pointer.x! - hx, pointer.y! - hy] : [you.left + you.width / 2 - hx, you.top + 40 - hy];
        const far = Math.hypot(dx, dy) || 1;
        head.gaze = { x: clamp(dx / far, -1, 1) * 0.9, y: clamp(dy / far, -1, 1) * 0.8 };
      }
    });
  }, [keys]);

  const click = () => {
    clicked.current = performance.now();
    const you = bodies.current.get("you")!;
    const was = rankOf(keys.db.scores);
    you.lift = 1;
    keys.write({ scores: { ...keys.db.scores, you: keys.db.scores.you + 10 } });
    if (was > 1 && rankOf(keys.db.scores) === 1) for (const id of RIVALS) bodies.current.get(id)!.hopV = -190;
    const row = rows.current.get("you")!;
    const plus = document.createElement("span");
    Object.assign(plus, { className: "rd-plus", textContent: "+10", ariaHidden: "true" });
    row.append(plus);
    void once(plus, [{ transform: "none", opacity: 1 }, { transform: "translateY(-54px)", opacity: 0 }], { duration: 700, easing: "cubic-bezier(.23,1,.32,1)" }).then(() => plus.remove());
  };

  const you = name.trim() || "You";
  return (
    <section className="rd-board" aria-labelledby="redis-board">
      <div className={`${WRAP} rd-boardin`}>
        <h2 id="redis-board">
          Click your <br />
          way up.
        </h2>
        <ul ref={rack} className="rd-rack">
          {PLAYERS.map((id) => {
            const at = order.indexOf(id);
            const face = (
              <>
                <span className="rd-rank">{at + 1}</span>
                <span className="rd-who">{id === "you" ? you : BOTS[id].name}</span>
                {id === "you" && scores.you === 0 && <span className="rd-hint">click me</span>}
                <span className="rd-score">{scores[id]}</span>
              </>
            );
            return (
              <li
                key={id}
                ref={(el) => {
                  if (el) rows.current.set(id, el);
                  else rows.current.delete(id);
                }}
                className="rd-row"
                style={{ "--i": at } as CSSProperties}
              >
                {id === "you" ? (
                  <button type="button" className="rd-plate" onClick={click} aria-label={`${you}: ${scores.you} points, ${nth(at + 1)}. Add ten.`}>
                    {face}
                  </button>
                ) : (
                  <>
                    <span className="rd-peek" style={{ "--peek": PEEK[id] } as CSSProperties}>
                      <LiveBot seed={BOTS[id].seed} color={BOTS[id].color} look head={heads.current.get(id)} className="rd-bot" />
                    </span>
                    <div className="rd-plate">{face}</div>
                  </>
                )}
              </li>
            );
          })}
        </ul>
        <p className="rd-why">This is a sorted set. A score lands in its place the moment it's written, so you ask for the top ten and never sort anything yourself.</p>
      </div>
    </section>
  );
}
