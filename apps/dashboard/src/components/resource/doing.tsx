import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { lookAgain, NoAnswer } from "@/lib/in-time";
import { Meanwhile } from "@/lib/only-mine";

/**
 * A change that's on its way, as every kind says it: what's being done and since when, or why it wasn't. It
 * takes as long as it takes. When its answer is lost nobody knows whether it happened, so the way on is a look
 * at what's there (`look`), and never the same change once more.
 */
export type Doing = { says: string; from: number; failed?: undefined } | ({ says?: undefined; failed: string } & Next);
type Next = { /** Left out when trying again would do it twice. */ again?: () => void; look?: boolean };

export const begun = (says: string): Doing => ({ says, from: performance.now() });
/** How it went wrong. `again` tries it once more, `see` reads what's there now. */
export const wrong = (e: unknown, says: string, again: () => void, see: () => void): Doing => (noAgain(e) ? { failed: e.message, again: see, look: true } : { failed: says, again });

/** Nobody knows whether it happened, or somebody else was there first: the same change again is no way on. */
const noAgain = (e: unknown): e is Error => e instanceof Meanwhile || (e instanceof NoAnswer && !e.reads);
/** Why a control's change wasn't saved, and the way on. */
export type Refusal = { why: string; again: () => void; look?: boolean };
export const refusal = (e: unknown, why: string, again: () => void): Refusal => (noAgain(e) ? { why: e.message, again: lookAgain, look: true } : { why, again });
/** The same error in better words. One like that stays as it is. */
export const reworded = (e: unknown, words: string) => (noAgain(e) ? e : new Error(words));

export const nextOf = ({ look }: { look?: boolean }) => (look ? "Look again" : "Try again");
export const Again = ({ of, className }: { of: Next; className?: string }): ReactNode =>
  of.again && (
    <button type="button" className={className} onClick={of.again}>
      {nextOf(of)}
    </button>
  );

/** From here on it's said that it still goes on, and for how long it has. */
export const LONG = 15_000;
export function useLate(from: number | undefined) {
  const [late, be] = useState(false);
  useEffect(() => {
    const left = from === undefined ? Infinity : from + LONG - performance.now();
    be(left <= 0);
    if (left <= 0 || from === undefined) return;
    const id = setTimeout(be, left, true);
    return () => clearTimeout(id);
  }, [from]);
  return late;
}
const spent = (s: number) => (s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`);
/** "Restoring", and once that takes long "Still restoring, 23 s". */
export function Still({ says, from }: { says: string; from: number }) {
  const late = useLate(from);
  return late ? (
    <>
      Still {says.charAt(0).toLowerCase() + says.slice(1)}
      <Seconds from={from} />
    </>
  ) : (
    says
  );
}
/** Written without React, and not read out each second. */
function Seconds({ from }: { from: number }) {
  const text = useRef<HTMLSpanElement>(null);
  // (Its end runs before the ref is cleared; an effect's comes after, with a tick in between.)
  useLayoutEffect(() => {
    const tell = () => (text.current!.textContent = `, ${spent(Math.floor((performance.now() - from) / 1000))}`);
    tell();
    const id = setInterval(tell, 1000);
    return () => clearInterval(id);
  }, [from]);
  return <span ref={text} className="rp-seconds" aria-hidden />;
}
