import { useReducedMotion } from "@roll/brand";
import { ArrowRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { productBySlug, productHref } from "@/lib/marketing";
import { Thing } from "../all-products/things";
import "../all-products/all-products.css";
import { useInView } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";

/** Every product in a sentence anyone understands, in the order they stand. The wide ones have half a row each. */
const CARDS: { slug: string; says: string; wide?: true }[] = [
  { slug: "apps", says: "Puts your website online.", wide: true },
  { slug: "postgres", says: "The database behind your app.", wide: true },
  { slug: "agents", says: "Bots that write your code." },
  { slug: "redis", says: "Remembers things, very fast." },
  { slug: "storage", says: "Keeps your photos and files." },
  { slug: "code", says: "The home of your code.", wide: true },
  { slug: "search", says: "Finds it, typos and all.", wide: true },
  { slug: "previews", says: "Shows a change before it’s live." },
  { slug: "tasks", says: "Does the job every morning." },
  { slug: "secrets", says: "Keeps passwords and keys safe." },
  { slug: "queues", says: "Lines up the work." },
  { slug: "streams", says: "Tells everyone what happened." },
  { slug: "nosql", says: "Holds millions of rows." },
  { slug: "gateway", says: "One AI plan is empty? On to the next.", wide: true },
  { slug: "access", says: "You say what agents may do.", wide: true },
];
/** The order they do their trick in by themselves, so it's never the neighbour's turn. */
const TURN = 7;

/** One card after another does its trick, while nobody points at one. */
function useTurns(moving: boolean) {
  const [turn, setTurn] = useState({ at: 0, on: false });
  useEffect(() => {
    if (!moving) return setTurn((t) => (t.on ? { ...t, on: false } : t));
    const timer = setTimeout(() => setTurn((t) => (t.on ? { at: (t.at + TURN) % CARDS.length, on: false } : { ...t, on: true })), turn.on ? 2200 : 700);
    return () => clearTimeout(timer);
  }, [moving, turn]);
  return turn.on ? CARDS[turn.at].slug : null;
}

/** Everything roll has, each with the thing you'd remember it by (all-products/things.tsx). */
export function Grid() {
  const grid = useRef<HTMLUListElement>(null);
  const inView = useInView(grid);
  const reduced = useReducedMotion();
  const [held, setHeld] = useState<string | null>(null);
  const turn = useTurns(inView && !reduced && !held);
  return (
    <section id="products" className="relative scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-20 sm:py-24`}>
        <div className="grid items-end gap-5 lg:grid-cols-2 lg:gap-16">
          <h2 className={H2}>Everything your app needs, in one place.</h2>
          <div>
            <p className="max-w-xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
              Take one or take them all. An app nobody visits goes to sleep, and <strong className="font-medium text-fg">costs nothing</strong> until the next visit.
            </p>
            <Link href="/products" className="mt-4 inline-flex items-center gap-2 text-[14px] font-medium hover:text-accent">
              All products <ArrowRight className="size-4" strokeWidth={1.5} />
            </Link>
          </div>
        </div>
        <ul ref={grid} className="al-page hn-grid">
          {CARDS.map(({ slug, says, wide }) => {
            const p = productBySlug(slug)!;
            const on = (held ?? turn) === slug;
            return (
              <li key={slug} className={wide && "hn-wide"}>
                <Link
                  href={productHref(slug)} className={`hn-card ${FOCUS}`} data-on={on || undefined}
                  onPointerEnter={(e) => e.pointerType === "mouse" && setHeld(slug)} onPointerLeave={() => setHeld(null)}
                  onFocus={(e) => e.currentTarget.matches(":focus-visible") && setHeld(slug)} onBlur={() => setHeld(null)}
                >
                  <h3>{p.name}{p.status && <small>not yet</small>}</h3>
                  <p>{says}</p>
                  <Thing slug={slug} on={on} />
                </Link>
              </li>
            );
          })}
        </ul>
      </div>
    </section>
  );
}
