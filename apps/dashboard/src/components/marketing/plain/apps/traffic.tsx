import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { clamp, paint } from "../../building/ticker";
import { APPS_FREE_USD } from "@/lib/marketing";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { DAYS, dollars, FULL, HOURS, month, SLOTS, WEEKS } from "./visits";
import { Walk } from "./walk";

/** A week of visitors to draw with your finger, and what a month of it costs. */
export function Traffic() {
  const scene = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const walk = useRef<Walk>(null);
  const [week, setWeek] = useState<readonly number[]>(WEEKS[0].week);
  const [at, setAt] = useState(0);
  const last = useRef(-1);
  const cost = month(week);
  const awake = month(week, 1);

  useEffect(() => {
    const w = new Walk(box.current!, canvas.current!, WEEKS[0].week);
    walk.current = w;
    return () => w.stop();
  }, []);
  useEffect(() => {
    if (walk.current) walk.current.week = week;
    paint();
  }, [week]);

  const set = (from: number, to: number, people: number) =>
    setWeek((was) => was.map((p, i) => (i >= Math.min(from, to) && i <= Math.max(from, to) ? people : p)));
  const draw = (e: PointerEvent) => {
    const r = box.current!.getBoundingClientRect();
    const slot = clamp(Math.floor(((e.clientX - r.left) / r.width) * SLOTS), 0, SLOTS - 1);
    const tall = r.height - Walk.size(r.width) - 6;
    const people = Math.round(clamp((r.bottom - e.clientY) / tall, 0, 1) * FULL);
    set(last.current < 0 ? slot : last.current, slot, people < 6 ? 0 : people);
    last.current = slot;
    if (walk.current) walk.current.touched = slot;
    setAt(slot);
  };
  const up = () => {
    last.current = -1;
    if (walk.current) walk.current.touched = -1;
  };
  const key = (e: KeyboardEvent) => {
    const by = { ArrowUp: 10, ArrowDown: -10 }[e.key];
    const move = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (!by && !move) return;
    e.preventDefault();
    if (move) setAt(clamp(at + move, 0, SLOTS - 1));
    if (by) set(at, at, clamp(Math.round((week[at] + by) / 10) * 10, 0, FULL));
  };

  // By itself it only shows that the week can be changed.
  const script = useScript();
  useByItself(scene, 2600, () => {
    script.start(async (wait) => {
      for (let i = 32; i < 40; i++) {
        set(i, i, WEEKS[2].week[i - 8]);
        await wait(70);
      }
    });
  }, () => script.stop());

  const hour = (at * HOURS) % 24;
  return (
    <Part
      title="Draw a week. See what it costs."
      lede="You pay for the hours somebody is there. Ten minutes after the last visitor the app goes to sleep, and sleeping is free."
      aside={
        <p className="pl-cost">
          <b className="tabular-nums" aria-live="polite">{dollars(cost)}</b>
          <span>a month {awake > cost && <s className="tabular-nums">{dollars(awake)} if it never slept</s>}</span>
        </p>
      }
    >
      <div ref={scene}>
        <div role="group" aria-label="A week to start from" className="pl-weeks">
          {WEEKS.map((w) => (
            <button key={w.name} type="button" aria-pressed={w.week.every((p, i) => p === week[i])} onClick={() => setWeek(w.week)} className={FOCUS}>{w.name}</button>
          ))}
          <span>or draw your own</span>
        </div>
        <div
          ref={box} role="slider" tabIndex={0} aria-orientation="vertical" aria-label={`People at once, ${DAYS[Math.floor((at * HOURS) / 24)]} ${String(hour).padStart(2, "0")}:00`}
          aria-valuemin={0} aria-valuemax={FULL} aria-valuenow={Math.round(week[at])}
          onKeyDown={key} className={`pl-traffic ${FOCUS}`}
          onPointerDown={(e) => (e.currentTarget.setPointerCapture?.(e.pointerId), draw(e))}
          onPointerMove={(e) => last.current >= 0 && draw(e)}
          onPointerUp={up} onPointerCancel={up}
        >
          <canvas ref={canvas} />
        </div>
        <ul aria-hidden className="pl-week-days">{DAYS.map((d) => <li key={d}>{d}</li>)}</ul>
        <p className="mt-8 max-w-[44rem] text-[14px] leading-relaxed text-pretty text-muted">
          {cost > APPS_FREE_USD
            ? `There’s no bill for apps yet. Every account has $${APPS_FREE_USD} of them a month for free, so this week’s would be paused before the month is over.`
            : `There’s no bill for apps yet. Every account has $${APPS_FREE_USD} of them a month for free, and this fits in it.`}
          {" "}Waking up takes about 25 seconds, so the first visitor after a quiet spell waits. Don’t want that? Keep one running.
        </p>
      </div>
    </Part>
  );
}
