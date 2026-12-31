import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState, type PointerEvent, type ReactNode } from "react";
import { Link } from "@/components/link";
import { productBySlug, productHref } from "@/lib/marketing";
import { useInView } from "../../in-view";
import { FOCUS } from "../../nav-panels";
import { Back } from "./behind";
import { Agents, Apps, Code, Postgres, Redis } from "./first";
import { ONE, Sheet, WIDE } from "./kit";
import { Access, Gateway, Nosql, Previews, Queues, Search, Secrets, Storage, Streams, Tasks } from "./rest";

type Picture = (props: { on: boolean }) => ReactNode;
/** Every product in a sentence anyone understands, in the order they stand. The wide ones are two columns. */
const CARDS: { slug: string; says: string; picture: Picture; wide?: true }[] = [
  { slug: "apps", says: "Puts your website online.", picture: Apps, wide: true },
  { slug: "postgres", says: "The database behind your app.", picture: Postgres, wide: true },
  { slug: "agents", says: "Bots that write your code.", picture: Agents },
  { slug: "code", says: "The home of your code.", picture: Code, wide: true },
  { slug: "redis", says: "Remembers things, very fast.", picture: Redis },
  { slug: "storage", says: "Keeps your photos and files.", picture: Storage },
  { slug: "previews", says: "Shows a change before it’s live.", picture: Previews },
  { slug: "search", says: "Finds it, typos and all.", picture: Search, wide: true },
  { slug: "gateway", says: "One AI plan is empty? On to the next.", picture: Gateway, wide: true },
  { slug: "tasks", says: "Does the job every morning.", picture: Tasks },
  { slug: "secrets", says: "Keeps passwords and keys safe.", picture: Secrets },
  { slug: "queues", says: "Lines up the work.", picture: Queues },
  { slug: "streams", says: "Tells everyone what happened.", picture: Streams },
  { slug: "nosql", says: "Holds millions of rows.", picture: Nosql },
  { slug: "access", says: "You say what agents may do.", picture: Access },
];
/** The order they do their trick in by themselves, so it's never the neighbour's turn. */
const TURN = 7;

/** One card after another on the screen does its trick, while nobody points at one. */
function useTurns(list: { current: HTMLUListElement | null }, moving: boolean) {
  const [turn, setTurn] = useState({ at: 0, on: false });
  useEffect(() => {
    if (!moving) return setTurn((t) => (t.on ? { ...t, on: false } : t));
    const seen = (i: number) => {
      const r = list.current?.children[i]?.getBoundingClientRect();
      return !r || (r.top + r.height * 0.4 < window.innerHeight && r.bottom - r.height * 0.4 > 0);
    };
    const next = (at: number) => {
      for (let i = 1; i <= CARDS.length; i++) if (seen((at + i * TURN) % CARDS.length)) return (at + i * TURN) % CARDS.length;
      return at;
    };
    const timer = setTimeout(() => setTurn((t) => (t.on ? { ...t, on: false } : { at: next(t.at), on: true })), turn.on ? 3400 : 500);
    return () => clearTimeout(timer);
  }, [list, moving, turn]);
  return turn.on ? CARDS[turn.at].slug : null;
}

/** The edges near the pointer light up, its neighbours' too. Only the lights themselves are told where it is. */
function light(e: PointerEvent<HTMLUListElement>) {
  const lights = [...e.currentTarget.querySelectorAll<HTMLElement>(".hc-light")];
  const places = lights.map((l) => l.getBoundingClientRect());
  lights.forEach((l, i) => {
    l.style.setProperty("--mx", `${Math.round(e.clientX - places[i].left)}px`);
    l.style.setProperty("--my", `${Math.round(e.clientY - places[i].top)}px`);
  });
}

export function Cards() {
  const list = useRef<HTMLUListElement>(null);
  const inView = useInView(list);
  // What's behind is many small shapes: drawn in the browser on the way there, not sent with the page.
  const near = useInView(list, "1500px 0px");
  const [behind, setBehind] = useState(false);
  useEffect(() => {
    if (near) setBehind(true);
  }, [near]);
  const reduced = useReducedMotion();
  const [held, setHeld] = useState<string | null>(null);
  const turn = useTurns(list, inView && !reduced && !held);
  return (
    <ul ref={list} className="al-page hc-grid" onPointerMove={light}>
      {CARDS.map(({ slug, says, picture: Picture, wide }) => {
        const p = productBySlug(slug)!;
        const on = (held ?? turn) === slug;
        const size = wide ? WIDE : ONE;
        return (
          <li key={slug} className={wide && "hc-wide"} data-slug={slug}>
            <Link
              href={productHref(slug)} className={`hc-card ${FOCUS}`} data-on={on || undefined}
              onPointerEnter={(e) => e.pointerType === "mouse" && setHeld(slug)} onPointerLeave={() => setHeld(null)}
              onFocus={(e) => e.currentTarget.matches(":focus-visible") && setHeld(slug)} onBlur={() => setHeld(null)}
            >
              <h3>{p.name}{p.status && <small>not yet</small>}</h3>
              <p>{says}</p>
              <span aria-hidden className="hc-sheet">
                <Sheet.Provider value={size}>
                  {behind && <Back slug={slug} />}
                  <Picture on={on} />
                </Sheet.Provider>
              </span>
            </Link>
            <span aria-hidden className="hc-light" />
          </li>
        );
      })}
    </ul>
  );
}
