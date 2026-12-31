import { useReducedMotion } from "@roll/brand";
import { Lock } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties, type PointerEvent } from "react";
import { BOTS } from "../../bots";
import type { Head } from "../../building/head";
import { LiveBot } from "../../building/live-bot";
import { WRAP } from "../../layout";
import { useByItself, useScript } from "../../secrets-page/script";
import { LIVE, PREVIEW, Town } from "./kino";

/** One window with a cinema's website in it twice: the one people see, and over it the change, as far as it's been slid open. */
export function Slide() {
  const scene = useRef<HTMLElement>(null);
  const page = useRef<HTMLDivElement>(null);
  const giant = useRef<Head>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [at, setAt] = useState(50);
  const [held, setHeld] = useState(false);

  useByItself(
    scene,
    1500,
    () =>
      script.start(async (wait) => {
        setAt(94);
        await wait(2300);
        setAt(6);
        await wait(2600);
        setAt(50);
      }),
    () => script.stop(),
    0.35,
  );
  // The giant watches the line go by.
  useEffect(() => {
    if (giant.current) giant.current.gaze = held ? { x: (at - 50) / 50, y: 0.35 } : null;
  }, [at, held]);

  const slide = (e: PointerEvent) => {
    const r = page.current!.getBoundingClientRect();
    setAt(Math.round(Math.min(100, Math.max(0, ((e.clientX - r.left) / r.width) * 100))));
  };

  return (
    <figure ref={scene} className={`${WRAP} pl-pv-slide`}>
      <div className="pl-pv-window" data-held={held || reduced || undefined} style={{ "--pl-pv-at": `${at}%` } as CSSProperties}>
        <div aria-hidden className="pl-pv-bar">
          <p><Lock strokeWidth={2} />{LIVE}<span>What people see</span></p>
          <p><span>The change</span><Lock strokeWidth={2} />{PREVIEW}</p>
        </div>
        <div
          ref={page}
          className="pl-pv-page"
          onPointerDown={(e) => {
            if (e.button) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            setHeld(true);
            slide(e);
          }}
          onPointerMove={(e) => held && slide(e)}
          onPointerUp={() => setHeld(false)}
          onPointerCancel={() => setHeld(false)}
        >
          <div aria-hidden className="pl-pv-art">
            <b className="pl-pv-letters">CLAM</b>
            <div className="pl-pv-old pl-pv-ground" />
            <LiveBot seed={BOTS.clam.seed} color={BOTS.clam.color} look head={giant} className="pl-pv-giant" />
            <Town />
            <div className="pl-pv-new pl-pv-tonight">
              <b>A crab comes to town.</b>
              <span><i>19:30</i><i>22:00</i><em>Buy a ticket</em></span>
            </div>
            <div className="pl-pv-old pl-pv-plain">
              <b>Kino</b>
              <span><u>Home</u> <u>Films</u> <u>Contact</u></span>
              <p>Tonight: Clam. A crab comes to town.</p>
              <p>19:30 and 22:00</p>
              <p>For tickets, please call us.</p>
            </div>
          </div>
          <input
            type="range"
            min={0}
            max={100}
            step={1}
            value={at}
            aria-label="How much of the live website is shown, over the change"
            aria-valuetext={at === 0 ? "Only the change" : at === 100 ? "Only the live website" : `${at}% live website, ${100 - at}% change`}
            onChange={(e) => setAt(Number(e.target.value))}
            className="pl-pv-range"
          />
          <div aria-hidden className="pl-pv-line">
            <span><LiveBot seed={BOTS.bit.seed} color={BOTS.bit.color} doing={held ? "running" : "idle"} /></span>
          </div>
        </div>
      </div>
      <figcaption className="pl-pv-says">
        <b>Slide Bit along.</b> On one side is the website people see. On the other is what Bit made of it, and only you have seen that.
      </figcaption>
    </figure>
  );
}
