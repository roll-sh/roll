import type { CSSProperties, ReactNode } from "react";
import { Link } from "@/components/link";
import { Face } from "@/components/resource/face";
import type { Logo } from "@/lib/logos";
import type { ShotName } from "../shots";
import { AgentSetup } from "../agent-setup";
import { BOTS, type Bot } from "../bots";
import { LiveBot } from "../building/live-bot";
import { Reveal } from "../fx";
import { H2, WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Tour } from "../shot";
import "./plain.css";

/**
 * What the plain product pages are put together from: the landing page's own sections, without its
 * content. A page picks a few, in its own order, and brings what there is to play with itself. How
 * the pages differ, and what goes on which: docs/marketing.md, "The plain product pages".
 */

export const BUTTON = `inline-flex h-11 items-center justify-center gap-2 rounded-lg px-5 text-[14px] font-medium transition motion-safe:active:scale-[0.98] sm:h-12 sm:text-[15px] ${FOCUS}`;
export const MAIN = `${BUTTON} bg-fg text-bg hover:bg-fg/85`;
export const QUIET = `${BUTTON} border border-line-2 bg-panel text-fg hover:border-subtle`;

/** The page's root. `colour` is its kind's (`--kind-*`), which its sections read as `--pl-kind`. */
export function PlainPage({ colour, children }: { colour: string; children: ReactNode }) {
  return (
    <div className="pl-page" style={{ "--pl-kind": colour } as CSSProperties}>
      {children}
    </div>
  );
}

/** The ways in, the same on every page. */
export function Actions({ start = "/dashboard" }: { start?: string }) {
  return (
    <div className="flex flex-wrap justify-center gap-2.5">
      <Link href={start} className={MAIN}>Get started</Link>
      <AgentSetup className={`${QUIET} gap-0! pr-4! pl-2.5!`} />
    </div>
  );
}

/** The first screen: a line in the middle, and under it the page's own scene. `note` is what somebody has to know before they start. */
export function Opening({ title, lede, note, children }: { title: ReactNode; lede: ReactNode; note?: string; children: ReactNode }) {
  return (
    <section className="relative isolate overflow-hidden">
      <div className={`${WRAP} pt-9 text-center sm:pt-[clamp(2.25rem,6svh,5rem)]`}>
        <h1 className="mx-auto text-[clamp(2.5rem,10.5vw,4.25rem)] leading-[1.03] font-semibold tracking-[-0.05em] text-balance lg:text-[min(5.4vw,5rem)]">{title}</h1>
        <p className="mx-auto mt-5 max-w-[40rem] text-[16px] leading-[1.55] text-balance text-muted sm:text-[18px]">{lede}</p>
        <div className="mt-7"><Actions /></div>
        {note && <p className="mx-auto mt-4 max-w-[36rem] text-[13px] leading-relaxed text-balance text-muted">{note}</p>}
      </div>
      {children}
    </section>
  );
}

/**
 * A section after the first: its heading on the left, in the middle, or on the left with `aside`
 * on its right, and what it's about under it. `wide` is the whole width of the window instead of
 * the column's.
 */
export function Part({ title, lede, at = "left", aside, wide, className = "", children }: { title: ReactNode; lede?: ReactNode; at?: "left" | "middle"; aside?: ReactNode; wide?: boolean; className?: string; children: ReactNode }) {
  const middle = at === "middle";
  return (
    <section className={`relative overflow-hidden border-t border-line py-20 sm:py-28 ${className}`}>
      <div className={`${WRAP} ${aside ? "flex flex-col gap-8 lg:flex-row lg:items-end lg:justify-between" : ""}`}>
        <Reveal className={middle ? "mx-auto max-w-[46rem] text-center" : "max-w-[42rem]"}>
          <h2 className={H2}>{title}</h2>
          {lede && <p className="mt-5 max-w-[36rem] text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px] in-[.text-center]:mx-auto in-[.text-center]:text-balance">{lede}</p>}
        </Reveal>
        {aside}
      </div>
      <div className={`mt-10 sm:mt-14 ${wide ? "" : WRAP}`}>{children}</div>
    </section>
  );
}

/** The dashboard itself, with the tour's camera on what's worth a look. */
export function Look({ shot, ...part }: { shot: ShotName; title: ReactNode; lede?: ReactNode; at?: "left" | "middle" }) {
  return (
    <Part {...part}>
      <Reveal delay={100}><Tour pages={[shot]} /></Reveal>
    </Part>
  );
}

/** A row of things to pick from by their logo, like the keys of a machine. */
export function Logos<T extends { name: string; logo: Logo }>({ label, of, at, pick }: { label: string; of: readonly T[]; at: number; pick: (i: number) => void }) {
  return (
    <div role="group" aria-label={label} className="flex flex-wrap gap-2 sm:gap-2.5">
      {of.map(({ name, logo }, i) => (
        <button key={name} type="button" aria-pressed={i === at} onClick={() => pick(i)} className={`pl-logo ${FOCUS}`}>
          <Face kind="service" logo={logo} size={26} />
          <span>{name}</span>
        </button>
      ))}
    </div>
  );
}

const ROW: readonly Bot[] = [BOTS.juno, BOTS.bit, BOTS.otto, BOTS.rex, BOTS.zed, BOTS.clam];

/** The bots coming up from under the page's last line, all of them watching the pointer. */
export function Heads() {
  return (
    <div aria-hidden className="pl-heads">
      {ROW.map((bot) => <LiveBot key={bot.name} seed={bot.seed} color={bot.color} look />)}
    </div>
  );
}

/** The page's last word: a line as big as the first one's, the ways in, and `children` along the bottom. */
export function Ending({ title, lede, above, children }: { title: ReactNode; lede?: ReactNode; above?: ReactNode; children?: ReactNode }) {
  return (
    <section className="relative isolate overflow-hidden border-t border-line">
      <div className={`${WRAP} pt-24 text-center sm:pt-32`}>
        <h2 className="mx-auto text-[clamp(2.5rem,10.5vw,4.25rem)] leading-[1.03] font-semibold tracking-[-0.05em] text-balance lg:text-[min(5.4vw,5rem)]">{title}</h2>
        {lede && <p className="mx-auto mt-5 max-w-[34rem] text-[16px] leading-relaxed text-balance text-muted sm:text-[18px]">{lede}</p>}
        {above}
        <div className="mt-8"><Actions /></div>
      </div>
      {children}
    </section>
  );
}
