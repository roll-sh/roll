import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import "./settings.css";

type Props = {
  /** Every size there is, the smallest first. */
  sizes: readonly number[];
  min: number;
  max: number;
  /** Where it stands. */
  now?: number;
  /** "CU". */
  unit: string;
  /** While somebody drags, before it's set. */
  onMove?: (range: readonly [number, number] | null) => void;
  /** A promise keeps it where it was put until that's settled, as while somebody is asked whether they're sure. */
  onChange: (min: number, max: number) => void | Promise<unknown>;
};
type Range = readonly [number, number];

/** How small and how big something may be, each size a bar: press one and the nearer end comes to it, or drag. */
export function SizeRange({ sizes, min, max, now, unit, onMove, onChange }: Props) {
  const set: Range = [Math.max(0, sizes.indexOf(min)), Math.max(0, sizes.indexOf(max))];
  const [held, hold] = useState<Range | null>(null);
  const [low, high] = held ?? set;
  const box = useRef<HTMLDivElement>(null);
  /** The end that stays while the other one is dragged. */
  const stays = useRef<number | null>(null);
  const soon = useRef<ReturnType<typeof setTimeout>>(undefined);
  const asking = useRef(false);
  useEffect(() => () => clearTimeout(soon.current), []);

  const show = (next: Range | null) => {
    hold(next);
    onMove?.(next && [sizes[next[0]], sizes[next[1]]]);
  };
  const done = (next: Range | null) => {
    if (asking.current) return;
    clearTimeout(soon.current);
    stays.current = null;
    const asked = next && (next[0] !== set[0] || next[1] !== set[1]) && onChange(sizes[next[0]], sizes[next[1]]);
    if (!asked) return show(null);
    asking.current = true;
    void asked.finally(() => {
      asking.current = false;
      show(null);
    });
  };
  const under = (e: PointerEvent) => {
    const { left, width } = box.current!.getBoundingClientRect();
    return Math.max(0, Math.min(sizes.length - 1, Math.floor(((e.clientX - left) / width) * sizes.length)));
  };
  const drag = (e: PointerEvent) => {
    const [stay, i] = [stays.current!, under(e)];
    if (Math.min(stay, i) !== low || Math.max(stay, i) !== high) show([Math.min(stay, i), Math.max(stay, i)]);
  };
  const keys = (end: 0 | 1) => (e: KeyboardEvent) => {
    const by = { ArrowRight: 1, ArrowUp: 1, ArrowLeft: -1, ArrowDown: -1, Home: -sizes.length, End: sizes.length }[e.key];
    if (e.key === "Enter") {
      // Or the same press answers what's asked next.
      e.preventDefault();
      return done(held);
    }
    if (e.key === "Escape" && held) {
      e.preventDefault();
      e.stopPropagation();
      return done(null);
    }
    if (!by) return;
    e.preventDefault();
    const next: Range = end ? [low, Math.max(low, Math.min(sizes.length - 1, high + by))] : [Math.max(0, Math.min(high, low + by)), high];
    show(next);
    // Set once they've stopped pressing.
    clearTimeout(soon.current);
    soon.current = setTimeout(() => done(next), 900);
  };
  return (
    <div
      ref={box}
      className="ls-sizes"
      data-held={held ? "" : undefined}
      onPointerDown={(e) => {
        if (e.button) return;
        const i = under(e);
        stays.current = i - low < high - i ? high : low;
        e.currentTarget.setPointerCapture(e.pointerId);
        drag(e);
      }}
      onPointerMove={(e) => stays.current !== null && drag(e)}
      onPointerUp={() => stays.current !== null && done(held)}
      onPointerCancel={() => done(null)}
    >
      {sizes.map((size, i) => (
        <div key={size} data-in={(i >= low && i <= high) || undefined} data-end={i === low || i === high || undefined} data-now={size === now || undefined}>
          <i style={{ height: 10 + (54 * i) / (sizes.length - 1) }} />
          <span>{size}</span>
        </div>
      ))}
      {([0, 1] as const).map((end) => (
        <b
          key={end}
          role="slider"
          tabIndex={0}
          aria-label={end ? "Largest" : "Smallest"}
          aria-valuemin={sizes[end ? low : 0]}
          aria-valuemax={sizes[end ? sizes.length - 1 : high]}
          aria-valuenow={sizes[end ? high : low]}
          aria-valuetext={`${sizes[end ? high : low]} ${unit}`}
          style={{ left: `${((end ? high : low) / sizes.length) * 100}%`, width: `${100 / sizes.length}%` }}
          onKeyDown={keys(end)}
          onBlur={() => stays.current === null && held && done(held)}
        />
      ))}
    </div>
  );
}
