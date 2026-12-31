import type { ReactNode, Ref } from "react";
import { still } from "../building/ticker";

/** A key and its value, on a strip from a label maker. `left` is how much of its time it still has, 0 to 1. */
export function Strip({ name, value, ttl, left, empty = false, ref, children }: { name: string; value?: ReactNode; ttl?: ReactNode; left?: number; empty?: boolean; ref?: Ref<HTMLDivElement>; children?: ReactNode }) {
  return (
    <div ref={ref} className="rd-strip" data-empty={empty || undefined}>
      <span className="rd-key">{name}</span>
      {value !== undefined && <span className="rd-value">{value}</span>}
      {children}
      {ttl !== undefined && <span className="rd-ttl">{ttl}</span>}
      {left !== undefined && !empty && <i aria-hidden className="rd-left" style={{ transform: `scaleX(${Math.min(1, Math.max(0, left)).toFixed(4)})` }} />}
    </div>
  );
}

/** Plays `frames` on `el` once. Without motion, or in a browser that can't, it's over at once. */
export function once(el: Element | null | undefined, frames: Keyframe[], options: KeyframeAnimationOptions): Promise<unknown> {
  if (!el?.animate || still()) return Promise.resolve();
  return el.animate(frames, options).finished.catch(() => {});
}

/** Something was just written on it. */
export const stamp = (el: Element | null | undefined) => void once(el, [{ transform: "translateY(-5px) scale(1.025)" }, { transform: "none" }], { duration: 240, easing: "cubic-bezier(.23,1,.32,1)" });
