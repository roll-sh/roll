import { useReducedMotion } from "@roll/brand";
import { ArrowRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { productBySlug, productHref } from "@/lib/marketing";
import { FOR } from "../all-products/need";
import { Thing } from "../all-products/things";
import "../all-products/all-products.css";
import { useInView } from "../in-view";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";

/** Five to a row on a wide screen. Beside and under each other they differ in shape and in colour. */
const ALL = ["apps", "postgres", "agents", "redis", "storage", "search", "code", "tasks", "secrets", "streams", "queues", "previews", "nosql", "gateway", "access"];
/** The order they do their trick in by themselves, so it's never the neighbour's turn. */
const TURN = 7;

/** One card after another does its trick, while nobody points at one. */
function useTurns(moving: boolean) {
  const [turn, setTurn] = useState({ at: 0, on: false });
  useEffect(() => {
    if (!moving) return setTurn((t) => (t.on ? { ...t, on: false } : t));
    const timer = setTimeout(() => setTurn((t) => (t.on ? { at: (t.at + TURN) % ALL.length, on: false } : { ...t, on: true })), turn.on ? 2200 : 700);
    return () => clearTimeout(timer);
  }, [moving, turn]);
  return turn.on ? ALL[turn.at] : null;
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
          {ALL.map((slug) => {
            const p = productBySlug(slug)!;
            const on = (held ?? turn) === slug;
            return (
              <li key={slug}>
                <Link
                  href={productHref(slug)} className={`hn-card ${FOCUS}`} data-on={on || undefined}
                  onPointerEnter={(e) => e.pointerType === "mouse" && setHeld(slug)} onPointerLeave={() => setHeld(null)}
                  onFocus={(e) => e.currentTarget.matches(":focus-visible") && setHeld(slug)} onBlur={() => setHeld(null)}
                >
                  <h3>{p.name}{p.status && <small>not yet</small>}</h3>
                  <p>{FOR[slug]}</p>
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
