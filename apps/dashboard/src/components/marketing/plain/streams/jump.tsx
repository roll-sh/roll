import { useEffect, useRef } from "react";
import { Link } from "@/components/link";
import { BOTS } from "../../bots";
import { Head } from "../../building/head";
import { clamp, fit, paint, play, pointer, still } from "../../building/ticker";
import { onSchemeChange } from "../../in-view";
import { Ending } from "../kit";
import { ring } from "./water";

/** Who's in: how far along, how near, and how big from there. */
const IN = [
  { bot: BOTS.rex, x: 0.08, y: 0.5 },
  { bot: BOTS.otto, x: 0.25, y: 0.62 },
  { bot: BOTS.juno, x: 0.42, y: 0.42 },
  { bot: BOTS.clam, x: 0.6, y: 0.66 },
  { bot: BOTS.bit, x: 0.77, y: 0.46 },
  { bot: BOTS.zed, x: 0.93, y: 0.6 },
];

/** The page's end: the bots in the water, with room for one more. */
export function Jump() {
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const [el, cv] = [box.current!, canvas.current!];
    const heads = IN.map(({ bot }) => Object.assign(new Head(bot.seed, bot.color, "done"), { look: true }));
    let ink = "";
    const recolour = () => {
      ink = getComputedStyle(cv).color;
      paint();
    };
    recolour();
    const forget = onSchemeChange(recolour);
    const stop = play(el, (now, dt) => {
      const [w, h] = [el.clientWidth, el.clientHeight];
      const c = w && h ? fit(cv, w, h) : null;
      if (!c) return;
      const calm = still();
      const t = calm ? 0 : now / 1000;
      const small = w < 640;
      const swell = (x: number, d: number) => Math.sin(x * 0.006 + t * 0.7 + d * 5) * 7 + Math.sin(x * 0.013 - t * 0.5 + d * 9) * 4;
      c.clearRect(0, 0, w, h);
      // Rows of dots, wider apart the nearer they are.
      c.fillStyle = ink;
      for (let y = h * 0.3, k = 0; y < h + 10; y += 5 + k * 0.55, k++) {
        const d = clamp((y - h * 0.3) / (h * 0.7), 0, 1);
        const apart = 9 + d * 13;
        c.globalAlpha = 0.16 + d * 0.5;
        for (let x = (k % 2) * apart * 0.5; x < w; x += apart) c.fillRect(x, y + swell(x, d) * (0.3 + d), 1.4 + d, 1.4 + d);
      }
      c.globalAlpha = 1;
      const box = cv.getBoundingClientRect();
      const all = small ? IN.filter((_, i) => i % 2) : IN;
      for (const one of [...all].sort((a, b) => a.y - b.y)) {
        const i = IN.indexOf(one);
        const size = (small ? 88 : clamp(w * 0.105, 96, 190)) * (0.7 + one.y * 0.6);
        const x = (small ? (all.indexOf(one) + 0.5) / all.length : one.x) * w;
        const y = one.y * h + swell(x, one.y) * 1.2 - size * 0.1;
        const head = heads[i];
        head.sense(pointer.x === null ? null : pointer.x - box.left - x, (pointer.y ?? 0) - box.top - y, size);
        head.step(now, dt);
        const lean = calm ? 0 : Math.sin(t * 0.7 + i) * 0.05;
        c.save();
        c.translate(x, y);
        c.rotate(lean);
        ring(c, 0, size * 0.36, size, one.bot.color, ink, 0.3 + i, "back");
        head.draw(c, 0, 0, size);
        ring(c, 0, size * 0.36, size, one.bot.color, ink, 0.3 + i, "front");
        c.restore();
      }
    });
    return () => {
      stop();
      forget();
    };
  }, []);

  return (
    <Ending
      title={"Jump in. You haven’t missed\u00a0anything."}
      lede={<>A stream tells everybody everything. If each message is a job for just one of them, you want a <Link href="/products/queues" className="text-fg underline decoration-subtle underline-offset-4 hover:decoration-fg">queue</Link>.</>}
    >
      <div ref={box} aria-hidden className="pl-st-sea"><canvas ref={canvas} /></div>
    </Ending>
  );
}
