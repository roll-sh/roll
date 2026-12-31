import { useReducedMotion } from "@roll/brand";
import { useCallback, useEffect, useRef, useState } from "react";
import { useMarkActions } from "@/components/mark-state";
import { shown } from "@/lib/shown";
import { useInView } from "../in-view";
import { ASLEEP, FIRST, LIVE, ORDERS } from "./orders";

type Playing = {
  order: number;
  step: number;
  /** Somebody picked: it builds that, opens it and waits for them. */
  theirs: boolean;
  /** Counts the times something was built. */
  run: number;
  /** They came back to what was built: it opens at once. */
  visit: boolean;
};

const SECONDS = [2.8, 3, 2.8, 2.6];
const OPEN = 6.5;
const ASLEEP_FOR = 4.5;
/** Left alone for so long, the canvas goes on by itself. */
const LET_BE = 7000;

/**
 * What the first screen is building. By itself it goes from one order to the next, on screen and in
 * a tab that's looked at. A pick is built to the end, and stays open until it's closed.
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
  const [at, setAt] = useState<Playing>({ order: FIRST, step: 0, theirs: false, run: 0, visit: false });
  const [live, setLive] = useState(false);
  const [touched, setTouched] = useState(0);
  const canLive = useRef(false);
  const { order, step, theirs } = at;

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
  const waits = theirs && step >= LIVE;
  const next = useCallback(() => {
    setAt((was) => {
      if (was.theirs && was.step >= LIVE) return was;
      if (was.step === ASLEEP) return { order: (was.order + 1) % ORDERS.length, step: 0, theirs: false, run: was.run + 1, visit: false };
      return { ...was, step: was.step + 1, visit: false };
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
    if (!running || waits || live) return;
    const from = performance.now();
    const timer = setTimeout(next, left.current);
    return () => {
      clearTimeout(timer);
      left.current -= performance.now() - from;
    };
  }, [running, waits, live, at.run, step, theirs, next]);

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
      setAt((was) => ({ order: i, step: reduced ? LIVE : 0, theirs: true, run: was.run + 1, visit: false }));
      if (canLive.current) setLive(true);
    },
    /** Whoever plays with what was built has it to themselves. */
    hold: () => setAt((was) => (was.theirs ? was : { ...was, theirs: true })),
    close: () => {
      setAt((was) => ({ ...was, step: ASLEEP, theirs: true, visit: false }));
      if (canLive.current) setLive(true);
    },
    open: () => {
      setTouched(0);
      if (canLive.current) setLive(true);
      setAt((was) => ({ ...was, step: LIVE, theirs: true, visit: true }));
    },
  };
}
