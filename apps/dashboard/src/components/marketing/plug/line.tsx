import { useEffect, useRef, useState, type PointerEvent } from "react";
import { paint, play, still } from "../building/ticker";
import { WRAP } from "../layout";

/** Each client's few lines: what's before the address, the line it's on, and what's after. */
const CLIENTS: Record<string, [string, (url: string) => string, string]> = {
  "Node.js": ['import { createClient } from "redis";\n\nconst redis = await createClient({', (u) => `  url: "${u}",`, '}).connect();\nawait redis.set("greeting", "hello");'],
  ioredis: ['import Redis from "ioredis";\n\nconst redis = new Redis(', (u) => `  "${u}"`, ');\nawait redis.set("greeting", "hello");'],
  Python: ["import redis\n\nr = redis.from_url(", (u) => `  "${u}"`, ')\nr.set("greeting", "hello")'],
  Go: ["opt, err := redis.ParseURL(", (u) => `  "${u}",`, ")\nif err != nil {\n  panic(err)\n}\nrdb := redis.NewClient(opt)"],
  "redis-cli": ["redis-cli -u \\", (u) => `  '${u}' \\`, "  SET greeting hello"],
};
const OLD = "redis://localhost:6379";
/** As the dashboard and `roll redis url` give it, with the password covered (docs/cloud/README.md, "Redis on the fleet"). */
const NEW = "rediss://default:••••••@rdb_7k2mq9x4wz5c.redis.us-east-1.roll.sh:6379";

/** One line of your code, on a band you push along: your own Redis on one side, roll's on the other. */
export function Line() {
  const [client, setClient] = useState("Node.js");
  const [on, setOn] = useState(false);
  const band = useRef<HTMLButtonElement>(null);
  const tape = useRef<HTMLSpanElement>(null);
  const push = useRef({ x: 0, v: 0, to: 0, touched: false, drag: null as { x: number; from: number; far: number } | null });

  const show = () => {
    if (tape.current) tape.current.style.transform = `translateX(${(-push.current.x * 50).toFixed(3)}%)`;
  };
  const set = (to: 0 | 1) => {
    push.current.to = to;
    setOn(to === 1);
    paint();
  };

  useEffect(() => {
    let wait = 1.4;
    return play(band.current!, (_, dt) => {
      const p = push.current;
      if (still()) {
        // Nothing moves by itself, so the line is there to begin with.
        if (!p.touched && !p.to) {
          p.to = 1;
          setOn(true);
        }
        if (!p.drag) p.x = p.to;
        return show();
      }
      // Untouched, it changes once.
      if (!p.touched && wait > 0 && (wait -= dt) <= 0) set(1);
      if (p.drag || (p.x === p.to && !p.v)) return;
      p.v += ((p.to - p.x) * 95 - p.v * 19) * dt;
      p.x += p.v * dt;
      if (Math.abs(p.to - p.x) < 0.0004 && Math.abs(p.v) < 0.002) {
        p.x = p.to;
        p.v = 0;
      }
      show();
    });
  }, []);

  const down = (e: PointerEvent<HTMLButtonElement>) => {
    if (e.button) return;
    const p = push.current;
    p.touched = true;
    p.drag = { x: e.clientX, from: p.x, far: 0 };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const move = (e: PointerEvent<HTMLButtonElement>) => {
    const p = push.current;
    if (!p.drag) return;
    const d = e.clientX - p.drag.x;
    p.drag.far = Math.max(p.drag.far, Math.abs(d));
    const x = p.drag.from - d / e.currentTarget.clientWidth;
    p.x = x < 0 ? x * 0.25 : x > 1 ? 1 + (x - 1) * 0.25 : x;
    p.v = 0;
    show();
  };
  const up = () => {
    const p = push.current;
    if (!p.drag) return;
    const { from, far } = p.drag;
    p.drag = null;
    // A press is the click's to answer.
    if (far < 6) return;
    if (from < 0.5) set(p.x > 0.12 ? 1 : 0);
    else set(p.x < 0.88 ? 0 : 1);
    dragged.current = true;
  };
  const dragged = useRef(false);

  const [before, at, after] = CLIENTS[client];
  return (
    <section className="rd-line" aria-labelledby="redis-line">
      <div className={WRAP}>
        <h2 id="redis-line">One line changes.</h2>
        <div className="rd-langs" role="group" aria-label="Your client">
          {Object.keys(CLIENTS).map((k) => (
            <button key={k} type="button" aria-pressed={k === client} onClick={() => setClient(k)}>
              {k}
            </button>
          ))}
        </div>
      </div>
      <div className="rd-prog">
        <pre className={WRAP}>{before}</pre>
        <button
          ref={band}
          type="button"
          role="switch"
          aria-checked={on}
          aria-label={`Use roll's address: ${NEW}`}
          className="rd-band"
          onPointerDown={down}
          onPointerMove={move}
          onPointerUp={up}
          onPointerCancel={up}
          onClick={() => {
            if (dragged.current) {
              dragged.current = false;
              return;
            }
            push.current.touched = true;
            set(push.current.to ? 0 : 1);
          }}
          onKeyDown={(e) => {
            if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
            e.preventDefault();
            push.current.touched = true;
            set(e.key === "ArrowRight" ? 1 : 0);
          }}
        >
          <span ref={tape} className="rd-tape2">
            <code className="rd-old">{at(OLD)}</code>
            <code>{at(NEW)}</code>
          </span>
        </button>
        <pre className={WRAP}>{after}</pre>
      </div>
      <div className={`${WRAP} rd-facts`}>
        <p>Keep your Redis client and the rest of your code. We compare roll's replies with Valkey 9.2, byte for byte.</p>
        <p>A write is in object storage about a second later. If you can't lose even the last one, have roll wait until it's stored before it answers.</p>
        <p>With nobody connected for five minutes it goes to sleep, and only its storage is left. The next connection wakes it.</p>
        <p>If your code runs somewhere that can't keep a connection open, such as an edge function, there's a REST API that works like Upstash's.</p>
        <p>A lot of reading? Add read replicas, each with an address of its own.</p>
        <p>What Valkey's modules add isn't there: JSON, Bloom filters and search.</p>
      </div>
    </section>
  );
}
