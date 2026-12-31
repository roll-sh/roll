import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState } from "react";
import { useMarkActions } from "@/components/mark-state";
import { shown } from "@/lib/shown";
import { useInView } from "../in-view";
import { ASLEEP, FIRST, LIVE, ORDERS } from "./orders";

type Playing = {
  order: number;
  step: number;
  /** Somebody picked: it builds that, opens it and waits for them. */
  theirs: boolean;
};

const SECONDS = [2.8, 3, 2.8, 2.6];
const OPEN = 6.5;
const ASLEEP_FOR = 4.5;

/**
 * What the first screen is building. By itself it goes from one order to the next, on screen and in
 * a tab that's looked at. A pick is built to the end, and stays open until it's closed.
 */
export function useOrders() {
  const scene = useRef<HTMLElement>(null);
  const inView = useInView(scene);
  const reduced = useReducedMotion();
  const { play } = useMarkActions();
  const [visible, setVisible] = useState(true);
  const [paused, setPaused] = useState(false);
  const [at, setAt] = useState<Playing>({ order: FIRST, step: 0, theirs: false });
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
  useEffect(() => {
    if (!running || waits) return;
    const seconds = step < LIVE ? SECONDS[step] * (theirs ? 0.72 : 1) : step === LIVE ? OPEN : ASLEEP_FOR;
    const timer = setTimeout(() => {
      if (step === ASLEEP) return setAt({ order: (order + 1) % ORDERS.length, step: 0, theirs: false });
      setAt({ order, step: step + 1, theirs });
      if (step + 1 === LIVE - 1) play([["deploying", 2200]]);
      if (step + 1 === LIVE) play([["success", 1500]]);
    }, seconds * 1000);
    return () => clearTimeout(timer);
  }, [running, waits, order, step, theirs, play]);

  return {
    ...at,
    scene,
    running,
    reduced,
    paused,
    toggle: () => setPaused((was) => !was),
    pick: (i: number) => {
      setPaused(false);
      setAt({ order: i, step: reduced ? LIVE : 0, theirs: true });
    },
    /** Whoever plays with what was built has it to themselves. */
    hold: () => setAt((was) => (was.theirs ? was : { ...was, theirs: true })),
    close: () => setAt((was) => ({ ...was, step: ASLEEP, theirs: true })),
    open: () => setAt((was) => ({ ...was, step: LIVE, theirs: true })),
  };
}
