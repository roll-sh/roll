import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Positions } from "./geometry";

const still: readonly string[] = [];
const pick = (all: Positions, ids: readonly string[]): Positions => Object.fromEntries(ids.filter((id) => all[id]).map((id) => [id, all[id]]));

/**
 * Where every card is drawn: where it's kept (`base`), except while it's held or on its way. Whatever moves
 * a card, this pointer's drop, somebody else, or a move that couldn't be saved, it glides there from
 * where it is.
 */
export function usePlaces(base: Positions, reduce: boolean) {
  const [own, setOwn] = useState<Positions>({});
  const at = useMemo(() => Object.fromEntries(Object.keys(base).map((id) => [id, own[id] ?? base[id]])), [base, own]);
  /** The cards on their way somewhere: lines find their way round the others once they're there. */
  const [moving, setMoving] = useState(still);
  const drawn = useRef(at);
  /** Where a glide under way ends. */
  const goal = useRef<Positions>({});
  const held = useRef(still);
  const frame = useRef(0);
  useEffect(() => () => cancelAnimationFrame(frame.current), []);

  function glide(to: Positions, duration = 240) {
    cancelAnimationFrame(frame.current);
    const from = drawn.current;
    const all = Object.fromEntries(Object.entries({ ...goal.current, ...to }).filter(([id]) => from[id]));
    const ids = Object.keys(all);
    const arrive = () => {
      goal.current = {};
      setOwn((o) => Object.fromEntries(Object.entries(o).filter(([id]) => !all[id])));
      setMoving(still);
    };
    if (reduce || !ids.some((id) => Math.hypot(all[id].x - from[id].x, all[id].y - from[id].y) > 0.5)) return arrive();
    goal.current = all;
    setOwn((o) => ({ ...o, ...pick(from, ids) }));
    setMoving(ids);
    const start = performance.now();
    const step = (time: number) => {
      const t = Math.max(0, Math.min(1, (time - start) / duration));
      if (t === 1) return arrive();
      const left = (1 - t) ** 3;
      setOwn((o) => ({ ...o, ...Object.fromEntries(ids.map((id) => [id, { x: all[id].x + (from[id].x - all[id].x) * left, y: all[id].y + (from[id].y - all[id].y) * left }])) }));
      frame.current = requestAnimationFrame(step);
    };
    frame.current = requestAnimationFrame(step);
  }
  const gliding = useRef(glide);
  gliding.current = glide;

  useLayoutEffect(() => {
    const was = drawn.current;
    const to = Object.entries(base).filter(([id, p]) => {
      const now = goal.current[id] ?? was[id];
      return now && !held.current.includes(id) && Math.hypot(now.x - p.x, now.y - p.y) > 1;
    });
    if (to.length) gliding.current(Object.fromEntries(to), 320);
  }, [base]);
  useLayoutEffect(() => {
    drawn.current = at;
  }, [at]);

  return {
    at,
    moving,
    /** Taken hold of: they go with the pointer until they're let go. */
    hold(ids: readonly string[]) {
      cancelAnimationFrame(frame.current);
      const ends = goal.current;
      goal.current = {};
      held.current = ids;
      setOwn((o) => ({ ...o, ...ends, ...pick(drawn.current, ids) }));
      setMoving(ids);
    },
    drag: (to: Positions) => setOwn((o) => ({ ...o, ...to })),
    /** Let go: they glide to where they're kept from now on. */
    release(to: Positions) {
      held.current = still;
      drawn.current = { ...drawn.current };
      glide(to, 200);
    },
  };
}
