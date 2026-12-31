import { ArrowRight } from "lucide-react";
import { lazy, Suspense } from "react";
import { Link } from "@/components/link";
import "../all-products/all-products.css";
import { BOTS } from "../bots";
import { Peek } from "../crew-sides";
import { H2, WRAP } from "../layout";
import "./cards/cards.css";

/** The cards and what's drawn on them come with the page's HTML; their code has a file of its own, so it holds nothing up. */
const Cards = lazy(() => import("./cards/cards").then((m) => ({ default: m.Cards })));

/** Everything roll has, each in a picture that says what it's for. The cards go out to the screen's edges, past the page's column. */
export function Grid() {
  return (
    <section id="products" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <Peek bot={BOTS.zed} side="right" className="top-6" />
      <div className={`${WRAP} grid items-end gap-5 pt-16 pb-9 sm:pt-20 lg:grid-cols-2 lg:gap-16`}>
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
      <div className="mx-auto w-full max-w-[116rem] px-5 pb-16 sm:px-8 sm:pb-20 lg:px-12">
        <div className="hc-wrap"><Suspense><Cards /></Suspense></div>
      </div>
    </section>
  );
}
