import { useReducedMotion } from "@roll/brand";
import { useCallback, useEffect, useRef, useState } from "react";
import { useMarkActions } from "@/components/mark-state";
import { shown } from "@/lib/shown";
import { useInView } from "../in-view";
import { ASLEEP, FIRST, LIVE, ORDERS } from "./orders";

type Playing = {
  order: number;
  step: number;
  /** Somebody picked it. */
  theirs: boolean;
  /** Counts the times something was built. */
  run: number;
  /** Somebody has its website open: it waits for them. */
  open: boolean;
};

const SECONDS = [2.8, 3, 2.8, 2.6];
const OPEN = 6.5;
const ASLEEP_FOR = 4.5;
/** Left alone for so long, the canvas goes on by itself. */
const LET_BE = 7000;

/**
 * What the first screen is building. By itself it goes from one order to the next, on screen and in
 * a tab that's looked at. A pick is built at once, and it goes on from
 * there. The website only opens when somebody asks for it, and it all waits until it's closed.
 *
 * It starts with pictures on a timer. Once the live canvas is there (`ready`) it takes over at the end of
 * a step, and says itself when one is over (`next`).
 */
export function useOrders() {
  const scene = useRef<HTMLElement>(null);
  const inView = useInView(scene);
  const reduced = useReducedMotion();
  const { play } = useMarkActions();
  const [visible, setVisible] = useState(true);
  const [paused, setPaused] = useState(false);
  const [at, setAt] = useState<Playing>({ order: FIRST, step: 0, theirs: false, run: 0, open: false });
  const [live, setLive] = useState(false);
  const [touched, setTouched] = useState(0);
  const canLive = useRef(false);
  const { order, step, theirs, open } = at;

  useEffect(() => {
    const change = () => setVisible(shown());
    change();
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);

  // Reduced motion shows what was built, and a pick goes straight there.
  useEffect(() => {
    if (reduced) setAt((was) => (was.step < LIVE ? { ...was, step: LIVE } : was));
  }, [reduced, order]);

  const running = inView && visible && !paused && !reduced;
  const next = useCallback(() => {
    setAt((was) => {
      if (was.open) return was;
      if (was.step === ASLEEP) return { order: (was.order + 1) % ORDERS.length, step: 0, theirs: false, run: was.run + 1, open: false };
      return { ...was, step: was.step + 1 };
    });
    if (canLive.current) setLive(true);
  }, []);
  useEffect(() => {
    if (reduced) return;
    if (step === LIVE - 1) play([["deploying", 2200]]);
    if (step === LIVE) play([["success", 1500]]);
  }, [step, reduced, play]);

  // A pause keeps what was left of the picture.
  const left = useRef(0);
  useEffect(() => {
    left.current = (step < LIVE ? SECONDS[step] * (theirs ? 0.72 : 1) : step === LIVE ? OPEN : ASLEEP_FOR) * 1000;
  }, [at.run, step, theirs]);
  useEffect(() => {
    if (!running || open || live) return;
    const from = performance.now();
    const timer = setTimeout(next, left.current);
    return () => {
      clearTimeout(timer);
      left.current -= performance.now() - from;
    };
  }, [running, open, live, at.run, step, theirs, next]);

  useEffect(() => {
    if (!touched) return;
    const timer = setTimeout(() => setTouched(0), LET_BE);
    return () => clearTimeout(timer);
  }, [touched]);

  return {
    ...at,
    scene,
    running,
    reduced,
    paused: paused || touched > 0,
    live,
    touched: touched > 0,
    next,
    ready: useCallback(() => void (canLive.current = true), []),
    /** It didn't work out: the pictures go on. */
    fail: useCallback(() => {
      canLive.current = false;
      setLive(false);
    }, []),
    touch: useCallback(() => setTouched((n) => n + 1), []),
    toggle: () => {
      if (!touched) setPaused((was) => !was);
      setTouched(0);
    },
    pick: (i: number) => {
      setPaused(false);
      setTouched(0);
      setAt((was) => ({ order: i, step: reduced ? LIVE : 0, theirs: true, run: was.run + 1, open: false }));
      if (canLive.current) setLive(true);
    },
    /** Whoever plays with what was built has it to themselves. */
    visit: () => {
      setTouched(0);
      setAt((was) => ({ ...was, step: LIVE, open: true }));
      if (canLive.current) setLive(true);
    },
    /** Nobody is on it any more, so it goes to sleep. */
    close: () => {
      setAt((was) => ({ ...was, step: ASLEEP, open: false }));
      if (canLive.current) setLive(true);
    },
  };
}
